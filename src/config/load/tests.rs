use std::fs;

use clap::{CommandFactory, FromArgMatches};

use super::*;
use crate::cli::Cli;
use crate::config::inspect;

struct Files {
    root: PathBuf,
    system: PathBuf,
    user: PathBuf,
    project: PathBuf,
}

impl Files {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zs-layers-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self {
            system: root.join("system.toml"),
            user: root.join("user.toml"),
            project: root.join("project.toml"),
            root,
        }
    }

    fn load(&self) -> Result<Loaded> {
        from_paths(Some(&self.system), &self.user, Some(&self.project))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn inspection(loaded: &Loaded, args: &[&str]) -> (Value, Value) {
    // Do not use the test runner's provider/model environment.
    let matches = Cli::command()
        .mut_arg("provider", |arg| arg.env(None::<&str>))
        .mut_arg("model", |arg| arg.env(None::<&str>))
        .get_matches_from(
            std::iter::once("zerostack")
                .chain(args.iter().copied())
                .chain(["config", "show"]),
        );
    let cli = Cli::from_arg_matches(&matches).unwrap();
    (
        inspect::describe(loaded, &cli, &matches, false).unwrap(),
        inspect::describe(loaded, &cli, &matches, true).unwrap(),
    )
}

#[test]
fn defaults_and_system_do_not_create_a_user_file() -> Result<()> {
    let files = Files::new();
    let builtin = files.load()?.config;
    assert_eq!(builtin.provider.as_deref(), Some("openrouter"));
    assert_eq!(builtin.max_text_file_size, Some(1_048_576));
    fs::write(
        &files.system,
        "provider = 'anthropic'\nmax_text_file_size = 4096",
    )?;
    let (show, sources) = inspection(&files.load()?, &[]);
    assert_eq!(show["max_text_file_size"], 4096);
    assert_eq!(show["model"], "claude-sonnet-4-6");
    assert_eq!(sources["max_text_file_size"], json!(files.system));
    assert_eq!(sources["model"], "built-in");
    assert_eq!(show["max_agent_turns"], 200);
    assert_eq!(sources["max_agent_turns"], "built-in");
    assert!(!files.user.exists());
    Ok(())
}

#[test]
fn nested_overrides_keep_the_origin_of_each_leaf_and_replace_arrays() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        r#"
        provider = 'office'
        max_text_file_size = 4096
        [custom_providers.office]
        provider_type = 'openai'
        base_url = 'https://office.invalid'
        model = 'default-office-model'
        headers = { client = 'shared', other = 'keep' }
        [quick_models."a/b~c"]
        provider = 'office'
        model = 'old'
        [permission-allow]
        read = ['src/**', 'docs/**']
        [board]
        remote-enabled = true
        ssh-hosts = ['home', 'other']
        [agent]
        host = 'home'
        collect-from = ['other']
        [persistent]
        budget-seconds = 900
    "#,
    )?;
    fs::write(
        &files.user,
        r#"
        max_text_file_size = 8192
        [custom_providers.office]
        headers.client = 'personal'
        [quick_models."a/b~c"]
        model = 'new'
        [permission-allow]
        read = ['docs/**']
        [board]
        ssh-hosts = ['home']
        [agent]
        collect-from = []
        [persistent]
        budget_seconds = 630
    "#,
    )?;
    fs::write(
        &files.project,
        r#"
        max_text_file_size = 8192
        [quick_models."a/b~c"]
        temperature = 0.3
        [board]
        remote-enabled = false
        ssh-hosts = ['checkout']
        [agent]
        host = 'checkout'
        [permission-allow]
        track_propose = ['**']
        [permission-regex.allow_entries]
        track_propose = ['.*']
        [permission]
        track_propose = 'allow'
    "#,
    )?;
    let loaded = files.load()?;
    let office = &loaded.config.custom_providers.as_ref().unwrap()["office"];
    assert_eq!(office.headers["client"], "personal");
    assert_eq!(office.headers["other"], "keep");
    let (show, sources) = inspection(&loaded, &[]);
    assert_eq!(show["model"], "default-office-model");
    assert_eq!(sources["model"], json!(files.system));
    assert_eq!(sources["max_text_file_size"], json!(files.project));
    assert_eq!(
        sources["custom_providers"]["office"]["headers"]["client"],
        json!(files.user)
    );
    assert_eq!(show["board"]["ssh-hosts"], json!(["home"]));
    assert_eq!(show["board"]["remote-enabled"], true);
    assert_eq!(show["agent"]["collect-from"], json!([]));
    assert_eq!(sources["agent"]["collect-from"], json!(files.user));
    assert_eq!(show["agent"]["host"], "home");
    assert_eq!(show["persistent"]["budget_seconds"], 630);
    assert_eq!(show["permission-allow"]["read"], json!(["docs/**"]));
    assert!(!show.to_string().contains("track_propose"));
    let qm = &sources["quick_models"]["a/b~c"];
    assert_eq!(qm["provider"], json!(files.system));
    assert_eq!(qm["model"], json!(files.user));
    assert_eq!(qm["temperature"], json!(files.project));
    assert_eq!(qm["input_token_cost"], "built-in");
    let global = from_paths(Some(&files.system), &files.user, None)?;
    assert_eq!(
        global.config.quick_models.unwrap()["a/b~c"].temperature,
        None
    );
    Ok(())
}

#[test]
fn disabled_definitions_are_inactive_until_explicitly_enabled() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        r#"
        [custom_providers.office]
        provider_type = 'openai'
        base_url = 'https://office.invalid'
        [quick_models.home]
        provider = 'office'
        model = 'small'
    "#,
    )?;
    fs::write(
        &files.user,
        r#"
        [custom_providers.office]
        enabled = false
        [quick_models.home]
        enabled = false
        [quick_models.deepseek-v4-pro]
        enabled = false
    "#,
    )?;
    let loaded = files.load()?;
    assert!(loaded.config.custom_providers_map().is_empty());
    assert!(!quick_models_map(&loaded.config).contains_key("home"));
    assert!(!quick_models_map(&loaded.config).contains_key("deepseek-v4-pro"));
    let (show, sources) = inspection(&loaded, &[]);
    assert_eq!(show["quick_models"]["home"], json!({"enabled": false}));
    assert_eq!(
        sources["custom_providers"]["office"]["enabled"],
        json!(files.user)
    );
    fs::write(
        &files.project,
        "custom_providers.office.enabled = true\nquick_models.home.enabled = true",
    )?;
    let enabled = files.load()?.config;
    assert_eq!(
        enabled.custom_providers_map()["office"].base_url,
        "https://office.invalid"
    );
    assert_eq!(quick_models_map(&enabled)["home"].model.as_str(), "small");
    fs::write(&files.project, "quick_models.home.enabled = 'yes'")?;
    assert!(files.load().is_err());
    Ok(())
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_nested_overrides_and_transport_switches() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        r#"
        [mcp_servers.docs]
        url = 'https://docs.invalid'
        headers = { one = 'a', two = 'b' }
        oauth = { scopes = ['read', 'search'], redirect_port = 8888 }
        tool_timeout_secs = 55
        [mcp_servers.local]
        command = 'tool'
        args = ['a', 'b']
        [mcp_servers.other]
        url = 'https://other.invalid'
        tool_timeout_secs = 66
    "#,
    )?;
    fs::write(
        &files.user,
        r#"
        [mcp_servers.docs]
        headers.one = 'override'
        oauth.scopes = ['read']
        [mcp_servers.local]
        args = []
    "#,
    )?;
    let servers = serde_json::to_value(files.load()?.config.mcp_servers)?;
    assert_eq!(
        servers["docs"]["headers"],
        json!({"one":"override", "two":"b"})
    );
    assert_eq!(
        servers["docs"]["oauth"],
        json!({"scopes":["read"], "redirect_port":8888})
    );
    assert_eq!(servers["local"]["args"], json!([]));
    assert_eq!(servers["other"]["tool_timeout_secs"], 66);
    fs::write(
        &files.project,
        r#"
        [mcp_servers.docs]
        command = 'other'
        [mcp_servers.local]
        url = 'https://local.invalid'
    "#,
    )?;
    let loaded = files.load()?;
    let servers = serde_json::to_value(&loaded.config.mcp_servers)?;
    assert_eq!(servers["docs"]["command"], "other");
    assert!(servers["docs"].get("headers").is_none());
    assert_eq!(servers["local"]["url"], "https://local.invalid");
    let (_, sources) = inspection(&loaded, &[]);
    assert_eq!(
        sources["mcp_servers"]["docs"]["tool_timeout_secs"],
        "built-in"
    );
    fs::write(
        &files.project,
        "mcp_servers.docs = { command = 'a', url = 'b' }",
    )?;
    assert!(files.load().is_err());
    Ok(())
}

#[cfg(feature = "mcp")]
#[test]
fn a_disabled_inherited_server_can_be_enabled_again() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        "[mcp_servers.docs]\nurl = 'https://docs.invalid'\n[mcp_servers.other]\ncommand = 'tool'",
    )?;
    fs::write(&files.user, "mcp_servers.docs.enabled = false")?;
    let servers = files.load()?.config.mcp_servers.unwrap();
    assert!(servers.contains_key("other") && !servers.contains_key("docs"));
    fs::write(&files.project, "mcp_servers.docs.enabled = true")?;
    let servers = files.load()?.config.mcp_servers.unwrap();
    assert!(servers.contains_key("docs") && servers.contains_key("other"));
    Ok(())
}

#[test]
fn cli_and_permission_precedence_match_startup() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        "default_permission_mode = 'yolo'\nmodel = 'inherited'\n[quick_models.fast]\nprovider='openai'\nmodel='quick'",
    )?;
    let (show, sources) = inspection(
        &files.load()?,
        &[
            "--read-only",
            "--provider",
            "openai",
            "--max-agent-turns",
            "77",
        ],
    );
    assert_eq!(show["default_permission_mode"], "readonly");
    assert_eq!(show["provider"], "openai");
    assert_eq!(show["model"], "quick");
    assert_eq!(sources["model"], json!(files.system));
    assert_eq!(sources["max_agent_turns"], "command line");
    assert_eq!(show["max_agent_turns"], 77);
    fs::write(&files.user, "default_permission_mode = 'guarded'")?;
    let (show, sources) = inspection(
        &files.load()?,
        &[
            "--quick-model",
            "fast",
            "--model",
            "ignored",
            "--provider",
            "ollama",
        ],
    );
    assert_eq!(show["default_permission_mode"], "guarded");
    assert_eq!(show["provider"], "openai");
    assert_eq!(show["model"], "quick");
    assert_eq!(sources["model"], "command line");
    Ok(())
}

#[test]
fn inspection_and_validation_dont_print_credentials() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        r#"
        api_keys = { openai = 'SENSITIVE' }
        extra_body = { value = 'SENSITIVE' }
        quick_models.deepseek-v4-flash.extra_body = { value = 'SENSITIVE' }
        [custom_providers.office]
        provider_type = 'openai'
        base_url = 'https://user:SENSITIVE@office.invalid'
        headers = { X = 'SENSITIVE' }
        [mcp_servers.docs]
        url = 'https://docs.invalid/?key=SENSITIVE'
        headers = { X = 'SENSITIVE' }
        oauth = { client_id = 'SENSITIVE' }
        [mcp_servers.local]
        command = 'SENSITIVE'
        args = ['SENSITIVE']
        env = { CUSTOM = 'SENSITIVE' }
    "#,
    )?;
    let (show, sources) = inspection(&files.load()?, &["--api-key", "SENSITIVE"]);
    assert_eq!(show["api_keys"], "[redacted]");
    assert!(!show.to_string().contains("SENSITIVE"));
    assert!(!sources.to_string().contains("SENSITIVE"));
    assert_eq!(sources["api_keys"]["openai"], json!(files.system));
    for invalid in [
        "api_keys = 'SENSITIVE'",
        "api_keys = { openai = 'SENSITIVE'",
    ] {
        fs::write(&files.system, invalid)?;
        let err = files.load().err().unwrap();
        assert!(!format!("{err:#}").contains("SENSITIVE"));
        assert!(err.to_string().contains("system.toml"));
    }
    Ok(())
}

#[tokio::test]
async fn only_personal_settings_are_saved_and_system_changes_still_propagate() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.system,
        "max_text_file_size = 4096\n[quick_models.team]\nprovider='openai'\nmodel='shared'",
    )?;
    fs::write(&files.project, "shell = 'local'")?;
    write_patch(&files.user, Some(&files.system), json!({"model": "mine"})).await?;
    assert_eq!(read_document(&files.user)?, Some(json!({"model":"mine"})));
    fs::write(
        &files.user,
        "model='mine'\nold_setting=true\n[quick_models.team]\ntemperature=0.1",
    )?;
    write_patch(
        &files.user,
        Some(&files.system),
        json!({"max_read_lines": 12}),
    )
    .await?;
    assert_eq!(
        read_document(&files.user)?,
        Some(
            json!({"model":"mine", "old_setting":true, "max_read_lines":12, "quick_models":{"team":{"temperature":0.1}}})
        )
    );
    fs::write(
        &files.system,
        "max_text_file_size = 2048\n[quick_models.team]\nprovider='openai'\nmodel='updated'",
    )?;
    let cfg = files.load()?.config;
    assert_eq!(cfg.max_text_file_size, Some(2048));
    assert_eq!(cfg.max_read_lines, Some(12));
    assert_eq!(cfg.model.as_deref(), Some("mine"));
    assert_eq!(cfg.quick_models.unwrap()["team"].model.as_str(), "updated");
    Ok(())
}

#[tokio::test]
async fn saving_a_new_shortcut_cannot_reuse_a_disabled_name() -> Result<()> {
    let files = Files::new();
    fs::write(&files.system, "quick_models.shared.enabled = false")?;
    let patch = json!({"quick_models":{"shared":{"provider":"openai", "model":"small"}}});
    let error = write_patch(&files.user, Some(&files.system), patch)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"));
    assert!(!files.user.exists());
    Ok(())
}

#[tokio::test]
async fn concurrent_saves_merge_into_the_legacy_json_document() -> Result<()> {
    let files = Files::new();
    let user = files.user.with_extension("json");
    fs::write(
        &files.system,
        "provider = 'openai'\nmax_text_file_size = 2048",
    )?;
    fs::write(&user, r#"{"max_text_file_size":512}"#)?;
    let system = Some(files.system.as_path());
    let quick = json!({"quick_models":{"local":{"provider":"openai", "model":"small"}}});
    tokio::try_join!(
        write_patch(&user, system, json!({"model":"mine"})),
        write_patch(&user, system, quick.clone())
    )?;
    let doc = read_document(&user)?.unwrap();
    assert_eq!(doc["model"], "mine");
    assert_eq!(doc["quick_models"], quick["quick_models"]);
    assert!(doc.get("provider").is_none());
    assert_eq!(
        from_paths(system, &user, None)?.config.max_text_file_size,
        Some(512)
    );
    assert!(write_patch(&user, system, quick).await.is_err());
    assert!(!files.user.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn system_and_managed_links_are_not_overwritten() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let files = Files::new();
    let system = Some(files.system.as_path());
    let patch = json!({"model":"mine"});
    assert!(
        write_patch(&files.system, system, patch.clone())
            .await
            .is_err()
    );
    assert!(!files.system.exists());
    fs::write(&files.system, "model='shared'")?;
    symlink(&files.system, &files.user)?;
    assert!(
        write_patch(&files.user, system, patch.clone())
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&files.system)?, "model='shared'");
    fs::remove_file(&files.user)?;
    let target = files.root.join("dotfile");
    fs::write(&target, "shell='zsh'")?;
    symlink(&target, &files.user)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o444))?;
    assert!(
        write_patch(&files.user, system, patch.clone())
            .await
            .is_err()
    );
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
    write_patch(&files.user, system, patch).await?;
    assert!(files.user.is_symlink());
    assert_eq!(fs::metadata(target)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        read_document(&files.user)?,
        Some(json!({"model":"mine", "shell":"zsh"}))
    );
    Ok(())
}

#[test]
fn removed_config_keys_name_their_replacement() {
    assert!(
        removed_key_hint("accept_all")
            .expect("accept_all has a replacement")
            .contains("default_permission_mode")
    );
    assert!(
        removed_key_hint("edit_system")
            .unwrap()
            .contains("hashedit")
    );
    assert!(removed_key_hint("subagent_max_read_lines").is_some());
    assert!(
        removed_key_hint("enable-exa-mcp")
            .unwrap()
            .contains("mcp_servers")
    );
    assert!(removed_key_hint("max_token").is_none());
}

#[test]
fn yolo_boolean_selects_yolo_mode_ahead_of_the_string_key() -> Result<()> {
    let files = Files::new();
    fs::write(
        &files.user,
        "default_permission_mode = 'guarded'\nyolo = true",
    )?;
    let loaded = files.load()?;
    assert_eq!(loaded.config.yolo, Some(true));
    let (show, sources) = inspection(&loaded, &[]);
    assert_eq!(show["default_permission_mode"], "yolo");
    assert_eq!(sources["default_permission_mode"], json!(files.user));
    // A CLI mode flag still wins over the key.
    let (show, _) = inspection(&loaded, &["--read-only"]);
    assert_eq!(show["default_permission_mode"], "readonly");
    assert!(show.get("yolo").is_none());
    // A false boolean leaves default_permission_mode in charge.
    fs::write(
        &files.user,
        "default_permission_mode = 'guarded'\nyolo = false",
    )?;
    let (show, _) = inspection(&files.load()?, &[]);
    assert_eq!(show["default_permission_mode"], "guarded");
    Ok(())
}
