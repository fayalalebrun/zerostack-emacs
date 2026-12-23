use crate::extras::mcp::config::{
    DEFAULT_REDIRECT_PORT, McpServerConfig, OAuthConfig, OAuthSettings,
};
use crate::extras::mcp::oauth;

#[test]
fn url_server_without_oauth_parses() {
    let json = r#"{ "url": "https://example.com/mcp" }"#;
    let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.connect_timeout().unwrap().as_secs(), 30);
    assert_eq!(cfg.discovery_timeout().unwrap().as_secs(), 30);
    assert_eq!(cfg.tool_timeout().unwrap().as_secs(), 300);
    match cfg {
        McpServerConfig::Url { url, oauth, .. } => {
            assert_eq!(url, "https://example.com/mcp");
            assert!(oauth.is_none());
        }
        _ => panic!("expected Url variant"),
    }
}

#[test]
fn zero_disables_mcp_timeouts() {
    let json = r#"{
        "command": "server",
        "connect_timeout_secs": 0,
        "discovery_timeout_secs": 0,
        "tool_timeout_secs": 0
    }"#;
    let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.connect_timeout().is_none());
    assert!(cfg.discovery_timeout().is_none());
    assert!(cfg.tool_timeout().is_none());
}

#[test]
fn oauth_true_enables_with_defaults() {
    let json = r#"{ "url": "https://example.com/mcp", "oauth": true }"#;
    let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
    let McpServerConfig::Url { oauth, .. } = cfg else {
        panic!("expected Url variant");
    };
    let settings = oauth.unwrap().settings().expect("oauth enabled");
    assert!(settings.scopes.is_empty());
    assert!(settings.client_id.is_none());
    assert_eq!(settings.redirect_port(), DEFAULT_REDIRECT_PORT);
}

#[test]
fn oauth_false_disables() {
    let json = r#"{ "url": "https://example.com/mcp", "oauth": false }"#;
    let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
    let McpServerConfig::Url { oauth, .. } = cfg else {
        panic!("expected Url variant");
    };
    assert!(oauth.unwrap().settings().is_none());
}

#[test]
fn oauth_object_parses_fields() {
    let json = r#"{
        "url": "https://example.com/mcp",
        "oauth": { "scopes": ["read", "write"], "client_id": "abc", "redirect_port": 9123 }
    }"#;
    let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
    let McpServerConfig::Url { oauth, .. } = cfg else {
        panic!("expected Url variant");
    };
    let settings = oauth.unwrap().settings().unwrap();
    assert_eq!(
        settings.scopes,
        vec!["read".to_string(), "write".to_string()]
    );
    assert_eq!(settings.client_id.as_deref(), Some("abc"));
    assert_eq!(settings.redirect_port(), 9123);
    assert_eq!(settings.redirect_uri(), "http://127.0.0.1:9123/callback");
}

#[test]
fn default_redirect_uri_uses_loopback() {
    let settings = OAuthSettings::default();
    assert_eq!(
        settings.redirect_uri(),
        format!("http://127.0.0.1:{DEFAULT_REDIRECT_PORT}/callback")
    );
}

#[test]
fn token_filename_sanitizes_server_name() {
    assert_eq!(
        oauth::token_filename("Exa Web Search"),
        "Exa_Web_Search.json"
    );
    assert_eq!(oauth::token_filename("../etc/passwd"), "___etc_passwd.json");
    assert_eq!(oauth::token_filename("plain-name_1"), "plain-name_1.json");
}

#[test]
fn parse_callback_extracts_code_and_state() {
    let line = "GET /callback?code=abc123&state=xyz789 HTTP/1.1";
    let (code, state, _) = oauth::parse_callback(line).unwrap();
    assert_eq!(code, "abc123");
    assert_eq!(state, "xyz789");
}

#[test]
fn parse_callback_decodes_percent_escapes() {
    let line = "GET /callback?code=a%2Fb%2Bc&state=s%20t HTTP/1.1";
    let (code, state, _) = oauth::parse_callback(line).unwrap();
    assert_eq!(code, "a/b+c");
    assert_eq!(state, "s t");
}

#[test]
fn parse_callback_preserves_oauth_issuer() {
    let line = "GET /callback?code=abc&state=xyz&iss=https%3A%2F%2Fmcp.linear.app HTTP/1.1";
    let (code, state, issuer) = oauth::parse_callback(line).unwrap();
    assert_eq!(code, "abc");
    assert_eq!(state, "xyz");
    assert_eq!(issuer.as_deref(), Some("https://mcp.linear.app"));
    let (_, _, issuer) =
        oauth::parse_callback("GET /callback?code=abc&state=xyz HTTP/1.1").unwrap();
    assert!(issuer.is_none());
}

#[test]
fn parse_callback_reports_server_error() {
    let line = "GET /callback?error=access_denied HTTP/1.1";
    assert!(oauth::parse_callback(line).is_err());
}

#[test]
fn parse_callback_missing_params_errors() {
    let line = "GET /callback?code=only HTTP/1.1";
    assert!(oauth::parse_callback(line).is_err());
}

#[test]
fn percent_decode_handles_plus_and_hex() {
    assert_eq!(oauth::percent_decode("a+b"), "a b");
    assert_eq!(oauth::percent_decode("%41%42"), "AB");
    assert_eq!(oauth::percent_decode("nochange"), "nochange");
    // Malformed escape is left as-is.
    assert_eq!(oauth::percent_decode("%zz"), "%zz");
}

#[test]
fn oauth_config_round_trips_through_serde() {
    let cfg = McpServerConfig::Url {
        url: "https://example.com/mcp".to_string(),
        headers: Default::default(),
        oauth: Some(OAuthConfig::Enabled(true)),
        connect_timeout_secs: 10,
        discovery_timeout_secs: 20,
        tool_timeout_secs: 0,
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let back: McpServerConfig = serde_json::from_str(&json).unwrap();
    let McpServerConfig::Url {
        oauth,
        connect_timeout_secs,
        discovery_timeout_secs,
        tool_timeout_secs,
        ..
    } = back
    else {
        panic!("expected Url variant");
    };
    assert!(oauth.unwrap().settings().is_some());
    assert_eq!(connect_timeout_secs, 10);
    assert_eq!(discovery_timeout_secs, 20);
    assert_eq!(tool_timeout_secs, 0);
}

/// Minimal HTTP/1.1 responder: answers one request per connection, then closes.
/// Returns the base URL and a handle that serves `requests` connections.
fn spawn_mock_auth_server(requests: usize) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let body_base = base.clone();

    let handle = std::thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let Ok(read) = stream.read(&mut buf) else {
                continue;
            };
            let request = String::from_utf8_lossy(&buf[..read]).to_string();
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();

            let (status, payload) = match path.as_str() {
                // RFC 9728 protected resource metadata.
                p if p.contains("oauth-protected-resource") => (
                    "200 OK",
                    format!(
                        r#"{{"resource":"{body_base}/mcp","authorization_servers":["{body_base}/api"]}}"#
                    ),
                ),
                // RFC 8414 authorization server metadata.
                p if p.contains("oauth-authorization-server") => (
                    "200 OK",
                    format!(
                        r#"{{"issuer":"{body_base}/api","authorization_endpoint":"{body_base}/api/mcp/authorize","token_endpoint":"{body_base}/api/mcp/token","registration_endpoint":"{body_base}/api/mcp/register","response_types_supported":["code"],"grant_types_supported":["authorization_code"],"code_challenge_methods_supported":["S256"],"token_endpoint_auth_methods_supported":["none"]}}"#
                    ),
                ),
                // Dynamic client registration.
                "/api/mcp/register" => (
                    "201 Created",
                    r#"{"client_id":"mock-client","client_id_issued_at":1,"client_name":"zerostack","redirect_uris":["http://127.0.0.1:8970/callback"],"token_endpoint_auth_method":"none","grant_types":["authorization_code"],"response_types":["code"]}"#.to_string(),
                ),
                "/api/mcp/token" => (
                    "200 OK",
                    r#"{"access_token":"mock-access","refresh_token":"mock-refresh","token_type":"Bearer","expires_in":3600}"#.to_string(),
                ),
                _ => ("404 Not Found", "{}".to_string()),
            };

            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    (base, handle)
}

/// The login flow must discover metadata and build a PKCE authorization URL for
/// a server whose authorization server is a self-hosted, private address. The
/// mock listens on loopback; the address-policy regression itself is covered by
/// the live Kaneo check in the PR that added this test.
#[tokio::test]
async fn begin_login_discovers_metadata_and_builds_pkce_url() {
    let (base, handle) = spawn_mock_auth_server(4);
    let url = format!("{base}/mcp");
    let settings = OAuthSettings::default();

    let session = oauth::begin_login("mock", &url, &settings)
        .await
        .expect("begin_login should complete discovery and registration");

    let auth_url = &session.auth_url;
    assert!(
        auth_url.starts_with(&format!("{base}/api/mcp/authorize?")),
        "unexpected authorization endpoint: {auth_url}"
    );
    assert!(auth_url.contains("client_id=mock-client"), "{auth_url}");
    assert!(
        auth_url.contains("code_challenge_method=S256"),
        "{auth_url}"
    );
    assert!(
        auth_url.contains(&format!(
            "redirect_uri=http%3A%2F%2F127.0.0.1%3A{DEFAULT_REDIRECT_PORT}%2Fcallback"
        )),
        "{auth_url}"
    );

    handle.join().unwrap();
}

#[test]
fn reject_misdirected_or_malformed_callbacks() {
    for line in [
        "GET /other?code=a&state=b HTTP/1.1",
        "POST /callback?code=a&state=b HTTP/1.1",
        "GET /callback?code=a&state=b HTTP/1.1\r\nCookie: unrelated",
        "GET /callback?code=&state=b HTTP/1.1",
        "GET /callback?code=a&state= HTTP/1.1",
        "GET /callback?code=a&state=b&state=c HTTP/1.1",
        "GET /callback?code=a&state=b&iss=first&iss=second HTTP/1.1",
    ] {
        assert!(oauth::parse_callback(line).is_err(), "{line}");
    }
}

#[tokio::test]
async fn relayed_login_validates_state_and_saves_tokens_on_the_originating_host() {
    use crate::session::storage;
    let root = std::env::temp_dir().join(format!("zs-oauth-{}", uuid::Uuid::new_v4()));
    let original = storage::set_test_data_dir(Some(root.clone()));
    let file = root.join("mcp-oauth/mock.json");
    for valid in [false, true] {
        let (base, handle) = spawn_mock_auth_server(if valid { 5 } else { 4 });
        let login = oauth::begin_login("mock", &format!("{base}/mcp"), &OAuthSettings::default())
            .await
            .unwrap();
        let url = reqwest::Url::parse(&login.auth_url).unwrap();
        let (_, state) = url.query_pairs().find(|(k, _)| k == "state").unwrap();
        let state = if valid { state.as_ref() } else { "wrong" };
        let line = format!("GET /callback?state={state}&code=abc&iss={base}/api HTTP/1.1");
        let result = login.finish_relay(&line).await;
        assert_eq!(result.is_ok(), valid, "{result:?}");
        assert_eq!(file.exists(), valid);
        handle.join().unwrap();
    }
    storage::set_test_data_dir(original);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("mock-refresh")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}
