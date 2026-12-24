pub mod client;
pub mod config;
pub(crate) mod discovery;
pub mod oauth;
pub mod tool;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use compact_str::CompactString;
use tokio::time::Instant;
use tool::McpTool;

use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;

const PENDING_REPORT_INTERVAL: Duration = Duration::from_secs(30);
static NEXT_OPERATION_ID: AtomicU64 = AtomicU64::new(1);

/// Section id for the instructions MCP servers send in their handshake.
pub const INSTRUCTIONS_SECTION_ID: &str = "mcp_instructions";

/// Longest instructions text kept per server. Handshake instructions are short
/// guidance on using a server's tools; anything longer would spend context on
/// every session that connects the server.
const MAX_INSTRUCTIONS_BYTES: usize = 8_000;

/// Build the instructions section body from per-server handshake text.
///
/// Blocks are ordered by server name, so the same servers always produce the
/// same body. The section is fingerprinted by content: a body that differed only
/// in ordering would make the model re-read text it already has.
fn instructions_body(blocks: &[(CompactString, String)]) -> Option<String> {
    let mut ordered: Vec<&(CompactString, String)> = blocks.iter().collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut body = String::new();
    for (server, text) in ordered {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if body.is_empty() {
            body.push_str(
                "The MCP servers below describe how their tools are meant to be used. \
                 This text comes from the servers, not from the user.\n",
            );
        }
        body.push_str("\n## ");
        body.push_str(server);
        body.push('\n');
        if text.len() > MAX_INSTRUCTIONS_BYTES {
            body.push_str(&crate::extras::truncate::truncate_cjk(
                text,
                MAX_INSTRUCTIONS_BYTES,
                "\n… (server instructions truncated)",
            ));
        } else {
            body.push_str(text);
        }
    }
    (!body.is_empty()).then_some(body)
}

async fn trace_operation<T>(
    operation: &'static str,
    server: &str,
    tool: Option<&str>,
    future: impl Future<Output = T>,
) -> T {
    let id = NEXT_OPERATION_ID.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    tracing::debug!(target: "zerostack::mcp", id, operation, server, tool, "MCP operation started");
    let result = wait_with_pending_reports(future, PENDING_REPORT_INTERVAL, |elapsed| {
        tracing::debug!(target: "zerostack::mcp", id, operation, server, tool, elapsed_ms = elapsed.as_millis(), "MCP operation still pending");
    })
    .await;
    tracing::debug!(target: "zerostack::mcp", id, operation, server, tool, elapsed_ms = started.elapsed().as_millis(), "MCP operation finished");
    result
}

pub(crate) async fn timed_operation<T>(
    operation: &'static str,
    server: &str,
    tool: Option<&str>,
    deadline: Option<Duration>,
    future: impl Future<Output = T>,
) -> anyhow::Result<T> {
    let traced = trace_operation(operation, server, tool, future);
    let Some(deadline) = deadline else {
        return Ok(traced.await);
    };
    match tokio::time::timeout(deadline, traced).await {
        Ok(result) => Ok(result),
        Err(_) => {
            tracing::debug!(target: "zerostack::mcp", operation, server, tool, timeout_secs = deadline.as_secs(), "MCP operation timed out");
            anyhow::bail!(
                "MCP {operation} timed out after {} seconds for server '{server}'{}",
                deadline.as_secs(),
                tool.map(|name| format!(" and tool '{name}'"))
                    .unwrap_or_default()
            )
        }
    }
}

async fn wait_with_pending_reports<T>(
    future: impl Future<Output = T>,
    interval: Duration,
    mut report: impl FnMut(Duration),
) -> T {
    let started = Instant::now();
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => return result,
            _ = tokio::time::sleep(interval) => report(started.elapsed()),
        }
    }
}

pub struct McpClientManager {
    pub handles: Vec<client::McpClientHandle>,
    /// Connection failures collected during `connect_all`, to be surfaced by the
    /// client instead of interleaving diagnostics with protocol messages.
    pub notices: Vec<CompactString>,
}

impl McpClientManager {
    pub async fn connect_all(configs: &HashMap<String, config::McpServerConfig>) -> Self {
        let mut handles = Vec::new();
        let mut notices = Vec::new();
        for (name, cfg) in configs {
            match timed_operation(
                "connect",
                name,
                None,
                cfg.connect_timeout(),
                client::McpClientHandle::connect(CompactString::new(name.clone()), cfg),
            )
            .await
            .and_then(|result| result)
            {
                Ok(handle) => {
                    tracing::info!("Connected to MCP server '{}'", name);
                    handles.push(handle);
                }
                Err(e) => {
                    tracing::debug!("Failed to connect to MCP server '{}': {e}", name);
                    notices.push(CompactString::new(format!(
                        "MCP server '{name}' not connected: {e}"
                    )));
                }
            }
        }
        Self { handles, notices }
    }

    /// Drain and return any pending connection notices.
    pub fn take_notices(&mut self) -> Vec<CompactString> {
        std::mem::take(&mut self.notices)
    }

    /// The usage instructions the servers sent in their handshake, as one
    /// versioned context section.
    ///
    /// MCP servers describe how their tools are meant to be used in the
    /// handshake (`InitializeResult::instructions`, or the `server/discover`
    /// result in the newer protocol). Sending that text as a section instead of
    /// in the system prompt keeps the cached prefix stable: it reaches the
    /// model once and is re-sent only when a server's instructions change.
    pub fn instructions_section(&self) -> Option<crate::agent::world_state::Section> {
        let blocks: Vec<(CompactString, String)> = self
            .handles
            .iter()
            .filter_map(|handle| {
                handle
                    .instructions()
                    .map(|text| (handle.server_name.clone(), text))
            })
            .collect();
        instructions_body(&blocks)
            .map(|body| crate::agent::world_state::Section::new(INSTRUCTIONS_SECTION_ID, body))
    }

    pub async fn collect_tools(
        &self,
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
    ) -> Vec<McpTool> {
        let mut all_tools = Vec::new();
        for handle in &self.handles {
            let peer = handle.peer();
            let server_name = handle.server_name.clone();
            match handle.list_tools().await {
                Ok(tools) => {
                    for definition in tools {
                        all_tools.push(McpTool {
                            server_name: server_name.clone(),
                            definition,
                            peer: peer.clone(),
                            permission: permission.clone(),
                            ask_tx: ask_tx.clone(),
                            timeout: handle.tool_timeout,
                        });
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to list tools from MCP server '{}': {e}",
                        server_name
                    );
                }
            }
        }
        all_tools
    }

    /// (Re)connect a single server, replacing any existing handle for it.
    /// Used after an interactive OAuth login so the server's tools become
    /// available without restarting the session.
    pub async fn reconnect(
        &mut self,
        name: &str,
        cfg: &config::McpServerConfig,
    ) -> anyhow::Result<()> {
        let handle = timed_operation(
            "reconnect",
            name,
            None,
            cfg.connect_timeout(),
            client::McpClientHandle::connect(CompactString::new(name), cfg),
        )
        .await??;
        self.handles.retain(|h| h.server_name != name);
        self.handles.push(handle);
        Ok(())
    }

    pub async fn shutdown(self) {
        for handle in self.handles {
            let name = handle.server_name.clone();
            drop(handle);
            tracing::debug!("Disconnected from MCP server '{}'", name);
        }
    }
}

/// In-process MCP servers for tests in this crate.
#[cfg(test)]
pub(crate) mod fixtures {
    use compact_str::CompactString;
    use rmcp::model::*;
    use rmcp::service::serve_client;
    use rmcp::{ServerHandler, ServiceExt};

    /// A server whose handshake carries the given instructions, if any.
    #[derive(Clone)]
    pub(crate) struct InstructedServer {
        pub(crate) instructions: Option<String>,
    }

    impl ServerHandler for InstructedServer {
        fn get_info(&self) -> ServerConfig {
            let config = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
                .with_protocol_version(ProtocolVersion::LATEST)
                .with_server_info(Implementation::new("instructed-server", "0.1.0"));
            match &self.instructions {
                Some(text) => config.with_instructions(text.clone()),
                None => config,
            }
        }
    }

    /// Serve `server` over an in-process duplex and return a connected client.
    pub(crate) async fn connect_in_process<S: ServerHandler>(
        server: S,
    ) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
        let (client_to_server, server_from_client) = tokio::io::duplex(8192);
        let (server_to_client, client_from_server) = tokio::io::duplex(8192);
        tokio::spawn(async move {
            let service = server
                .serve((server_from_client, server_to_client))
                .await
                .unwrap();
            let _ = service.waiting().await;
        });
        serve_client((), (client_from_server, client_to_server))
            .await
            .unwrap()
    }

    /// A client handle for a server that sends `instructions`, if any.
    pub(crate) async fn handle_with_instructions(
        server_name: &str,
        instructions: Option<&str>,
    ) -> super::client::McpClientHandle {
        super::client::McpClientHandle {
            server_name: CompactString::new(server_name),
            running_service: connect_in_process(InstructedServer {
                instructions: instructions.map(str::to_owned),
            })
            .await,
            discovery_timeout: None,
            tool_timeout: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use compact_str::CompactString;
    use rmcp::model::*;
    use rmcp::service::{RequestContext, serve_client};
    use rmcp::{RoleServer, ServerHandler};
    use tokio::time::timeout;

    #[derive(Clone)]
    struct StallingServer {
        stall_list: bool,
        stall_call: bool,
    }

    impl ServerHandler for StallingServer {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
                .with_protocol_version(ProtocolVersion::LATEST)
                .with_server_info(Implementation::new("stalling-server", "0.1.0"))
        }

        async fn list_tools(
            &self,
            _request: Option<PaginatedRequestParams>,
            _context: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            if self.stall_list {
                return future::pending().await;
            }
            Ok(ListToolsResult::with_all_items(vec![Tool::new(
                "hang",
                "test tool",
                Arc::new(serde_json::Map::new()),
            )]))
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            if self.stall_call {
                return future::pending().await;
            }
            if request
                .arguments
                .as_ref()
                .is_some_and(|args| args.contains_key("image"))
            {
                // A static PNG produced by the test fixture.
                return Ok(CallToolResponse::Complete(CallToolResult::success(vec![
                    ContentBlock::text("before"),
                    ContentBlock::image(
                        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
                        "image/png",
                    ),
                    ContentBlock::text("after"),
                ])));
            }
            Ok(CallToolResponse::Complete(CallToolResult::success(vec![
                ContentBlock::text("done"),
            ])))
        }
    }

    async fn connected_server<S: ServerHandler>(
        server: S,
    ) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
        super::fixtures::connect_in_process(server).await
    }

    #[tokio::test]
    async fn handshake_can_remain_pending_without_an_upstream_error() {
        let (client_to_server, server_from_client) = tokio::io::duplex(8192);
        let (server_to_client, client_from_server) = tokio::io::duplex(8192);
        tokio::spawn(async move {
            let _streams = (server_from_client, server_to_client);
            future::pending::<()>().await;
        });

        assert!(
            timeout(
                Duration::from_millis(50),
                serve_client((), (client_from_server, client_to_server)),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn handshake_timeout_returns_an_error() {
        let (client_to_server, server_from_client) = tokio::io::duplex(8192);
        let (server_to_client, client_from_server) = tokio::io::duplex(8192);
        tokio::spawn(async move {
            let _streams = (server_from_client, server_to_client);
            future::pending::<()>().await;
        });

        let error = super::timed_operation(
            "connect",
            "test-server",
            None,
            Some(Duration::from_millis(10)),
            serve_client((), (client_from_server, client_to_server)),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("connect timed out"));
    }

    #[tokio::test]
    async fn tool_discovery_can_remain_pending_without_an_upstream_error() {
        let client = connected_server(StallingServer {
            stall_list: true,
            stall_call: false,
        })
        .await;

        assert!(
            timeout(Duration::from_millis(50), client.peer().list_all_tools())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn tool_call_can_remain_pending_without_an_upstream_error() {
        let client = connected_server(StallingServer {
            stall_list: false,
            stall_call: true,
        })
        .await;
        let tools = client.peer().list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 1);

        assert!(
            timeout(
                Duration::from_millis(50),
                client.peer().call_tool(CallToolRequestParams::new("hang")),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn client_handle_applies_discovery_timeout() {
        let running_service = connected_server(StallingServer {
            stall_list: true,
            stall_call: false,
        })
        .await;
        let handle = super::client::McpClientHandle {
            server_name: CompactString::new("test-server"),
            running_service,
            discovery_timeout: Some(Duration::from_millis(10)),
            tool_timeout: None,
        };

        let error = handle.list_tools().await.unwrap_err();
        assert!(error.to_string().contains("list_tools timed out"));
    }

    #[tokio::test]
    async fn mcp_tool_receives_image_result_over_transport() {
        use rig::message::ToolResultContent;

        let client = connected_server(StallingServer {
            stall_list: false,
            stall_call: false,
        })
        .await;
        let definition = client.peer().list_all_tools().await.unwrap().remove(0);
        let output = super::tool::McpTool {
            server_name: CompactString::new("test-server"),
            definition,
            peer: client.peer().clone(),
            permission: None,
            ask_tx: None,
            timeout: None,
        }
        .into_dynamic()
        .unwrap()
        .run(serde_json::json!({"image": true}))
        .await
        .unwrap();
        let [before, image, after] = output.as_content() else {
            panic!("expected three content blocks: {output:?}");
        };
        assert_eq!(*before, ToolResultContent::text("before"));
        assert_eq!(*after, ToolResultContent::text("after"));
        #[cfg(feature = "multimodal")]
        {
            let ToolResultContent::Image(image) = image else {
                panic!("expected a typed image result: {output:?}");
            };
            assert_eq!(image.media_type, Some(rig::message::ImageMediaType::PNG));
            assert!(matches!(
                &image.data,
                rig::message::DocumentSourceKind::Base64(_)
            ));
        }
        #[cfg(not(feature = "multimodal"))]
        assert_eq!(
            *image,
            ToolResultContent::text("[MCP image omitted: multimodal support is disabled]")
        );
    }

    #[tokio::test]
    async fn mcp_tool_applies_tool_timeout() {
        let client = connected_server(StallingServer {
            stall_list: false,
            stall_call: true,
        })
        .await;
        let definition = client.peer().list_all_tools().await.unwrap().remove(0);
        let tool = super::tool::McpTool {
            server_name: CompactString::new("test-server"),
            definition,
            peer: client.peer().clone(),
            permission: None,
            ask_tx: None,
            timeout: Some(Duration::from_millis(10)),
        };

        let error = tool
            .into_dynamic()
            .unwrap()
            .run(serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("call_tool timed out"));
    }

    #[tokio::test]
    async fn timed_operation_returns_an_error_instead_of_hanging() {
        let error = super::timed_operation(
            "call_tool",
            "test-server",
            Some("hang"),
            Some(Duration::from_millis(10)),
            future::pending::<()>(),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("call_tool timed out"));
        assert!(error.to_string().contains("test-server"));
        assert!(error.to_string().contains("hang"));
    }

    #[tokio::test]
    async fn disabled_timeout_keeps_operation_unbounded() {
        assert!(
            timeout(
                Duration::from_millis(20),
                super::timed_operation(
                    "call_tool",
                    "test-server",
                    Some("hang"),
                    None,
                    future::pending::<()>(),
                ),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn completed_operation_is_not_reported_pending() {
        let reports = Arc::new(AtomicUsize::new(0));
        let report_count = reports.clone();
        let result =
            super::wait_with_pending_reports(async { 42 }, Duration::from_secs(1), move |_| {
                report_count.fetch_add(1, Ordering::Relaxed);
            })
            .await;

        assert_eq!(result, 42);
        assert_eq!(reports.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn pending_reports_do_not_cancel_operation() {
        let reports = Arc::new(AtomicUsize::new(0));
        let report_count = reports.clone();
        let result = super::wait_with_pending_reports(
            async {
                tokio::time::sleep(Duration::from_millis(35)).await;
                42
            },
            Duration::from_millis(5),
            move |_| {
                report_count.fetch_add(1, Ordering::Relaxed);
            },
        )
        .await;

        assert_eq!(result, 42);
        assert!(reports.load(Ordering::Relaxed) >= 2);
    }

    async fn instructed_handle(
        server: &str,
        instructions: Option<&str>,
    ) -> super::client::McpClientHandle {
        super::fixtures::handle_with_instructions(server, instructions).await
    }

    #[test]
    fn instructions_body_labels_servers_in_a_stable_order() {
        let blocks = [
            (CompactString::new("zeta"), "read first".to_string()),
            (CompactString::new("alpha"), "do this".to_string()),
        ];

        let body = super::instructions_body(&blocks).unwrap();
        assert!(body.contains("comes from the servers, not from the user"));
        assert!(body.contains("## alpha\ndo this"));
        assert!(body.contains("## zeta\nread first"));
        assert!(body.find("## alpha").unwrap() < body.find("## zeta").unwrap());
        // Same blocks in a different order produce the same body: the section
        // is fingerprinted, so a reordering must not look like a change.
        let reordered = [blocks[1].clone(), blocks[0].clone()];
        assert_eq!(body, super::instructions_body(&reordered).unwrap());
    }

    #[test]
    fn instructions_body_ignores_empty_text() {
        let blocks = [
            (CompactString::new("empty"), "   \n".to_string()),
            (CompactString::new("none"), String::new()),
        ];
        assert!(super::instructions_body(&blocks).is_none());
        assert!(super::instructions_body(&[]).is_none());
    }

    #[test]
    fn oversized_instructions_are_truncated() {
        let long = "x".repeat(super::MAX_INSTRUCTIONS_BYTES + 500);
        let blocks = [(CompactString::new("wordy"), long)];

        let body = super::instructions_body(&blocks).unwrap();
        assert!(body.ends_with("\n… (server instructions truncated)"));
        assert!(body.len() < super::MAX_INSTRUCTIONS_BYTES + 200);
    }

    #[tokio::test]
    async fn handshake_instructions_become_a_versioned_section() {
        let handle = instructed_handle("easi", Some("call wait_for_control")).await;
        assert_eq!(
            handle.instructions().as_deref(),
            Some("call wait_for_control")
        );
        let manager = super::McpClientManager {
            handles: vec![handle],
            notices: Vec::new(),
        };

        let section = manager.instructions_section().unwrap();
        assert_eq!(section.id, super::INSTRUCTIONS_SECTION_ID);
        assert!(section.body.contains("## easi\ncall wait_for_control"));

        // The model sees the text once: a second turn with the same server emits
        // nothing, so the cached prefix stays intact.
        let sections = [section];
        let first = crate::agent::world_state::diff(&sections, &Default::default());
        assert_eq!(first.messages.len(), 1);
        let second = crate::agent::world_state::diff(&sections, &first.snapshot);
        assert!(second.messages.is_empty(), "{:?}", second.messages);
    }

    #[tokio::test]
    async fn server_without_instructions_adds_no_section() {
        let handle = instructed_handle("quiet", None).await;
        assert!(handle.instructions().is_none());
        let manager = super::McpClientManager {
            handles: vec![handle],
            notices: Vec::new(),
        };
        assert!(manager.instructions_section().is_none());
    }

    #[tokio::test]
    async fn changed_instructions_replace_the_previous_section() {
        let before = super::McpClientManager {
            handles: vec![instructed_handle("easi", Some("old rules")).await],
            notices: Vec::new(),
        }
        .instructions_section()
        .unwrap();
        let after = super::McpClientManager {
            handles: vec![instructed_handle("easi", Some("new rules")).await],
            notices: Vec::new(),
        }
        .instructions_section()
        .unwrap();

        let first = crate::agent::world_state::diff(&[before], &Default::default());
        let second = crate::agent::world_state::diff(&[after], &first.snapshot);
        assert_eq!(second.messages.len(), 1);
        assert!(second.messages[0].contains("replaces the previously provided"));
        assert!(second.messages[0].contains("new rules"));
    }
}
