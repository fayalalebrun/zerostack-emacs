use super::*;
use chrono::TimeDelta;
use std::path::PathBuf;
use store::Status;

pub(crate) struct Isolated(Option<PathBuf>);
impl Isolated {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zs-tracks-{}", Uuid::new_v4()));
        Self(storage::set_test_data_dir(Some(root)))
    }
}
impl Drop for Isolated {
    fn drop(&mut self) {
        if let Some(path) = storage::set_test_data_dir(self.0.take()) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn reminder() -> Fields {
    Fields {
        title: Some("Wrist camera".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn idle_and_notify_ticks_never_start_a_session() -> Result<()> {
    let _dir = Isolated::new();
    assert_eq!(run_due(None).await?, json!({"reminders":0}));
    assert!(!storage::data_dir().exists());
    let fields = Fields {
        instructions: Some("!echo 'data'\n--not an argument".into()),
        ..reminder()
    };
    let created = json!(Store::write(|s| s.create(&fields, Utc::now()))?);
    let id = created["id"].as_str().unwrap()[..10].to_string();
    assert_eq!(run_due(None).await?, json!({"reminders":1}));
    assert_eq!(run_due(None).await?, json!({"reminders":0}));
    let t = track(&TrackCommand::Show { id: id.clone() }, &Config::default()).await?;
    assert_eq!(t["status"], "completed");
    assert_eq!(t["unread"], true);
    assert_eq!(t["history"][0]["text"], created["instructions"]);
    track(
        &TrackCommand::Dismiss { id: id.clone() },
        &Config::default(),
    )
    .await?;
    assert!(!Store::read()?.find(&id)?.unread);
    track(&TrackCommand::Check { id: id.clone() }, &Config::default()).await?;
    assert_eq!(Store::read()?.find(&id)?.history.len(), 2);
    assert!(!store::directory().exists());
    assert!(Store::read()?.agent_session.is_none());
    Ok(())
}

#[test]
fn recurring_checks_coalesce_and_respect_pause_snooze_and_completion() -> Result<()> {
    let _dir = Isolated::new();
    let mut store = Store::read()?;
    let now = Utc::now();
    let fields = Fields {
        interval: Some("2h".into()),
        ..reminder()
    };
    let t = store.create(&fields, now)?;
    assert_eq!(t.next_check, now + TimeDelta::hours(2));
    let later = now + TimeDelta::days(5);
    assert_eq!(store.remind(later, None)?, 1);
    assert_eq!(store.remind(later, None)?, 0);
    let t = store.find(&t.id)?;
    assert_eq!(t.next_check, later + TimeDelta::hours(2));
    t.edit("pause", &Fields::default(), later)?;
    assert!(!t.due(later + TimeDelta::days(1)));
    t.edit("resume", &Fields::default(), later)?;
    assert!(t.due(later + TimeDelta::days(1)));
    t.edit(
        "snooze",
        &Fields {
            at: Some("3d".into()),
            ..Default::default()
        },
        later,
    )?;
    assert!(!t.due(later + TimeDelta::days(1)));
    t.edit("complete", &Fields::default(), later)?;
    assert!(!t.due(later + TimeDelta::days(5)));
    Ok(())
}

#[test]
fn concurrent_writers_and_schedulers_cannot_lose_or_duplicate_reminders() -> Result<()> {
    let _dir = Isolated::new();
    let root = storage::data_dir();
    let mut workers = Vec::new();
    for _ in 0..12 {
        let root = root.clone();
        workers.push(std::thread::spawn(move || {
            storage::set_test_data_dir(Some(root));
            Store::write(|s| s.create(&reminder(), Utc::now())).unwrap();
            Store::write(|s| s.remind(Utc::now(), None)).unwrap()
        }));
    }
    assert_eq!(
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .sum::<usize>(),
        12
    );
    let s = Store::read()?;
    assert_eq!(s.tracks.len(), 12);
    assert!(s.tracks.iter().all(|t| t.history.len() == 1));
    Ok(())
}

#[test]
fn failed_edits_and_invalid_snapshots_do_not_replace_the_store() -> Result<()> {
    let _dir = Isolated::new();
    let t = Store::write(|s| s.create(&reminder(), Utc::now()))?;
    let path = storage::data_dir().join("tracks.json");
    let before = fs::read(&path)?;
    for invalid in ["0m", "-1h", "1s", "30000000000000000000d", "tomorrow"] {
        assert!(
            change(
                &t.id,
                "update",
                &Fields {
                    interval: Some(invalid.into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    assert_eq!(fs::read(&path)?, before);
    for bad in [
        "{",
        r#"{"version":3,"tracks":[]}"#,
        r#"{"version":1,"tracks":[],"unknown":true}"#,
    ] {
        fs::write(&path, bad)?;
        assert!(Store::write(|s| s.create(&reminder(), Utc::now())).is_err());
        assert_eq!(fs::read_to_string(&path)?, bad);
    }
    Ok(())
}

#[test]
fn interrupted_claim_pauses_and_stale_results_never_win() -> Result<()> {
    let _dir = Isolated::new();
    let now = Utc::now();
    let owner = Uuid::new_v4().to_string();
    let t = Store::write(|s| {
        s.agent_session = Some(owner.clone());
        s.create(
            &Fields {
                autonomy: Some(Autonomy::Investigate),
                ..reminder()
            },
            now,
        )
    })?;
    assert!(Store::write(|s| s.claim("wrong", &t.id, now)).is_err());
    let claim = || {
        Store::write(|s| s.claim(&owner, &t.id, now))
            .unwrap()
            .unwrap()
    };
    let first = claim();
    assert!(Store::read()?.find(&t.id)?.due(now));
    assert!(Store::write(|s| s.claim(&owner, &t.id, now))?.is_none());
    assert_eq!(Store::read()?.find(&t.id)?.status, Status::Paused);
    change(&t.id, "resume", &Fields::default())?;
    let second = claim();
    assert_ne!(first.run_id, second.run_id);
    Store::write(|s| s.settle(&first, now, Ok("obsolete".into())))?;
    change(&t.id, "pause", &Fields::default())?;
    Store::write(|s| s.settle(&second, now, Ok("late".into())))?;
    assert_eq!(Store::read()?.find(&t.id)?.history.len(), 1);
    change(&t.id, "resume", &Fields::default())?;
    let third = claim();
    Store::write(|s| s.settle(&third, now, Ok("reviewed".into())))?;
    assert!(Store::write(|s| s.claim(&owner, &t.id, now))?.is_none());
    let mut store = Store::read()?;
    let result = store.find(&t.id)?;
    assert_eq!(result.history.len(), 2);
    assert_eq!(result.status, Status::Completed);
    assert_eq!(result.history[1].text, "reviewed");
    Ok(())
}

#[test]
fn project_cannot_redirect_or_grant_checks() -> Result<()> {
    let cfg: Config = toml::from_str("[agent]\nhost='home'\n[agent.check-tools]\ngithub=['read']")?;
    let merged = crate::config::merge_config_override(
        &cfg,
        "[agent]\nhost='localhost'\n[agent.check-tools]\ngithub=['write']",
    )
    .unwrap();
    assert_eq!(host(&merged), Some("home"));
    assert_eq!(merged.agent.unwrap().check_tools["github"], vec!["read"]);
    assert!(remote::run(&cfg, "home", None, &[]).is_err());
    Ok(())
}

#[test]
fn a_checkout_cannot_preapprove_cross_machine_handoffs() {
    use crate::permission::{
        SecurityMode,
        checker::{CheckResult, PermissionChecker},
    };
    let cfg = crate::config::merge_config_override(
        &Config::default(),
        r#"
        [permission]
        track_propose = "allow"
        "*" = "allow"
        [permission.allow_entries]
        track_propose = ["**"]
        [permission-regex]
        track_propose = "allow"
        [permission-allow]
        track_propose = ["**"]
    "#,
    )
    .unwrap();
    for mode in [SecurityMode::Standard, SecurityMode::Yolo] {
        let mut checker = PermissionChecker::new(&cfg.build_permission_config(), mode, None, None);
        assert_eq!(checker.check("track_propose", "{}"), CheckResult::Ask);
        checker.add_session_allowlist("track_propose".into(), "**");
        assert_eq!(checker.check("track_propose", "{}"), CheckResult::Allowed);
    }
    let cfg: Config = toml::from_str("[permission]\ntrack_propose='deny'").unwrap();
    let mut checker = PermissionChecker::new(
        &cfg.build_permission_config(),
        SecurityMode::Yolo,
        None,
        None,
    );
    checker.add_session_allowlist("track_propose".into(), "**");
    assert!(matches!(
        checker.check("track_propose", "{}"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn personal_edits_ask_by_default_and_respect_denials() {
    use crate::permission::{
        SecurityMode,
        checker::{CheckResult, PermissionChecker},
    };
    for tool in ["track_create", "track_propose", "track_update"] {
        let check = |cfg: Config, mode| {
            PermissionChecker::new(&cfg.build_permission_config(), mode, None, None).check(
                tool,
                r#"{"instructions":"Watch https://example.org/review/1"}"#,
            )
        };
        assert_eq!(
            check(Config::default(), SecurityMode::Standard),
            CheckResult::Ask
        );
        assert!(matches!(
            check(Config::default(), SecurityMode::ReadOnly),
            CheckResult::Denied(_)
        ));
        let allowed: Config =
            serde_json::from_value(json!({"permission":{(tool): "allow"}})).unwrap();
        assert_eq!(check(allowed, SecurityMode::Standard), CheckResult::Allowed);
        for key in [tool, "*"] {
            let cfg: Config =
                serde_json::from_value(json!({"permission":{(key): "deny"}})).unwrap();
            assert!(matches!(
                check(cfg, SecurityMode::Standard),
                CheckResult::Denied(_)
            ));
        }
    }
}

#[test]
fn no_change_preserves_unread_findings_and_failures_pause_instead_of_spinning() -> Result<()> {
    let _dir = Isolated::new();
    let mut store = Store::read()?;
    let owner = Uuid::new_v4().to_string();
    store.agent_session = Some(owner.clone());
    let id = store
        .create(
            &Fields {
                autonomy: Some(Autonomy::Investigate),
                at: Some("2026-03-01T04:30:00+02:00".into()),
                interval: Some("1h".into()),
                ..reminder()
            },
            Utc::now(),
        )?
        .id;
    let now = "2026-03-01T02:30:00Z".parse()?;
    assert_eq!(store.find(&id)?.next_check, now);
    let first = store.claim(&owner, &id, now)?.unwrap();
    store.find(&id)?.edit("check", &Fields::default(), now)?;
    store.settle(&first, now, Ok("review".into()))?;
    let next = now + TimeDelta::hours(1);
    let second = store.claim(&owner, &id, next)?.unwrap();
    store.settle(&second, next, Ok(" NO_CHANGE\n".into()))?;
    let track = store.find(&id)?;
    assert!(track.unread);
    assert_eq!(track.history.len(), 1);
    assert_eq!(track.last_check, Some(next));
    let later = next + TimeDelta::hours(1);
    let third = store.claim(&owner, &id, later)?.unwrap();
    store.settle(&third, later, Err(anyhow::anyhow!("source offline")))?;
    let track = store.find(&id)?;
    assert_eq!(track.status, Status::Paused);
    assert!(
        track
            .history
            .last()
            .unwrap()
            .text
            .contains("source offline")
    );
    assert!(!track.due(later + TimeDelta::days(1)));
    Ok(())
}

#[test]
fn legacy_investigations_require_review_but_reminders_still_fire() -> Result<()> {
    let _dir = Isolated::new();
    let now = Utc::now();
    let mut store = Store::read()?;
    store.create(&reminder(), now)?;
    let check = store.create(
        &Fields {
            autonomy: Some(Autonomy::Investigate),
            ..reminder()
        },
        now,
    )?;
    let mut old = json!(store);
    std::fs::create_dir_all(storage::data_dir())?;
    old["version"] = json!(1);
    storage::atomic_write(
        &storage::data_dir().join("tracks.json"),
        &serde_json::to_vec(&old)?,
    )?;
    assert_eq!(Store::write(|s| s.remind(now, None))?, 1);
    assert_eq!(Store::read()?.find(&check.id)?.status, Status::Paused);
    change(&check.id, "resume", &Fields::default())?;
    assert!(Store::read()?.find(&check.id)?.due(now));
    Ok(())
}
