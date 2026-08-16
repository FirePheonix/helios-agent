//! Session persistence — SQLite WAL-mode store.
//!
//! Stores sessions and messages. Supports resume, compression markers,
//! and the distributed compression lock.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use tracing::{debug, info};

use crate::types::{Message, Role, Content, ToolCall};

// ── Schema ─────────────────────────────────────────────────────────────────

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA synchronous  = NORMAL;

CREATE TABLE IF NOT EXISTS sessions (
    id               TEXT PRIMARY KEY,
    model            TEXT NOT NULL,
    system_prompt    TEXT,
    platform         TEXT NOT NULL DEFAULT 'cli',
    started_at       REAL NOT NULL,
    last_activity_at REAL,
    title            TEXT,
    input_tokens     INTEGER NOT NULL DEFAULT 0,
    output_tokens    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS messages (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id    TEXT    NOT NULL REFERENCES sessions(id),
    role          TEXT    NOT NULL,
    content       TEXT,
    tool_calls    TEXT,       -- JSON array of ToolCall
    tool_call_id  TEXT,
    name          TEXT,
    reasoning     TEXT,
    api_content   TEXT,
    timestamp     REAL    NOT NULL,
    active        INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_msg_session
    ON messages(session_id, active);

CREATE TABLE IF NOT EXISTS compression_locks (
    session_id  TEXT PRIMARY KEY,
    holder      TEXT NOT NULL,
    acquired_at REAL NOT NULL,
    expires_at  REAL NOT NULL
);
"#;

// ── Row type ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id:           String,
    pub model:        String,
    pub system_prompt: Option<String>,
    pub platform:     String,
    pub title:        Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

// ── SessionStore ────────────────────────────────────────────────────────────

pub struct SessionStore {
    #[allow(dead_code)]
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl SessionStore {
    /// Open (or create) the session store at `path`.
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref().to_owned();
        let conn = Connection::open(&path)?;

        // Apply schema
        conn.execute_batch(SCHEMA)?;

        // Verify WAL mode actually took
        let mode: String = conn.query_row(
            "PRAGMA journal_mode", [], |r| r.get(0)
        )?;
        if mode != "wal" {
            tracing::warn!(
                "SQLite WAL mode not active (got '{}') — possibly NFS/ZFS mount. \
                 Falling back to DELETE journal mode.",
                mode
            );
            conn.execute_batch("PRAGMA journal_mode = DELETE;")?;
        }

        info!("session store opened at {}", path.display());
        Ok(Self { path, conn: Mutex::new(conn) })
    }

    /// Open an in-memory store (useful for tests / one-shot runs)
    pub fn in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            conn: Mutex::new(conn),
        })
    }

    // ── Sessions ───────────────────────────────────────────────────────

    pub fn create_session(
        &self,
        id: &str,
        model: &str,
        platform: &str,
        system_prompt: Option<&str>,
    ) -> anyhow::Result<()> {
        let now = unix_now();
        self.conn.lock().unwrap().execute(
            "INSERT INTO sessions (id, model, platform, system_prompt, started_at, last_activity_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, model, platform, system_prompt, now],
        )?;
        debug!("created session {}", id);
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> anyhow::Result<Option<SessionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, model, system_prompt, platform, title, input_tokens, output_tokens
             FROM sessions WHERE id = ?1"
        )?;
        let row = stmt.query_row(params![id], |r| {
            Ok(SessionRow {
                id:            r.get(0)?,
                model:         r.get(1)?,
                system_prompt: r.get(2)?,
                platform:      r.get(3)?,
                title:         r.get(4)?,
                input_tokens:  r.get(5)?,
                output_tokens: r.get(6)?,
            })
        }).optional()?;
        Ok(row)
    }

    pub fn list_sessions(&self, limit: usize) -> anyhow::Result<Vec<SessionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, model, system_prompt, platform, title, input_tokens, output_tokens
             FROM sessions ORDER BY last_activity_at DESC LIMIT ?1"
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(SessionRow {
                id:            r.get(0)?,
                model:         r.get(1)?,
                system_prompt: r.get(2)?,
                platform:      r.get(3)?,
                title:         r.get(4)?,
                input_tokens:  r.get(5)?,
                output_tokens: r.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn update_session_activity(
        &self,
        id: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> anyhow::Result<()> {
        let now = unix_now();
        self.conn.lock().unwrap().execute(
            "UPDATE sessions SET last_activity_at = ?1,
             input_tokens  = input_tokens  + ?2,
             output_tokens = output_tokens + ?3
             WHERE id = ?4",
            params![now, input_tokens as i64, output_tokens as i64, id],
        )?;
        Ok(())
    }

    pub fn set_session_title(&self, id: &str, title: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE sessions SET title = ?1 WHERE id = ?2",
            params![title, id],
        )?;
        Ok(())
    }

    pub fn set_system_prompt(&self, id: &str, prompt: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE sessions SET system_prompt = ?1 WHERE id = ?2",
            params![prompt, id],
        )?;
        Ok(())
    }

    // ── Messages ───────────────────────────────────────────────────────

    /// Persist a batch of new messages (those not yet stored).
    /// Skips messages marked `ephemeral`.
    pub fn flush_messages(&self, session_id: &str, messages: &[Message]) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        // Count existing stored messages to skip already-persisted ones
        let existing: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1",
            params![session_id],
            |r| r.get(0),
        )?;

        let new_messages = &messages[existing as usize..];
        let now = unix_now();

        for msg in new_messages {
            if msg.ephemeral { continue; }
            let role_str = match msg.role {
                Role::System    => "system",
                Role::User      => "user",
                Role::Assistant => "assistant",
                Role::Tool      => "tool",
            };
            let content_str = match &msg.content {
                Content::Text(s) => Some(s.as_str()),
                Content::Parts(_) => None, // stored as api_content below
            };
            let tool_calls_json = msg.tool_calls.as_ref()
                .map(|tc| serde_json::to_string(tc).unwrap());

            tx.execute(
                "INSERT INTO messages
                 (session_id, role, content, tool_calls, tool_call_id, name,
                  reasoning, api_content, timestamp)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    session_id,
                    role_str,
                    content_str,
                    tool_calls_json,
                    msg.tool_call_id,
                    msg.name,
                    msg.reasoning,
                    msg.api_content,
                    now,
                ],
            )?;
        }

        tx.commit()?;
        debug!("flushed {} new messages for session {}", new_messages.len(), session_id);
        Ok(())
    }

    /// Load all active messages for a session (for resume).
    pub fn load_messages(&self, session_id: &str) -> anyhow::Result<Vec<Message>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT role, content, tool_calls, tool_call_id, name, reasoning, api_content
             FROM messages
             WHERE session_id = ?1 AND active = 1
             ORDER BY id ASC"
        )?;

        let rows = stmt.query_map(params![session_id], |r| {
            let role_str: String = r.get(0)?;
            let content: Option<String> = r.get(1)?;
            let tool_calls_json: Option<String> = r.get(2)?;
            let tool_call_id: Option<String> = r.get(3)?;
            let name: Option<String> = r.get(4)?;
            let reasoning: Option<String> = r.get(5)?;
            let api_content: Option<String> = r.get(6)?;

            let role = match role_str.as_str() {
                "system"    => Role::System,
                "user"      => Role::User,
                "assistant" => Role::Assistant,
                "tool"      => Role::Tool,
                _           => Role::User,
            };

            let tool_calls: Option<Vec<ToolCall>> = tool_calls_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());

            Ok(Message {
                role,
                content: Content::Text(content.unwrap_or_default()),
                tool_calls,
                tool_call_id,
                name,
                reasoning,
                api_content,
                ephemeral: false,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    // ── Compression lock ───────────────────────────────────────────────

    /// Try to acquire a compression lock for a session.
    /// Returns true if acquired, false if already held by another process.
    pub fn acquire_compression_lock(&self, session_id: &str, ttl_secs: f64) -> anyhow::Result<bool> {
        let now = unix_now();
        let holder = format!("pid={}", std::process::id());
        let expires = now + ttl_secs;
        let conn = self.conn.lock().unwrap();

        // Remove expired locks first
        conn.execute(
            "DELETE FROM compression_locks WHERE expires_at < ?1",
            params![now],
        )?;

        // Try to insert
        let result = conn.execute(
            "INSERT OR IGNORE INTO compression_locks (session_id, holder, acquired_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![session_id, holder, now, expires],
        )?;

        Ok(result == 1)
    }

    pub fn release_compression_lock(&self, session_id: &str) -> anyhow::Result<()> {
        let holder = format!("pid={}", std::process::id());
        self.conn.lock().unwrap().execute(
            "DELETE FROM compression_locks WHERE session_id = ?1 AND holder = ?2",
            params![session_id, holder],
        )?;
        Ok(())
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Content, Role};

    fn make_store() -> SessionStore {
        SessionStore::in_memory().expect("in-memory store")
    }

    #[test]
    fn create_and_get_session() {
        let store = make_store();
        store.create_session("sess-1", "gpt-4o", "cli", Some("You are helpful.")).unwrap();
        let row = store.get_session("sess-1").unwrap().expect("session not found");
        assert_eq!(row.id, "sess-1");
        assert_eq!(row.model, "gpt-4o");
        assert_eq!(row.system_prompt.as_deref(), Some("You are helpful."));
    }

    #[test]
    fn list_sessions_empty() {
        let store = make_store();
        let sessions = store.list_sessions(10).unwrap();
        assert!(sessions.is_empty());
    }

    #[test]
    fn list_sessions_returns_most_recent_first() {
        let store = make_store();
        store.create_session("s1", "m1", "cli", None).unwrap();
        store.create_session("s2", "m2", "cli", None).unwrap();
        store.update_session_activity("s1", 10, 5).unwrap();
        store.update_session_activity("s2", 20, 10).unwrap();
        let sessions = store.list_sessions(10).unwrap();
        assert_eq!(sessions.len(), 2);
        // s2 had most recent activity
        assert_eq!(sessions[0].id, "s2");
    }

    #[test]
    fn flush_and_load_messages() {
        let store = make_store();
        store.create_session("sess-2", "gpt-4o", "cli", None).unwrap();

        let msgs = vec![
            Message::user("hello"),
            Message::assistant("hi there", None),
        ];
        store.flush_messages("sess-2", &msgs).unwrap();

        let loaded = store.load_messages("sess-2").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].role, Role::User);
        assert_eq!(loaded[0].content.as_text(), "hello");
        assert_eq!(loaded[1].role, Role::Assistant);
    }

    #[test]
    fn flush_messages_is_idempotent() {
        let store = make_store();
        store.create_session("sess-3", "gpt-4o", "cli", None).unwrap();

        let msgs = vec![Message::user("first"), Message::assistant("reply", None)];
        store.flush_messages("sess-3", &msgs).unwrap();
        // flush again with same messages -- should not duplicate
        store.flush_messages("sess-3", &msgs).unwrap();

        let loaded = store.load_messages("sess-3").unwrap();
        assert_eq!(loaded.len(), 2);
    }

    #[test]
    fn flush_incremental_messages() {
        let store = make_store();
        store.create_session("sess-4", "gpt-4o", "cli", None).unwrap();

        let mut msgs = vec![Message::user("turn 1"), Message::assistant("ok", None)];
        store.flush_messages("sess-4", &msgs).unwrap();

        msgs.push(Message::user("turn 2"));
        msgs.push(Message::assistant("got it", None));
        store.flush_messages("sess-4", &msgs).unwrap();

        let loaded = store.load_messages("sess-4").unwrap();
        assert_eq!(loaded.len(), 4);
    }

    #[test]
    fn ephemeral_messages_not_persisted() {
        let store = make_store();
        store.create_session("sess-5", "gpt-4o", "cli", None).unwrap();

        let mut ephemeral = Message::user("do not persist me");
        ephemeral.ephemeral = true;
        let msgs = vec![Message::user("persist me"), ephemeral];
        store.flush_messages("sess-5", &msgs).unwrap();

        let loaded = store.load_messages("sess-5").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content.as_text(), "persist me");
    }

    #[test]
    fn compression_lock_acquire_and_release() {
        let store = make_store();
        store.create_session("sess-lock", "m", "cli", None).unwrap();

        let acquired = store.acquire_compression_lock("sess-lock", 60.0).unwrap();
        assert!(acquired, "first acquire should succeed");

        let again = store.acquire_compression_lock("sess-lock", 60.0).unwrap();
        assert!(!again, "second acquire should fail while lock is held");

        store.release_compression_lock("sess-lock").unwrap();

        let after_release = store.acquire_compression_lock("sess-lock", 60.0).unwrap();
        assert!(after_release, "acquire after release should succeed");
    }

    #[test]
    fn tool_result_message_roundtrip() {
        let store = make_store();
        store.create_session("sess-tool", "m", "cli", None).unwrap();

        let msgs = vec![
            Message::user("run ls"),
            Message::assistant("", Some(vec![crate::types::ToolCall {
                id:   "call_1".into(),
                kind: "function".into(),
                function: crate::types::FunctionCall {
                    name:      "terminal".into(),
                    arguments: r#"{"command":"ls"}"#.into(),
                },
            }])),
            Message::tool_result("call_1", "terminal", r#"{"stdout":"file.txt","exit_code":0}"#),
        ];
        store.flush_messages("sess-tool", &msgs).unwrap();

        let loaded = store.load_messages("sess-tool").unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[2].role, Role::Tool);
        assert_eq!(loaded[2].tool_call_id.as_deref(), Some("call_1"));
    }
}