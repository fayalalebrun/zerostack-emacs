use std::collections::HashMap;

use compact_str::CompactString;
use rmcp::service::{RoleClient, RunningService, serve_client};
use rmcp::transport::child_process::TokioChildProcess;
use tokio::process::Command;

use super::config::McpServerConfig;

pub struct McpClientHandle {
    pub server_name: CompactString,
    pub running_service: RunningService<RoleClient, ()>,
    pub discovery_timeout: Option<std::time::Duration>,
    pub tool_timeout: Option<std::time::Duration>,
}

impl McpClientHandle {
    pub async fn connect(
        server_name: CompactString,
        config: &McpServerConfig,
    ) -> anyhow::Result<Self> {
        match config {
            McpServerConfig::Command {
                command, args, env, ..
            } => {
                let mut cmd = Command::new(command);
                cmd.args(args);
                for (k, v) in env {
                    cmd.env(k, v);
                }
                let transport = TokioChildProcess::new(cmd)?;
                let running_service = serve_client((), transport).await.map_err(|e| {
                    anyhow::anyhow!("MCP connection failed for '{server_name}': {e}")
                })?;
                Ok(Self {
                    server_name,
                    running_service,
                    discovery_timeout: config.discovery_timeout(),
                    tool_timeout: config.tool_timeout(),
                })
            }
            McpServerConfig::Url {
                url,
                headers,
                oauth,
                ..
            } => {
                let custom_headers = parse_headers(headers)?;
                let cfg = rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(url.as_str())
                    .custom_headers(custom_headers);

                let oauth_settings = oauth.as_ref().and_then(|o| o.settings());
                let running_service = if let Some(settings) = oauth_settings {
                    let auth_client =
                        super::oauth::build_auth_client(&server_name, url, &settings).await?;
                    type AuthHttpClient = rmcp::transport::StreamableHttpClientTransport<
                        rmcp::transport::auth::AuthClient<reqwest::Client>,
                    >;
                    let transport = AuthHttpClient::with_client(auth_client, cfg);
                    serve_client((), transport).await.map_err(|e| {
                        anyhow::anyhow!("MCP HTTP connection failed for '{server_name}': {e}")
                    })?
                } else {
                    type HttpClient =
                        rmcp::transport::StreamableHttpClientTransport<reqwest::Client>;
                    let transport = HttpClient::from_config(cfg);
                    serve_client((), transport).await.map_err(|e| {
                        anyhow::anyhow!("MCP HTTP connection failed for '{server_name}': {e}")
                    })?
                };
                Ok(Self {
                    server_name,
                    running_service,
                    discovery_timeout: config.discovery_timeout(),
                    tool_timeout: config.tool_timeout(),
                })
            }
        }
    }

    pub fn peer(&self) -> rmcp::service::Peer<RoleClient> {
        self.running_service.peer().clone()
    }

    /// The usage instructions the server sent in its handshake, if any.
    ///
    /// Servers describe here how their tools are meant to be used. The field is
    /// optional, and a server that sends none, or only whitespace, has none.
    pub fn instructions(&self) -> Option<String> {
        self.peer()
            .peer_info()
            .and_then(|info| info.instructions.clone())
            .filter(|text| !text.trim().is_empty())
    }

    pub async fn list_tools(&self) -> anyhow::Result<Vec<rmcp::model::Tool>> {
        super::timed_operation(
            "list_tools",
            &self.server_name,
            None,
            self.discovery_timeout,
            self.running_service.peer().list_all_tools(),
        )
        .await?
        .map_err(Into::into)
    }
}

fn parse_headers(
    headers: &HashMap<String, String>,
) -> anyhow::Result<HashMap<http::HeaderName, http::HeaderValue>> {
    let mut result = HashMap::new();
    for (name, value) in headers {
        let h_name: http::HeaderName = name
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid header name '{name}': {e}"))?;
        let h_value: http::HeaderValue = value
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid header value for '{name}': {e}"))?;
        result.insert(h_name, h_value);
    }
    Ok(result)
}
