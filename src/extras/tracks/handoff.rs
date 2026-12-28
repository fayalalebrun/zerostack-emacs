//! Outbox on the coding machine; responsibilities only on the personal host.
//! Live delivery and timer collection can race. Both use the same immutable
//! proposal UUID as the track ID. A receipt is sent only after the owner saves.
use std::io::{self, Read};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use super::store::{self, Fields, Store, Track};
use crate::config::{BoardConfig, Config};
use crate::extras::program::live_image;
use crate::session::storage;

const BATCH: usize = 16;
const MAX_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    /// None means the source is on the owner. An alias is a label, never a
    /// request to SSH. Only a client with a matching board session can open it.
    pub host: Option<String>,
    pub session: Uuid,
    /// Compare retries with the original proposal, not the user-editable track.
    digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub id: Uuid,
    pub session: Uuid,
    fields: Fields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub track_id: Uuid,
    pub session: Uuid,
}

impl Proposal {
    pub fn new(session: Uuid, mut fields: Fields, now: DateTime<Utc>) -> Result<Self> {
        ensure!(
            fields.session.is_none(),
            "the daemon supplies the originating session"
        );
        ensure!(
            fields.instructions.is_some(),
            "include the context and what to report in instructions"
        );
        let validated = Track::new(&fields, now)?;
        // Two hours means two hours from the request, not from reconnection.
        fields.at = Some(validated.next_check.to_rfc3339());
        Ok(Self {
            id: validated.id.parse()?,
            session,
            fields,
        })
    }

    pub fn receipt(&self) -> Receipt {
        Receipt {
            track_id: self.id,
            session: self.session,
        }
    }

    fn validated_bytes(&self) -> Result<Vec<u8>> {
        ensure!(
            !self.id.is_nil() && !self.session.is_nil(),
            "missing handoff identity"
        );
        ensure!(
            self.fields.session.is_none() && self.fields.instructions.is_some(),
            "invalid handoff fields"
        );
        DateTime::parse_from_rfc3339(self.fields.at.as_deref().context("missing deadline")?)?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "handoff too large");
        Ok(bytes)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outbox {
    version: u8,
    pending: Vec<Proposal>,
    receipts: Vec<Receipt>,
}

impl Outbox {
    fn read() -> Result<Self> {
        let bytes = match std::fs::read(storage::data_dir().join("track-handoffs.json")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    pending: vec![],
                    receipts: vec![],
                });
            }
            Err(e) => return Err(e.into()),
        };
        let outbox: Self = serde_json::from_slice(&bytes).context("invalid track-handoffs.json")?;
        ensure!(outbox.version == 1, "unsupported handoff version");
        Ok(outbox)
    }

    fn save(&self) -> Result<()> {
        storage::atomic_write(
            &storage::data_dir().join("track-handoffs.json"),
            &serde_json::to_vec(self)?,
        )
    }
}

pub fn enqueue(proposal: &Proposal) -> Result<()> {
    proposal.validated_bytes()?;
    let _guard = store::lock("track-handoffs.lock")?;
    let mut outbox = Outbox::read()?;
    outbox.pending.push(proposal.clone());
    outbox.save()
}

pub fn pending(session: Uuid) -> Result<Vec<Proposal>> {
    Ok(Outbox::read()?
        .pending
        .into_iter()
        .filter(|p| p.session == session)
        .collect())
}

pub fn delivered(receipt: Receipt) -> Result<bool> {
    Ok(Outbox::read()?.receipts.contains(&receipt))
}

pub fn acknowledge(receipts: &[Receipt]) -> Result<()> {
    let _guard = store::lock("track-handoffs.lock")?;
    let mut outbox = Outbox::read()?;
    for receipt in receipts {
        if outbox.receipts.contains(receipt) {
            continue;
        }
        let index = outbox
            .pending
            .iter()
            .position(|p| p.receipt() == *receipt)
            .context("unknown handoff receipt")?;
        outbox.pending.remove(index);
        outbox.receipts.push(*receipt);
    }
    // The permanent deduplication record lives at the owner; on the source
    // only recent confirmations are needed by waiting tools and late replies.
    outbox
        .receipts
        .drain(..outbox.receipts.len().saturating_sub(128));
    outbox.save()
}

fn accept(source: Option<&str>, batch: &[Proposal]) -> Result<Vec<Receipt>> {
    ensure!(
        source.is_none_or(BoardConfig::valid_host),
        "invalid handoff source"
    );
    ensure!(batch.len() <= BATCH, "too many proposals");
    Store::write(|s| {
        for p in batch {
            let digest = format!("{:x}", Sha256::digest(p.validated_bytes()?));
            let id = p.id.to_string();
            if let Some(existing) = s.tracks.iter().find(|t| t.id == id) {
                // An edit, a completion or an unread observation must survive
                // a retry after the previous acknowledgement was lost.
                // A collector may spell the same machine differently than the
                // live client (`user@host` vs an alias). Keep the first label,
                // but require identical content.
                ensure!(
                    existing
                        .origin
                        .as_ref()
                        .is_some_and(|o| o.session == p.session && o.digest == digest),
                    "handoff identity conflict"
                );
                continue;
            }
            let mut track = Track::new(&p.fields, Utc::now())?;
            // A source machine may propose work, not issue personal chat commands.
            track.require_review(Utc::now());
            track.id = id;
            track.origin = Some(Origin {
                session: p.session,
                host: source.map(str::to_owned),
                digest,
            });
            if source.is_none() {
                track.sessions.push(p.session.to_string());
            }
            s.tracks.push(track);
        }
        Ok(batch.iter().map(Proposal::receipt).collect())
    })
}

/// Private transport endpoints, not user-facing forms. The payload travels
/// over stdin, never through an argument list, shell or model prompt.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Command {
    Relay {
        session: Uuid,
        #[arg(long)]
        source: Option<String>,
    },
    Receive {
        session: Uuid,
        #[arg(long)]
        source: Option<String>,
    },
    Pending,
    Ack,
}

fn enabled(cfg: &Config, source: &str) -> bool {
    cfg.board
        .iter()
        .flat_map(|b| b.hosts())
        .any(|h| h == source)
}

fn input<T: serde::de::DeserializeOwned>() -> Result<T> {
    let mut bytes = vec![];
    io::stdin()
        .lock()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "handoff too large");
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn dispatch(command: &Command, cfg: &Config) -> Result<()> {
    match command {
        Command::Relay { session, source } => {
            ensure!(
                source.as_deref().is_none_or(|s| enabled(cfg, s)),
                "source not enabled in the global board configuration"
            );
            // Only the client's global config chooses where to send the bytes.
            if let Some(owner) = super::host(cfg) {
                let mut args = vec![
                    "track-handoff".into(),
                    "receive".into(),
                    session.to_string(),
                ];
                if source.as_deref() != Some(owner) {
                    args.push(format!(
                        "--source={}",
                        source.as_deref().unwrap_or("localhost")
                    ));
                }
                return super::remote::run(cfg, owner, None, &args);
            }
            receive(*session, source.as_deref())?;
        }
        Command::Receive { session, source } => {
            ensure!(
                super::host(cfg).is_none(),
                "the selected agent host must own the agent locally"
            );
            receive(*session, source.as_deref())?;
        }
        Command::Pending => {
            let mut outbox = Outbox::read()?;
            outbox.pending.truncate(BATCH);
            println!("{}", serde_json::to_string(&outbox.pending)?);
        }
        Command::Ack => {
            let receipts: Vec<Receipt> = input()?;
            ensure!(receipts.len() <= BATCH, "too many receipts");
            acknowledge(&receipts)?;
        }
    }
    Ok(())
}

fn receive(session: Uuid, source: Option<&str>) -> Result<()> {
    let p: Proposal = input()?;
    ensure!(session == p.session, "handoff session mismatch");
    let receipts = accept(source, &[p])?;
    println!("{}", serde_json::to_string(&receipts[0])?);
    Ok(())
}

// Run the existing SSH transport in a child: it replaces itself with ssh.
// Bound both the response and lifetime; a broken source must not stall ticks.
async fn exchange(host: &str, operation: &str, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = tokio::process::Command::new(live_image()?)
        .args(["emacs-remote", host, "--", "track-handoff", operation])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).await?;
    }
    let mut output = vec![];
    // Account for array delimiters, commas and the trailing newline.
    let limit = (MAX_BYTES + 1) * BATCH as u64 + 2;
    child
        .stdout
        .take()
        .context("missing SSH output")?
        .take(limit + 1)
        .read_to_end(&mut output)
        .await?;
    ensure!(output.len() as u64 <= limit, "oversized handoff batch");
    ensure!(
        child.wait().await?.success(),
        "SSH handoff {operation} failed"
    );
    Ok(output)
}

async fn pull(host: &str) -> Result<()> {
    let batch: Vec<Proposal> = serde_json::from_slice(&exchange(host, "pending", &[]).await?)?;
    if !batch.is_empty() {
        let receipts = accept(Some(host), &batch)?;
        exchange(host, "ack", &serde_json::to_vec(&receipts)?).await?;
    }
    Ok(())
}

fn collect_local() -> Result<()> {
    let mut batch = Outbox::read()?.pending;
    batch.truncate(BATCH);
    if !batch.is_empty() {
        acknowledge(&accept(None, &batch)?)?;
    }
    Ok(())
}

pub async fn collect(cfg: &Config) {
    if let Err(e) = collect_local() {
        eprintln!("Local track handoffs: {e:#}");
    }
    let Some(agent) = &cfg.agent else { return };
    let mut tasks = tokio::task::JoinSet::new();
    for source in &agent.collect_from {
        if !enabled(cfg, source) {
            eprintln!("Track source {source} is not enabled in the global board configuration");
            continue;
        }
        let host = source.clone();
        tasks.spawn(async move {
            if let Err(e) = tokio::time::timeout(Duration::from_secs(20), pull(&host))
                .await
                .context("timed out")
                .and_then(|r| r)
            {
                eprintln!("Track handoffs from {host}: {e:#}");
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        if let Err(e) = result {
            eprintln!("Track collection failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{store::Status, tests::Isolated};
    use super::*;
    use chrono::TimeDelta;
    use serde_json::json;

    fn draft() -> Proposal {
        Proposal::new(
            Uuid::new_v4(),
            Fields {
                title: Some("Review".to_owned()),
                instructions: Some("Check https://example.org/42\n--not a command".to_owned()),
                at: Some("2h".to_owned()),
                interval: Some("1d".to_owned()),
                ..Default::default()
            },
            "2026-03-01T10:00:00Z".parse().unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn imported_investigations_need_owner_review() -> Result<()> {
        let _dir = Isolated::new();
        let mut p = draft();
        p.fields.autonomy = Some(store::Autonomy::Investigate);
        accept(Some("coding"), &[p])?;
        let track = &Store::read()?.tracks[0];
        assert_eq!(track.status, Status::Paused);
        assert!(track.unread);
        Ok(())
    }

    #[test]
    fn lost_receipt_reuses_the_original_id_deadline_and_state() -> Result<()> {
        let _dir = Isolated::new();
        let p = draft();
        enqueue(&p)?;
        assert!(!storage::data_dir().join("tracks.json").exists());
        let batch = pending(p.session)?;
        assert!(pending(Uuid::new_v4())?.is_empty());
        let first = accept(Some("coding"), &batch)?;
        assert_eq!(first, vec![p.receipt()]);
        let id = p.id.to_string();
        let now: DateTime<Utc> = "2026-03-01T12:00:00Z".parse()?;
        let t = &Store::read()?.tracks[0];
        assert_eq!(t.next_check, now);
        assert!(t.sessions.is_empty());
        assert_eq!(t.origin.as_ref().unwrap().host.as_deref(), Some("coding"));
        assert!(!delivered(p.receipt())?);
        Store::write(|s| {
            s.remind(now, None)?;
            s.find(&id)?.edit("pause", &Fields::default(), now)
        })?;
        let retry = accept(Some("coding"), &pending(p.session)?)?;
        assert_eq!(retry, first);
        let store = Store::read()?;
        assert_eq!(store.tracks.len(), 1);
        let t = &store.tracks[0];
        assert_eq!(t.status, Status::Paused);
        assert_eq!(t.next_check, now + TimeDelta::days(1));
        assert!(t.unread);
        assert_eq!(t.history.len(), 1);
        let bad = Receipt {
            session: Uuid::new_v4(),
            ..p.receipt()
        };
        assert!(acknowledge(&[bad]).is_err());
        assert_eq!(pending(p.session)?.len(), 1);
        acknowledge(&retry)?;
        acknowledge(&first)?;
        assert!(pending(p.session)?.is_empty());
        assert!(delivered(p.receipt())?);
        Ok(())
    }

    #[tokio::test]
    async fn local_collection_works_with_no_client_or_provider() -> Result<()> {
        let _dir = Isolated::new();
        let p = draft();
        enqueue(&p)?;
        collect(&Config::default()).await;
        assert!(delivered(p.receipt())?);
        assert_eq!(
            Store::read()?.tracks[0].sessions,
            vec![p.session.to_string()]
        );
        assert!(!store::directory().exists());
        Ok(())
    }

    #[test]
    fn relay_and_collector_can_commit_the_same_proposal_concurrently() -> Result<()> {
        let _dir = Isolated::new();
        let p = draft();
        enqueue(&p)?;
        let mut threads = Vec::new();
        for _ in 0..4 {
            let root = storage::data_dir();
            let p = p.clone();
            threads.push(std::thread::spawn(move || {
                storage::set_test_data_dir(Some(root));
                let batch = accept(Some("coding"), &[p]).unwrap();
                acknowledge(&batch).unwrap();
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(Store::read()?.tracks.len(), 1);
        assert_eq!(Outbox::read()?.receipts, vec![p.receipt()]);
        Ok(())
    }

    #[test]
    fn malformed_or_spoofed_handoffs_do_not_mutate_either_store() -> Result<()> {
        let _dir = Isolated::new();
        let p = draft();
        let mut invalid = p.clone();
        invalid.fields.session = Some(Uuid::new_v4().to_string());
        assert!(Proposal::new(p.session, invalid.fields.clone(), Utc::now()).is_err());
        assert!(accept(Some("coding"), &[p.clone(), invalid]).is_err());
        assert!(accept(Some("-host"), std::slice::from_ref(&p)).is_err());
        let mut wire = json!(p);
        wire["fields"]["host"] = json!("other");
        assert!(serde_json::from_value::<Proposal>(wire).is_err());
        assert!(!storage::data_dir().join("tracks.json").exists());
        let path = storage::data_dir().join("track-handoffs.json");
        for bad in ["{", r#"{"version":2,"pending":[],"receipts":[]}"#] {
            std::fs::write(&path, bad)?;
            assert!(enqueue(&p).is_err());
            assert_eq!(std::fs::read_to_string(&path)?, bad);
        }
        Ok(())
    }

    #[test]
    fn retries_require_the_original_proposal_even_after_an_edit() -> Result<()> {
        let _dir = Isolated::new();
        let p = draft();
        let one = std::slice::from_ref(&p);
        let receipts = accept(Some("coding"), one)?;
        Store::write(|s| {
            let t = s.find(&p.id.to_string())?;
            t.edit(
                "update",
                &Fields {
                    title: Some("New title".into()),
                    ..Default::default()
                },
                Utc::now(),
            )?;
            t.edit("complete", &Fields::default(), Utc::now())
        })?;
        let mut altered = p.clone();
        altered.fields.title = Some("New title".into());
        assert!(accept(Some("coding"), &[altered]).is_err());
        let mut wrong_session = p.clone();
        wrong_session.session = Uuid::new_v4();
        assert!(accept(Some("coding"), &[wrong_session]).is_err());
        assert_eq!(accept(Some("another-alias"), one)?, receipts);
        let store = Store::read()?;
        assert_eq!(store.tracks.len(), 1);
        assert_eq!(store.tracks[0].title, "New title");
        assert_eq!(store.tracks[0].status, Status::Completed);
        assert_eq!(
            store.tracks[0].origin.as_ref().unwrap().host.as_deref(),
            Some("coding")
        );
        Ok(())
    }

    #[test]
    fn oversized_inputs_and_unconfirmed_receipts_do_not_create_state() {
        let _dir = Isolated::new();
        let mut p = draft();
        assert!(accept(None, &vec![p.clone(); BATCH + 1]).is_err());
        assert!(acknowledge(&[p.receipt()]).is_err());
        p.fields.instructions = Some("x".repeat(MAX_BYTES as usize));
        assert!(enqueue(&p).is_err());
        assert!(accept(None, &[p]).is_err());
        assert!(!storage::data_dir().join("track-handoffs.json").exists());
        assert!(!storage::data_dir().join("tracks.json").exists());
    }

    #[test]
    fn only_global_trusted_hosts_can_be_polled_or_relayed() -> Result<()> {
        let cfg: Config = toml::from_str(
            "[board]\nremote-enabled=true\nssh-hosts=['coding','bianca2@bianca-work']\n[agent]\nhost='owner'\ncollect-from=['coding','bianca2@bianca-work']",
        )?;
        let merged = crate::config::merge_config_override(
            &cfg,
            "[board]\nssh-hosts=['other']\n[agent]\ncollect-from=['other']",
        )
        .unwrap();
        assert_eq!(
            merged.agent.as_ref().unwrap().collect_from,
            vec!["coding", "bianca2@bianca-work"]
        );
        assert!(enabled(&merged, "coding"));
        assert!(enabled(&merged, "bianca2@bianca-work"));
        assert!(!enabled(&merged, "other"));
        let session = Uuid::new_v4();
        assert!(
            dispatch(
                &Command::Relay {
                    session,
                    source: Some("other".into())
                },
                &merged
            )
            .is_err()
        );
        assert!(
            dispatch(
                &Command::Receive {
                    session,
                    source: None
                },
                &merged
            )
            .is_err()
        );
        Ok(())
    }
}
