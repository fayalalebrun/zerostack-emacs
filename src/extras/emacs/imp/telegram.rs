//! Optional owner-only text frontend. No Telegram I/O on the turn or scheduler path.
use super::*;
use crate::extras::tracks::store::Store;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) struct Channel(mpsc::Sender<(String, Option<u64>)>);
impl Channel {
    pub(super) fn post(&self, text: String, question: Option<u64>) {
        if !text.trim().is_empty() && self.0.try_send((text, question)).is_err() {
            tracing::warn!("Telegram queue unavailable; dropped message");
        }
    }
}

// Follow committed observations, not unread flags (Emacs can clear those),
// including reminders written by another process or the handoff collector.
pub(super) struct Cursor {
    started: DateTime<Utc>,
    seen: HashMap<String, DateTime<Utc>>,
}
impl Cursor {
    pub(super) fn new() -> Self {
        Self {
            started: Utc::now(),
            seen: HashMap::new(),
        }
    }
    pub(super) fn forward(&mut self, store: &Store, channel: &Channel) {
        for track in &store.tracks {
            let last = self.seen.entry(track.id.clone()).or_insert(self.started);
            for item in &track.history {
                if item.at > *last {
                    channel.post(format!("{}\n{}", track.title, item.text), None);
                    *last = item.at;
                }
            }
        }
    }
}

struct Bot {
    http: reqwest::Client,
    token: String,
    owner: u64,
    questions: Mutex<HashMap<u64, u64>>,
}

pub(super) fn start(server: &Arc<Server>) {
    let Some(cfg) = server.cfg.agent.as_ref().and_then(|a| a.telegram.as_ref()) else {
        return;
    };
    let Ok(token) = std::env::var(&cfg.token_env) else {
        tracing::warn!("Telegram token environment variable unavailable");
        return;
    };
    if !token.split_once(':').is_some_and(|(id, key)| {
        id.parse::<u64>().is_ok()
            && !key.is_empty()
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    }) {
        tracing::warn!("Invalid Telegram bot token");
        return;
    }
    let Ok(http) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()
    else {
        tracing::warn!("Cannot initialize Telegram HTTP client");
        return;
    };
    let bot = Arc::new(Bot {
        http,
        token,
        owner: cfg.user_id.get(),
        questions: Mutex::default(),
    });
    let (tx, rx) = mpsc::channel(64);
    if server.telegram.set(Channel(tx)).is_ok() {
        tokio::spawn(bot.clone().send(rx));
        tokio::spawn(bot.poll(server.clone()));
    }
}

fn incoming(update: &Value, owner: u64) -> Option<(&str, Option<u64>)> {
    let m = &update["message"];
    if m["chat"]["type"] != "private"
        || m["chat"]["id"].as_u64() != Some(owner)
        || m["from"]["id"].as_u64() != Some(owner)
    {
        return None;
    }
    let text = m["text"].as_str()?.trim();
    if text.is_empty() || text == "/start" {
        return None;
    }
    Some((text, m["reply_to_message"]["message_id"].as_u64()))
}

impl Bot {
    // Never log reqwest errors: they include the token-bearing URL.
    async fn call(&self, method: &str, body: Value) -> Option<Value> {
        let response = self
            .http
            .post(format!(
                "https://api.telegram.org/bot{}/{method}",
                self.token
            ))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut data: Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
        (data["ok"] == true).then(|| data["result"].take())
    }
    async fn send(self: Arc<Self>, mut rx: mpsc::Receiver<(String, Option<u64>)>) {
        while let Some((text, question)) = rx.recv().await {
            let mut chars = text.chars().peekable();
            while chars.peek().is_some() {
                let part: String = chars.by_ref().take(4096).collect();
                let body = json!({"chat_id": self.owner, "text": part, "link_preview_options": {"is_disabled": true}});
                let Some(mid) = self
                    .call("sendMessage", body)
                    .await
                    .and_then(|v| v["message_id"].as_u64())
                else {
                    tracing::warn!("Telegram message delivery failed");
                    break;
                };
                if let Some(id) = question {
                    let mut map = self.questions.lock().await;
                    if map.len() >= 256
                        && let Some(old) = map.keys().min().copied()
                    {
                        map.remove(&old);
                    }
                    map.insert(mid, id);
                }
            }
        }
    }
    async fn poll(self: Arc<Self>, server: Arc<Server>) {
        let mut offset = 0u64;
        loop {
            let Some(Value::Array(updates)) = self
                .call(
                    "getUpdates",
                    json!({"offset":offset,"timeout":30,"allowed_updates":["message"]}),
                )
                .await
            else {
                tracing::warn!("Telegram polling failed; retrying");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            };
            for update in updates {
                let Some(id) = update["update_id"].as_u64() else {
                    continue;
                };
                offset = id + 1;
                let Some((text, reply)) = incoming(&update, self.owner) else {
                    continue;
                };
                let question = if let Some(mid) = reply {
                    let Some(id) = self.questions.lock().await.get(&mid).copied() else {
                        server
                            .telegram
                            .get()
                            .unwrap()
                            .post("Unknown question. Send a new message instead.".into(), None);
                        continue;
                    };
                    Some(id)
                } else {
                    None
                };
                if submit(&server, text, question).await.is_err() {
                    server.telegram.get().unwrap().post(
                        "Question expired or prompt unavailable. Check personal chat.".into(),
                        None,
                    );
                }
            }
        }
    }
}

// Use exactly the same queue and question-only decision checks as Emacs.
async fn submit(server: &Arc<Server>, text: &str, question: Option<u64>) -> anyhow::Result<()> {
    let (out, _rx) = mpsc::channel(1);
    let quoted = sexp_quote(text);
    if let Some(id) = question {
        let cmd = parse_command(&format!(
            "(question-answer :request {id} :decision answer :text {quoted})"
        ))?;
        handle_question_answer(server, &cmd, &out).await
    } else {
        let cmd = parse_command(&format!("(prompt :queue t :text {quoted})"))?;
        handle_prompt(server.clone(), &cmd, &out).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_owner_text_only() {
        let mut update = json!({"message":{"from":{"id":42},"chat":{"type":"private","id":42},"text":" yes ","reply_to_message":{"message_id":9}}});
        assert_eq!(incoming(&update, 42), Some(("yes", Some(9))));
        assert_eq!(incoming(&update, 43), None);
        update["message"]["chat"]["type"] = json!("group");
        assert_eq!(incoming(&update, 42), None);
        update["message"]["chat"]["type"] = json!("private");
        update["message"]["from"]["id"] = json!(43);
        assert_eq!(incoming(&update, 42), None);
    }
    #[tokio::test]
    async fn replies_cannot_authorize_tools() {
        let (server, registration, _listener) = super::super::tests::test_server(Arc::default());
        let (reply, received) = tokio::sync::oneshot::channel();
        server.mutable.lock().await.pending_permissions.insert(
            7,
            AskRequest {
                options: None,
                tool: "bash".into(),
                input: "test".into(),
                reply,
            },
        );
        assert!(submit(&server, "allow-once", Some(7)).await.is_err());
        server
            .mutable
            .lock()
            .await
            .pending_permissions
            .get_mut(&7)
            .unwrap()
            .options = Some(vec![]);
        let text = "yes\"\n :decision allow-always";
        submit(&server, text, Some(7)).await.unwrap();
        assert!(matches!(received.await.unwrap(), UserDecision::Answer(value) if value==text));
        assert!(submit(&server, text, Some(7)).await.is_err());
        let _ = std::fs::remove_dir_all(&registration.dir);
    }

    #[test]
    fn only_new_observations_are_sent_once() {
        use crate::extras::tracks::store::Fields;
        let mut cursor = Cursor::new();
        let mut store: Store = serde_json::from_value(json!({"version":2,"tracks":[]})).unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let channel = Channel(tx);
        let now = cursor.started + chrono::TimeDelta::seconds(1);
        store
            .create(
                &Fields {
                    title: Some("Call".into()),
                    at: Some("now".into()),
                    instructions: Some("Call Alice".into()),
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        store.remind(now, None).unwrap();
        cursor.forward(&store, &channel);
        cursor.forward(&store, &channel);
        assert_eq!(rx.try_recv().unwrap(), ("Call\nCall Alice".into(), None));
        assert!(rx.try_recv().is_err());
    }
}
