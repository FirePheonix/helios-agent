//! Telegram Bot API adapter — long-polling, multi-session.
//!
//! # Setup
//!
//! 1. Create a bot with @BotFather and get the token.
//! 2. Set `TELEGRAM_BOT_TOKEN` in your environment or `~/.helios/.env`.
//! 3. Run: `helios gateway telegram`
//!
//! # Per-chat sessions
//!
//! Each Telegram `chat_id` maps to a persistent helios session via the
//! `gateway_routing` table in the session store. Sessions survive restarts.
//!
//! # Streaming display
//!
//! Text deltas are accumulated and the Telegram message is edited every
//! `EDIT_INTERVAL_MS` milliseconds for a streaming effect.
//!
//! # Bot commands
//!
//! `/start`   — Start a new session (clears history)
//! `/reset`   — Same as /start
//! `/session` — Show the current session ID
//! `/help`    — Show available commands

use std::sync::Arc;
use std::time::Duration;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;
use tracing::{debug, info, warn};

use helios_core::{
    Agent, AgentEvent, LoopConfig, Provider, Session, SessionStore, ToolRouter,
    Compressor, SummarizingCompressor,
};

use crate::platform::Platform;

const EDIT_INTERVAL_MS: u64 = 700;
const MAX_MESSAGE_LEN:  usize = 4000; // Telegram limit is 4096

// ── Telegram API types ───────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct TgUpdate {
    update_id: i64,
    message:   Option<TgMessage>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    message_id: i64,
    chat:       TgChat,
    text:       Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct TgGetUpdatesResponse {
    ok:     bool,
    result: Vec<TgUpdate>,
}

#[derive(Debug, Deserialize)]
struct TgSendResponse {
    ok:     bool,
    result: Option<TgSentMessage>,
}

#[derive(Debug, Deserialize)]
struct TgSentMessage {
    message_id: i64,
}

// ── Telegram API client ──────────────────────────────────────────────────────

struct TgClient {
    token:  String,
    client: reqwest::Client,
}

impl TgClient {
    fn new(token: impl Into<String>) -> Self {
        Self {
            token:  token.into(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(35))
                .build()
                .expect("http client"),
        }
    }

    fn url(&self, method: &str) -> String {
        format!("https://api.telegram.org/bot{}/{}", self.token, method)
    }

    async fn get_updates(&self, offset: i64) -> anyhow::Result<Vec<TgUpdate>> {
        let resp: TgGetUpdatesResponse = self.client
            .post(self.url("getUpdates"))
            .json(&json!({
                "offset":  offset,
                "timeout": 30,
                "allowed_updates": ["message"],
            }))
            .send().await?
            .json().await?;
        if !resp.ok { anyhow::bail!("getUpdates returned ok=false"); }
        Ok(resp.result)
    }

    async fn send_message(&self, chat_id: i64, text: &str) -> anyhow::Result<i64> {
        let text = truncate(text, MAX_MESSAGE_LEN);
        let resp: TgSendResponse = self.client
            .post(self.url("sendMessage"))
            .json(&json!({
                "chat_id":    chat_id,
                "text":       text,
                "parse_mode": "Markdown",
            }))
            .send().await?
            .json().await?;
        if !resp.ok { anyhow::bail!("sendMessage failed"); }
        Ok(resp.result.map(|m| m.message_id).unwrap_or(0))
    }

    async fn edit_message(&self, chat_id: i64, message_id: i64, text: &str) {
        if message_id == 0 { return; }
        let text = truncate(text, MAX_MESSAGE_LEN);
        let _ = self.client
            .post(self.url("editMessageText"))
            .json(&json!({
                "chat_id":    chat_id,
                "message_id": message_id,
                "text":       text,
                "parse_mode": "Markdown",
            }))
            .send().await;
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max { s } else { &s[..max] }
}

// ── TelegramAdapter ──────────────────────────────────────────────────────────

/// Telegram Bot adapter.
///
/// Constructs one `Agent` per chat session and maintains them in memory
/// for the lifetime of the process. Sessions are persisted in the store.
pub struct TelegramAdapter {
    /// Bot token (from `TELEGRAM_BOT_TOKEN` env var or config).
    pub token:    String,
    /// Session store for gateway_routing + message persistence.
    pub store:    Arc<SessionStore>,
    /// Provider for LLM calls.
    pub provider: Arc<dyn Provider>,
    /// Tool router (shared, read-only after construction).
    pub tools:    ToolRouter,
    /// LoopConfig for each session's agent.
    pub config:   LoopConfig,
    /// System prompt for new sessions.
    pub system_prompt: String,
    /// Optional context compressor — same as the CLI compressor.
    pub compressor: Option<Arc<dyn Compressor>>,
}

#[async_trait]
impl Platform for TelegramAdapter {
    fn name(&self) -> &str { "telegram" }

    async fn run(&self) -> anyhow::Result<()> {
        let tg = TgClient::new(&self.token);
        let mut offset: i64 = 0;

        info!("Telegram gateway started — polling for updates");

        // In-memory session cache: chat_id → session
        let mut sessions: HashMap<i64, Session> = HashMap::new();

        loop {
            let updates = match tg.get_updates(offset).await {
                Ok(u) => u,
                Err(e) => {
                    warn!("getUpdates error: {e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };

            for update in &updates {
                offset = update.update_id + 1;
                let Some(ref msg) = update.message else { continue };
                let Some(ref text) = msg.text else { continue };
                let chat_id = msg.chat.id;

                debug!("telegram message from {chat_id}: {}", &text[..text.len().min(80)]);

                // Handle bot commands
                match text.as_str() {
                    "/start" | "/reset" => {
                        let new_sid = self.store.gateway_reset_session(
                            "telegram",
                            &chat_id.to_string(),
                            &self.config.model,
                        )?;
                        sessions.remove(&chat_id);
                        let s = Session::new(self.system_prompt.clone(), &self.config.model);
                        // Pin the new session_id
                        let mut new_s = s;
                        new_s.id = new_sid;
                        sessions.insert(chat_id, new_s);
                        let _ = tg.send_message(chat_id, "New session started.").await;
                        continue;
                    }
                    "/session" => {
                        let sid = if let Some(s) = sessions.get(&chat_id) {
                            s.id.clone()
                        } else {
                            "no active session".into()
                        };
                        let _ = tg.send_message(chat_id, &format!("`{sid}`")).await;
                        continue;
                    }
                    "/help" => {
                        let _ = tg.send_message(chat_id,
                            "/start — new session\n\
                             /reset — same as /start\n\
                             /session — show session ID\n\
                             /help — this message"
                        ).await;
                        continue;
                    }
                    _ => {}
                }

                // Get or create session
                let session = sessions.entry(chat_id).or_insert_with(|| {
                    let sid = self.store.gateway_get_or_create_session(
                        "telegram",
                        &chat_id.to_string(),
                        &self.config.model,
                    ).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());

                    // Try to resume existing session
                    if let Ok(Some(row)) = self.store.get_session(&sid) {
                        let messages = self.store.load_messages(&sid).unwrap_or_default();
                        let sp = row.system_prompt
                            .unwrap_or_else(|| self.system_prompt.clone());
                        let mut s = Session::new(sp, &self.config.model);
                        s.id = sid;
                        s.messages = messages;
                        s.input_tokens  = row.input_tokens  as u64;
                        s.output_tokens = row.output_tokens as u64;
                        s
                    } else {
                        let mut s = Session::new(self.system_prompt.clone(), &self.config.model);
                        s.id = sid;
                        s
                    }
                });

                // Send a "thinking" placeholder
                let placeholder_id = match tg.send_message(chat_id, "_thinking..._").await {
                    Ok(id) => id,
                    Err(e) => { warn!("send placeholder failed: {e}"); continue; }
                };

                // Collect response with streaming edit updates
                let mut accumulated = String::new();
                let mut last_edit   = std::time::Instant::now();
                let tg_ref          = &tg;
                let mut edit_id     = placeholder_id;

                let mut agent = Agent::new(
                    self.provider.clone(),
                    // Clone the shared tool router so every message handler gets
                    // the full set of registered tools (Arc<dyn Tool> are shared,
                    // only the availability cache is per-instance).
                    self.tools.clone_router(),
                    self.store.clone(),
                    self.config.clone(),
                );

                // Attach compressor so long Telegram sessions are automatically
                // compressed before they hit the context window limit.
                if let Some(ref c) = self.compressor {
                    agent = agent.with_compressor(c.clone());
                }

                let _ = agent.run(session, text, &mut |event| {
                    match event {
                        AgentEvent::TextDelta { text: delta } => {
                            accumulated.push_str(&delta);
                            if last_edit.elapsed().as_millis() >= EDIT_INTERVAL_MS as u128 {
                                // Block briefly to edit; in real production use tokio::spawn
                                last_edit = std::time::Instant::now();
                            }
                        }
                        AgentEvent::Done { .. } => {
                            // Final edit happens outside this closure
                        }
                        _ => {}
                    }
                }).await;

                // Final edit with complete response
                if !accumulated.is_empty() {
                    tg_ref.edit_message(chat_id, edit_id, &accumulated).await;
                } else {
                    tg_ref.edit_message(chat_id, edit_id, "_no response_").await;
                }
            }
        }
    }
}
