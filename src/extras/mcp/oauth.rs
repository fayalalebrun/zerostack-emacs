//! OAuth 2.0 (authorization code + PKCE) support for URL-based MCP servers.
//!
//! Tokens are persisted per server under `<data_dir>/mcp-oauth/<server>.json`
//! (mode 0600 on unix) via a file-backed [`CredentialStore`]. The interactive
//! login is driven from the `mcp-login` command in Emacs; afterwards the
//! stored refresh token lets startup reconnect without a browser.

use std::future::Future;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    CredentialRefreshGuard, CredentialStore, StoredCredentials,
};

use super::config::OAuthSettings;

const CLIENT_NAME: &str = "zerostack";

fn oauth_dir() -> PathBuf {
    crate::session::storage::data_dir().join("mcp-oauth")
}

/// Sanitize a server name into a single safe filename component.
pub(crate) fn token_filename(server_name: &str) -> String {
    let sanitized: String = server_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{sanitized}.json")
}

fn token_path(server_name: &str) -> PathBuf {
    oauth_dir().join(token_filename(server_name))
}

/// File-backed credential store. One JSON file per MCP server.
struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    fn new(server_name: &str) -> Self {
        Self {
            path: token_path(server_name),
        }
    }

    fn read_blocking(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(AuthError::InternalError(format!("read token file: {e}"))),
        };
        let creds = serde_json::from_slice(&bytes)
            .map_err(|e| AuthError::InternalError(format!("parse token file: {e}")))?;
        Ok(Some(creds))
    }

    fn write_blocking(&self, creds: &StoredCredentials) -> Result<(), AuthError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AuthError::InternalError(format!("create token dir: {e}")))?;
        }
        let bytes = serde_json::to_vec_pretty(creds)
            .map_err(|e| AuthError::InternalError(format!("serialize token: {e}")))?;
        // Two independent board/session logins can finish at the same time.
        crate::session::storage::atomic_write(&self.path, &bytes)
            .map_err(|e| AuthError::InternalError(format!("persist token file: {e}")))
    }

    fn clear_blocking(&self) -> Result<(), AuthError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AuthError::InternalError(format!("remove token file: {e}"))),
        }
    }
}

// The `CredentialStore` trait is declared with `#[async_trait]`, so its methods
// desugar to `-> Pin<Box<dyn Future + Send>>`. We implement that shape directly
// to avoid pulling in the `async-trait` proc-macro as a dependency.
type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AuthError>> + Send + 'a>>;

impl CredentialStore for FileCredentialStore {
    fn acquire_refresh_guard<'life0, 'async_trait>(
        &'life0 self,
    ) -> StoreFuture<'async_trait, Option<CredentialRefreshGuard>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        // Atomic saves replace the JSON inode. Keep a stable sibling file so
        // every process locks the same inode across token rotations.
        let path = self.path.with_extension("lock");
        Box::pin(async move {
            let file = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut options = std::fs::OpenOptions::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let file = options
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)?;
                file.lock()?;
                Ok(file)
            })
            .await
            .map_err(|e| AuthError::InternalError(format!("refresh lock task: {e}")))?
            .map_err(|e| AuthError::InternalError(format!("lock token file: {e}")))?;
            Ok(Some(CredentialRefreshGuard::new(file)))
        })
    }

    fn load<'life0, 'async_trait>(
        &'life0 self,
    ) -> StoreFuture<'async_trait, Option<StoredCredentials>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.read_blocking() })
    }

    fn save<'life0, 'async_trait>(
        &'life0 self,
        credentials: StoredCredentials,
    ) -> StoreFuture<'async_trait, ()>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.write_blocking(&credentials) })
    }

    fn clear<'life0, 'async_trait>(&'life0 self) -> StoreFuture<'async_trait, ()>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.clear_blocking() })
    }
}

/// Delete the stored token for a server. Returns whether a file was removed.
pub fn logout(server_name: &str) -> anyhow::Result<bool> {
    let path = token_path(server_name);
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path)?;
    Ok(true)
}

/// Create the OAuth manager for a server URL.
///
/// rmcp resolves the authorization server through an SSRF filter that rejects
/// private, carrier-grade-NAT and loopback addresses unless the base URL names
/// one of them. Self-hosted MCP servers routinely live on a LAN or Tailscale
/// name (`100.64.0.0/10`), and a name in the server host's `/etc/hosts` can
/// point at `127.0.0.1` behind a local reverse proxy. Allow private and
/// loopback addresses here: the URL comes from the user's own config, not from
/// a remote peer. Link-local and other blocked ranges stay rejected.
///
/// This uses zerostack's patched rmcp copy in `vendor/rmcp`; see
/// `docs/RMCP_PATCH.md`.
async fn auth_manager(url: &str) -> anyhow::Result<AuthorizationManager> {
    AuthorizationManager::new_allowing_private_and_loopback_addresses(url)
        .await
        .map_err(|e| anyhow::anyhow!("OAuth init failed: {e}"))
}

/// Build an [`AuthClient`] for a server that already has stored credentials.
///
/// Returns an error (without prompting) when no usable token is stored, so the
/// caller can tell the user to select `mcp-login`.
pub async fn build_auth_client(
    server_name: &str,
    url: &str,
    _settings: &OAuthSettings,
) -> anyhow::Result<AuthClient<reqwest::Client>> {
    let mut manager = auth_manager(url).await?;
    manager.set_credential_store(FileCredentialStore::new(server_name));

    let restored = manager
        .initialize_from_store()
        .await
        .map_err(|e| anyhow::anyhow!("OAuth restore failed: {e}"))?;
    if !restored {
        anyhow::bail!("no OAuth token stored; select `mcp-login` in Emacs for {server_name}");
    }

    Ok(AuthClient::new(reqwest::Client::new(), manager))
}

/// Result of starting an interactive login: the URL to open and the live session.
pub struct LoginSession {
    pub auth_url: String,
    session: AuthorizationSession,
    redirect_port: u16,
}

/// Begin an interactive OAuth login: discover metadata, register/authorize, and
/// return the URL the user must open. Call [`LoginSession::wait_for_callback`]
/// to complete the flow.
pub async fn begin_login(
    server_name: &str,
    url: &str,
    settings: &OAuthSettings,
) -> anyhow::Result<LoginSession> {
    let mut manager = auth_manager(url).await?;
    manager.set_credential_store(FileCredentialStore::new(server_name));

    // rmcp 3 returns the resolved metadata plus how it was found; the manager
    // still has to be told about it before a session can be created.
    let resolution = manager
        .resolve_metadata()
        .await
        .map_err(|e| anyhow::anyhow!("OAuth metadata discovery failed: {e}"))?;
    manager.set_metadata(resolution.metadata);

    let redirect_uri = settings.redirect_uri();
    let request = AuthorizationRequest::new(redirect_uri.clone())
        .with_scopes(settings.scopes.iter().map(String::as_str))
        .with_client_name(CLIENT_NAME);

    // A failed setup hands the manager back so a caller could retry; the
    // login flow has nothing to retry with, so keep the error.
    let session = AuthorizationSession::new(manager, request)
        .await
        .map_err(|(_, e)| anyhow::anyhow!("OAuth authorization setup failed: {e}"))?;

    Ok(LoginSession {
        auth_url: session.get_authorization_url().to_string(),
        session,
        redirect_port: settings.redirect_port(),
    })
}

impl LoginSession {
    /// Run a one-shot loopback listener to catch the redirect, then exchange the
    /// code for a token (persisted via the credential store). Times out after
    /// `timeout`.
    pub async fn wait_for_callback(self, timeout: Duration) -> anyhow::Result<()> {
        let port = self.redirect_port;
        let captured =
            tokio::task::spawn_blocking(move || listen_for_callback(port, timeout)).await??;
        self.exchange(captured).await
    }

    /// The Emacs loopback listener relays only the callback request line. The
    /// PKCE verifier and issuer/state checks stay here on the target machine.
    pub async fn finish_relay(self, line: &str) -> anyhow::Result<()> {
        let (code, state, issuer) = parse_callback(line)?;
        self.exchange(CapturedCode {
            code,
            state,
            issuer,
        })
        .await
    }

    async fn exchange(self, captured: CapturedCode) -> anyhow::Result<()> {
        self.session
            .handle_callback_with_issuer(
                &captured.code,
                &captured.state,
                captured.issuer.as_deref(),
            )
            .await
            .map_err(|e| anyhow::anyhow!("OAuth token exchange failed: {e}"))?;
        Ok(())
    }
}

struct CapturedCode {
    code: String,
    state: String,
    issuer: Option<String>,
}

/// Blocking single-request loopback HTTP listener for the OAuth redirect.
fn listen_for_callback(port: u16, timeout: Duration) -> anyhow::Result<CapturedCode> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| anyhow::anyhow!("cannot bind 127.0.0.1:{port} for OAuth redirect: {e}"))?;
    listener.set_nonblocking(false).ok();

    let deadline = std::time::Instant::now() + timeout;
    // Poll accept with a short read timeout so the overall deadline is honored.
    listener
        .set_nonblocking(true)
        .map_err(|e| anyhow::anyhow!("listener config failed: {e}"))?;

    loop {
        if std::time::Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for OAuth redirect on port {port}");
        }
        match listener.accept() {
            Ok((mut stream, _addr)) => {
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let request_line = read_request_line(&mut stream)?;
                let (code, state, issuer) = parse_callback(&request_line)?;
                let body = "<html><body><h3>zerostack: authorization complete.</h3>You can close this tab and return to the terminal.</body></html>";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                return Ok(CapturedCode {
                    code,
                    state,
                    issuer,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(anyhow::anyhow!("accept failed: {e}")),
        }
    }
}

fn read_request_line(stream: &mut std::net::TcpStream) -> anyhow::Result<String> {
    let mut buf = [0u8; 4096];
    let n = stream
        .read(&mut buf)
        .map_err(|e| anyhow::anyhow!("read redirect request failed: {e}"))?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let first = text
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("empty redirect request"))?;
    Ok(first.to_string())
}

/// Parse `GET /callback?code=...&state=... HTTP/1.1` and return (code, state).
pub(crate) fn parse_callback(
    request_line: &str,
) -> anyhow::Result<(String, String, Option<String>)> {
    let invalid = || anyhow::anyhow!("malformed OAuth callback");
    let query = request_line
        .strip_prefix("GET /callback?")
        .and_then(|value| value.split_once(' '))
        .filter(|(query, protocol)| {
            query.len() <= 8192
                && !query.chars().any(|c| c.is_whitespace() || c.is_control())
                && matches!(*protocol, "HTTP/1.1" | "HTTP/1.0")
        })
        .ok_or_else(invalid)?
        .0;

    let mut code = None;
    let mut state = None;
    let mut issuer = None;
    let mut error = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let slot = match k {
            "code" => &mut code,
            "state" => &mut state,
            "iss" => &mut issuer,
            "error" => &mut error,
            _ => continue,
        };
        if slot.replace(percent_decode(v)).is_some() {
            return Err(invalid());
        }
    }

    if error.is_some() {
        anyhow::bail!("authorization was denied or failed");
    }
    match (code, state) {
        (Some(code), Some(state)) if !code.is_empty() && !state.is_empty() => {
            Ok((code, state, issuer))
        }
        _ => anyhow::bail!("redirect missing code or state"),
    }
}

/// Minimal percent-decoding for query values (handles `%XX` and `+`).
pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn refresh_guard_serializes_same_server_across_atomic_saves() {
        let dir = std::env::temp_dir().join(format!("mcp-oauth-{}", uuid::Uuid::new_v4()));
        let store = |name| FileCredentialStore {
            path: dir.join(token_filename(name)),
        };
        let first = store("a");
        let second = store("a");
        let guard = first.acquire_refresh_guard().await.unwrap().unwrap();
        crate::session::storage::atomic_write(&first.path, b"old").unwrap();
        crate::session::storage::atomic_write(&first.path, b"new").unwrap();
        let mut waiting = second.acquire_refresh_guard();
        assert!(
            timeout(Duration::from_millis(100), &mut waiting)
                .await
                .is_err()
        );
        let other = timeout(Duration::from_secs(5), store("b").acquire_refresh_guard())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(guard);
        let next = timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop((next, other));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refresh_guard_fails_closed_when_lock_cannot_be_created() {
        let store = FileCredentialStore {
            path: std::env::current_exe().unwrap().join("server.json"),
        };
        assert!(store.acquire_refresh_guard().await.is_err());
    }
}
