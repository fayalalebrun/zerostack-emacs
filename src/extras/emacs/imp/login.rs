//! A private login conversation on one client connection. The board uses a
//! short-lived stdio helper; a chat uses its own socket and daemon config.
//! Nothing here is an agent event or part of the transcript.
use super::*;
use anyhow::{Result, bail, ensure};
use tokio::sync::oneshot;

#[cfg(feature = "mcp")]
use crate::extras::mcp::{config::McpServerConfig, oauth};

pub(super) fn is_command(cmd: &Command) -> bool {
    matches!(
        cmd.name.as_str(),
        "login" | "login-callback" | "login-cancel"
    )
}

#[derive(Default)]
pub(super) struct Connection {
    active: Option<Pending>,
}

struct Pending {
    id: u64,
    callback: Option<oneshot::Sender<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn servers(cfg: &Config) -> String {
    #[cfg(feature = "mcp")]
    {
        let mut names: Vec<_> = cfg
            .mcp_servers
            .iter()
            .flatten()
            .filter_map(|(name, server)| match server {
                McpServerConfig::Url {
                    oauth: Some(auth), ..
                } if auth.settings().is_some() => Some(sexp_quote(name)),
                _ => None,
            })
            .collect();
        names.sort();
        names.join(" ")
    }
    #[cfg(not(feature = "mcp"))]
    {
        let _ = cfg;
        String::new()
    }
}

impl Connection {
    pub(super) async fn handle(
        &mut self,
        cmd: &Command,
        cfg: &Config,
        server: Option<&Arc<Server>>,
        out: &mpsc::Sender<String>,
    ) {
        let Some(id) = u64_arg(cmd, "request") else {
            send_error(out, None, "login requires a numeric request").await;
            return;
        };
        if cmd.name != "login" {
            // Never route a stale callback or cancellation to a newer login.
            if let Some(pending) = &mut self.active
                && pending.id == id
            {
                if cmd.name == "login-cancel" {
                    self.active = None;
                } else if let Some(line) = string_arg(cmd, "line")
                    && let Some(tx) = pending.callback.take()
                {
                    let _ = tx.send(line);
                }
            }
            return;
        }
        if !cmd.args.contains_key("provider") && !cmd.args.contains_key("server") {
            let _ = out
                .send(format!("(login :request {id} :servers ({}))", servers(cfg)))
                .await;
            return;
        }
        if self.active.as_ref().is_some_and(|p| !p.task.is_finished()) {
            send_error(
                out,
                request_arg(cmd),
                "A login is already in progress on this connection",
            )
            .await;
            return;
        }
        let target = match Target::resolve(cmd, cfg, server) {
            Ok(target) => target,
            Err(e) => {
                send_error(out, request_arg(cmd), &e.to_string()).await;
                return;
            }
        };
        let (tx, rx) = oneshot::channel();
        let out = out.clone();
        let task = tokio::spawn(async move {
            let result = timeout(Duration::from_secs(31 * 60), target.run(id, &out, rx)).await;
            let fields = match result {
                Ok(Ok(())) => ":done t".to_owned(),
                Ok(Err(err)) => format!(":error {}", sexp_quote(&err.to_string())),
                Err(_) => ":error \"Login timed out\"".to_owned(),
            };
            let _ = out.send(format!("(login :request {id} {fields})")).await;
        });
        self.active = Some(Pending {
            id,
            callback: Some(tx),
            task,
        });
    }
}

enum Target {
    Provider(&'static str),
    #[cfg(feature = "mcp")]
    Mcp {
        name: String,
        config: McpServerConfig,
        server: Option<Arc<Server>>,
    },
}

impl Target {
    fn resolve(cmd: &Command, _cfg: &Config, _server: Option<&Arc<Server>>) -> Result<Self> {
        if let Some(provider) = string_arg(cmd, "provider") {
            ensure!(!cmd.args.contains_key("server"), "Choose one login target");
            return Ok(Self::Provider(crate::auth::normalize_auth_provider(
                &provider,
            )?));
        }
        #[cfg(feature = "mcp")]
        if let Some(name) = string_arg(cmd, "server") {
            let config = _cfg
                .mcp_servers
                .as_ref()
                .and_then(|servers| servers.get(&name))
                .context("Unknown MCP server")?;
            return Ok(Self::Mcp {
                name,
                config: config.clone(),
                server: _server.cloned(),
            });
        }
        bail!("Missing or unsupported login target")
    }

    async fn run(
        self,
        id: u64,
        out: &mpsc::Sender<String>,
        _callback: oneshot::Receiver<String>,
    ) -> Result<()> {
        match self {
            Self::Provider(provider) => {
                // Errors from provider endpoints can include raw HTTP bodies.
                crate::auth::login_device(provider, |url, code| {
                    out.try_send(format!(
                        "(login :request {id} :url {} :code {})",
                        sexp_quote(url),
                        sexp_quote(code)
                    ))?;
                    Ok(())
                })
                .await
                .context("Device login failed. Check connectivity and approval, then retry.")
            }
            #[cfg(feature = "mcp")]
            Self::Mcp {
                name,
                config,
                server,
            } => {
                let McpServerConfig::Url {
                    url,
                    oauth: Some(auth),
                    ..
                } = &config
                else {
                    bail!("Not an OAuth MCP server")
                };
                let settings = auth.settings().context("OAuth is disabled")?;
                let login = timeout(
                    Duration::from_secs(60),
                    oauth::begin_login(&name, url, &settings),
                )
                .await
                .context("MCP discovery timed out")?
                .context(
                    "MCP authorization setup failed. Check the server and its OAuth configuration.",
                )?;
                out.send(format!(
                    "(login :request {id} :url {} :port {})",
                    sexp_quote(&login.auth_url),
                    settings.redirect_port()
                ))
                .await?;
                let line = timeout(Duration::from_secs(300), _callback)
                    .await
                    .context("MCP browser approval timed out")??;
                timeout(Duration::from_secs(60), login.finish_relay(&line))
                    .await
                    .context("MCP token exchange timed out")?
                    .context("MCP approval or token exchange failed")?;
                if let Some(server) = server {
                    timeout(Duration::from_secs(50), async {
                        if let Some(manager) = &mut *server.mcp_manager.lock().await {
                            manager.reconnect(&name, &config).await?;
                        }
                        Ok::<_, anyhow::Error>(())
                    })
                    .await
                    .context("Credentials saved, but MCP reconnect timed out. Restart the session.")?
                    .context("Credentials saved, but MCP reconnect failed. Check the server and restart the session.")?;
                }
                Ok(())
            }
        }
    }
}

/// The same protocol without session startup or provider credentials. EOF
/// from the SSH pipe drops the connection, including any pending poll.
pub async fn board_login(cfg: Config) -> Result<()> {
    use std::io::{BufRead, Write};
    let (input, mut commands) = mpsc::channel(4);
    // A blocking Tokio stdin read would keep runtime shutdown waiting for EOF.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let mut line = String::new();
            if !matches!(
                std::io::Read::take(&mut stdin, 32769).read_line(&mut line),
                Ok(1..=32768)
            ) || input.blocking_send(line).is_err()
            {
                break;
            }
        }
    });
    let (out, mut replies) = mpsc::channel::<String>(8);
    let mut login = Connection::default();
    loop {
        tokio::select! {
            line = commands.recv() => {
                let Some(line) = line else { return Ok(()) };
                let cmd = parse_command(&line)?;
                ensure!(is_command(&cmd), "expected a login command");
                login.handle(&cmd, &cfg, None, &out).await;
            }
            Some(line) = replies.recv() => {
                let mut stdout = std::io::stdout().lock();
                writeln!(stdout, "{line}")?;
                stdout.flush()?;
            }
            _ = tokio::time::sleep(Duration::from_secs(32 * 60)) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_supported_device_providers() {
        for (name, expected) in [("codex", "openai-codex"), ("opencode-go", "opencode-go")] {
            let cmd = parse_command(&format!("(login :provider \"{name}\")")).unwrap();
            assert!(
                matches!(Target::resolve(&cmd, &Config::default(), None), Ok(Target::Provider(p)) if p == expected)
            );
        }
        for value in [
            "(login :provider unknown)",
            "(login :provider codex :server other)",
            "(login :server unknown)",
        ] {
            let cmd = parse_command(value).unwrap();
            assert!(Target::resolve(&cmd, &Config::default(), None).is_err());
        }
    }

    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn list_reports_only_oauth_names_and_never_server_secrets() {
        let cfg: Config = serde_json::from_value(serde_json::json!({"mcp_servers": {
            "B": {"url": "https://example.com", "oauth": true, "headers":{"Authorization":"secret"}},
            "A": {"url": "https://example.net", "oauth": {"redirect_port":9112}},
            "no": {"url":"https://example.org", "oauth":false},
            "cmd": {"command":"unused"}
        }})).unwrap();
        let mut login = Connection::default();
        let (tx, mut rx) = mpsc::channel(1);
        login
            .handle(
                &parse_command("(login :request 5)").unwrap(),
                &cfg,
                None,
                &tx,
            )
            .await;
        assert_eq!(
            rx.recv().await.unwrap(),
            r#"(login :request 5 :servers ("A" "B"))"#
        );
        assert!(login.active.is_none());
    }

    #[tokio::test]
    async fn only_originating_connection_can_relay_or_cancel_an_active_request() {
        let cfg = Config::default();
        let (out, _rx) = mpsc::channel(1);
        let (tx, mut callback) = oneshot::channel();
        let task = tokio::spawn(std::future::pending());
        let handle = task.abort_handle();
        let mut login = Connection {
            active: Some(Pending {
                id: 8,
                callback: Some(tx),
                task,
            }),
        };
        let cmd = parse_command("(login-callback :request 8 :line correct)").unwrap();
        Connection::default().handle(&cmd, &cfg, None, &out).await;
        for line in [
            "(login-cancel :request 7)",
            "(login-callback :request 7 :line stale)",
        ] {
            login
                .handle(&parse_command(line).unwrap(), &cfg, None, &out)
                .await;
        }
        assert!(callback.try_recv().is_err());
        login.handle(&cmd, &cfg, None, &out).await;
        assert_eq!(callback.try_recv().unwrap(), "correct");
        login
            .handle(
                &parse_command("(login-cancel :request 8)").unwrap(),
                &cfg,
                None,
                &out,
            )
            .await;
        assert!(login.active.is_none());
        tokio::task::yield_now().await;
        assert!(handle.is_finished());
    }
}
