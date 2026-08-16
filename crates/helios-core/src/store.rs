//! Session persistence — SQLite WAL-mode store.
//!
//! Schema v2 additions (P2a — system prompt SHA-256 dedup):
//!   - `system_prompts` table: content-addressed by SHA-256 hash
//!   - `sessions.system_prompt_hash` column: references system_prompts
//!
//! Schema v3 additions (P2c — FTS5 session search):
//!   - `messages_fts` virtual table with insert/update/delete triggers
//!
//! Schema v4 additions (P3a — per-model cost tracking):
//!   - `session_model_usage` table
//!
//! Schema v5 additions (P4a — gateway routing):
//!   - `gateway_routing` table
//!
//! Schema v6 additions (P4c — cron jobs):
//!   - `cron_jobs` table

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
    id                   TEXT PRIMARY KEY,
    model                TEXT NOT NULL,
    system_prompt        TEXT,
    system_prompt_hash   TEXT,
    platform             TEXT NOT NULL DEFAULT 'cli',
    started_at           REAL NOT NULL,
    last_activity_at     REAL,
    title                TEXT,
    input_tokens         INTEGER NOT NULL DEFAULT 0,
    output_tokens        INTEGER NOT NULL DEFAULT 0
);

-- P2a: Content-addressed system prompts (SHA-256 dedup).
-- Multiple sessions with identical prompts share one row.
CREATE TABLE IF NOT EXISTS system_prompts (
    hash       TEXT PRIMARY KEY,
    content    TEXT NOT NULL,
    created_at REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id    TEXT    NOT NULL REFERENCES sessions(id),
    role          TEXT    NOT NULL,
    content       TEXT,
    tool_calls    TEXT,
    tool_call_id  TEXT,
    name          TEXT,
    reasoning     TEXT,
    api_content   TEXT,
    timestamp     REAL    NOT NULL,
    active        INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_msg_session
    ON messages(session_id, active);

-- P2c: FTS5 full-text search on message content.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    content,
    role UNINDEXED,
    session_id UNINDEXED,
    content='messages',
    content_rowid='id',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS messages_fts_ai
AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, content, role, session_id)
    VALUES (new.id, new.content, new.role, new.session_id);
END;

CREATE TRIGGER IF NOT EXISTS messages_fts_ad
AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content, role, session_id)
    VALUES ('delete', old.id, old.content, old.role, old.session_id);
END;

CREATE TRIGGER IF NOT EXISTS messages_fts_au
AFTER UPDATE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content, role, session_id)
    VALUES ('delete', old.id, old.content, old.role, old.session_id);
    INSERT INTO messages_fts(rowid, content, role, session_id)
    VALUES (new.id, new.content, new.role, new.session_id);
END;

-- P3a: Per-model cost tracking within a session.
CREATE TABLE IF NOT EXISTS session_model_usage (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id          TEXT    NOT NULL REFERENCES sessions(id),
    model               TEXT    NOT NULL,
    provider            TEXT    NOT NULL DEFAULT '',
    prompt_tokens       INTEGER NOT NULL DEFAULT 0,
    completion_tokens   INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens   INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens  INTEGER NOT NULL DEFAULT 0,
    api_calls           INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd  REAL    NOT NULL DEFAULT 0.0,
    recorded_at         REAL    NOT NULL,
    UNIQUE(session_id, model)
);

-- P4a: Platform gateway session routing.
CREATE TABLE IF NOT EXISTS gateway_routing (
    platform    TEXT NOT NULL,
    chat_key    TEXT NOT NULL,
    session_id  TEXT NOT NULL,
    model       TEXT NOT NULL DEFAULT '',
    created_at  REAL NOT NULL,
    PRIMARY KEY (platform, chat_key)
);

-- P4c: Cron job definitions.
CREATE TABLE IF NOT EXISTS cron_jobs (
    id          TEXT PRIMARY KEY,
    schedule    TEXT NOT NULL,
    prompt      TEXT NOT NULL,
    model       TEXT NOT NULL DEFAULT '',
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  REAL NOT NULL,
    last_run    REAL,
    next_run    REAL
);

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
    pub id:                  String,
    pub model:               String,
    pub system_prompt:       Option<String>,
    pub system_prompt_hash:  Option<String>,
    pub platform:            String,
    pub title:               Option<String>,
    pub input_tokens:        i64,
    pub output_tokens:       i64,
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

        // Apply schema (CREATE TABLE IF NOT EXISTS — safe to run every open)
        conn.execute_batch(SCHEMA)?;

        // Additive migrations for existing databases (ADD COLUMN is idempotent via
        // ALTER TABLE ... ADD COLUMN which errors if column already exists, so we
        // suppress that specific error).
        run_migrations(&conn);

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
        run_migrations(&conn);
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
            "SELECT id, model, system_prompt, system_prompt_hash, platform, title, input_tokens, output_tokens
             FROM sessions WHERE id = ?1"
        )?;
        let row = stmt.query_row(params![id], |r| {
            Ok(SessionRow {
                id:                 r.get(0)?,
                model:              r.get(1)?,
                system_prompt:      r.get(2)?,
                system_prompt_hash: r.get(3)?,
                platform:           r.get(4)?,
                title:              r.get(5)?,
                input_tokens:       r.get(6)?,
                output_tokens:      r.get(7)?,
            })
        }).optional()?;
        Ok(row)
    }

    pub fn list_sessions(&self, limit: usize) -> anyhow::Result<Vec<SessionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, model, system_prompt, system_prompt_hash, platform, title, input_tokens, output_tokens
             FROM sessions ORDER BY last_activity_at DESC LIMIT ?1"
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(SessionRow {
                id:                 r.get(0)?,
                model:              r.get(1)?,
                system_prompt:      r.get(2)?,
                system_prompt_hash: r.get(3)?,
                platform:           r.get(4)?,
                title:              r.get(5)?,
                input_tokens:       r.get(6)?,
                output_tokens:      r.get(7)?,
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

    /// Set the title only if the session doesn't already have one.
    /// Used by the async title generator to avoid overwriting user-set titles.
    pub fn set_session_title_if_empty(&self, id: &str, title: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE sessions SET title = ?1 WHERE id = ?2 AND (title IS NULL OR title = '')",
            params![title, id],
        )?;
        Ok(())
    }

    /// Branch a session: create a new session containing messages up to
    /// (and including) `branch_after_message_index` from the source session.
    ///
    /// The branch gets a new UUID, the same model and system prompt, and copies
    /// the first N messages verbatim. Use this to fork a conversation mid-way.
    ///
    /// Returns the new session ID.
    pub fn branch_session(
        &self,
        source_id:   &str,
        branch_after: usize, // number of messages to copy (0 = empty branch)
        new_title:    Option<&str>,
    ) -> anyhow::Result<String> {
        let conn = self.conn.lock().unwrap();

        // Load the source session
        let row = conn.query_row(
            "SELECT model, system_prompt, system_prompt_hash, platform FROM sessions WHERE id = ?1",
            params![source_id],
            |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            )),
        ).map_err(|e| anyhow::anyhow!("source session not found: {e}"))?;

        let (model, system_prompt, system_prompt_hash, platform) = row;

        // Generate new session ID
        let new_id = uuid::Uuid::new_v4().to_string();
        let now    = unix_now();
        let title  = new_title.unwrap_or("(branch)");

        // Create the new session record
        conn.execute(
            "INSERT INTO sessions (id, model, platform, system_prompt, system_prompt_hash,
                                   started_at, last_activity_at, title)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
            params![new_id, model, platform, system_prompt, system_prompt_hash, now, title],
        )?;

        // Copy messages using INSERT INTO ... SELECT (single statement, no borrow conflict)
        let msg_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1 AND id IN (
                SELECT id FROM messages WHERE session_id = ?1 AND active = 1
                ORDER BY id ASC LIMIT ?2
             )",
            params![source_id, branch_after as i64],
            |r| r.get(0),
        ).unwrap_or(0);

        conn.execute(
            "INSERT INTO messages (session_id, role, content, tool_calls, tool_call_id,
                                   name, reasoning, api_content, timestamp, active)
             SELECT ?1, role, content, tool_calls, tool_call_id,
                    name, reasoning, api_content, ?2, active
             FROM (SELECT * FROM messages WHERE session_id = ?3 AND active = 1
                   ORDER BY id ASC LIMIT ?4)",
            params![new_id, now, source_id, branch_after as i64],
        )?;

        info!(
            "branched session {} → {} ({} messages copied)",
            source_id, new_id, msg_count
        );
        Ok(new_id)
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

    // ── System prompt dedup (P2a) ──────────────────────────────────────────

    /// Store a system prompt by its SHA-256 hash (content-addressed).
    /// Returns the hex hash string. Idempotent — safe to call every session.
    pub fn upsert_system_prompt(&self, content: &str) -> anyhow::Result<String> {
        use sha2::{Sha256, Digest};
        let hash = hex::encode(Sha256::digest(content.as_bytes()));
        let now  = unix_now();
        self.conn.lock().unwrap().execute(
            "INSERT OR IGNORE INTO system_prompts (hash, content, created_at)
             VALUES (?1, ?2, ?3)",
            params![hash, content, now],
        )?;
        debug!("upserted system_prompt hash={}", &hash[..16]);
        Ok(hash)
    }

    /// Load a system prompt by its SHA-256 hash.
    /// Returns `None` if the hash is not found (old session before dedup was added).
    pub fn load_system_prompt(&self, hash: &str) -> anyhow::Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let result = conn.query_row(
            "SELECT content FROM system_prompts WHERE hash = ?1",
            params![hash],
            |r| r.get(0),
        ).optional()?;
        Ok(result)
    }

    /// Attach a system prompt hash to a session row.
    pub fn set_session_prompt_hash(&self, session_id: &str, hash: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE sessions SET system_prompt_hash = ?1 WHERE id = ?2",
            params![hash, session_id],
        )?;
        Ok(())
    }

    // ── FTS5 session search (P2c) ──────────────────────────────────────────

    /// Full-text search across all sessions' messages.
    ///
    /// Returns `(session_id, role, content_snippet, bm25_rank)` tuples
    /// ordered by relevance (best match first).
    pub fn search_messages(
        &self,
        query: &str,
        limit: usize,
        session_id_filter: Option<&str>,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let conn = self.conn.lock().unwrap();
        let limit = limit as i64;

        let rows: Vec<SearchResult> = if let Some(sid) = session_id_filter {
            let mut stmt = conn.prepare(
                "SELECT m.session_id, m.role, snippet(messages_fts, 0, '[', ']', '...', 16),
                        bm25(messages_fts)
                 FROM messages m
                 JOIN messages_fts ON messages_fts.rowid = m.id
                 WHERE messages_fts MATCH ?1 AND m.session_id = ?2 AND m.active = 1
                 ORDER BY bm25(messages_fts) LIMIT ?3"
            )?;
            let r = stmt.query_map(params![query, sid, limit], row_to_search)?
                .collect::<Result<Vec<_>, _>>()?;
            r
        } else {
            let mut stmt = conn.prepare(
                "SELECT m.session_id, m.role, snippet(messages_fts, 0, '[', ']', '...', 16),
                        bm25(messages_fts)
                 FROM messages m
                 JOIN messages_fts ON messages_fts.rowid = m.id
                 WHERE messages_fts MATCH ?1 AND m.active = 1
                 ORDER BY bm25(messages_fts) LIMIT ?2"
            )?;
            let r = stmt.query_map(params![query, limit], row_to_search)?
                .collect::<Result<Vec<_>, _>>()?;
            r
        };

        Ok(rows)
    }

    // ── Per-model usage tracking (P3a) ─────────────────────────────────────

    /// Record token usage for a model within a session.
    /// Uses UPSERT — adds to existing row for this (session_id, model) pair.
    pub fn record_model_usage(
        &self,
        session_id:        &str,
        model:             &str,
        provider:          &str,
        prompt_tokens:     u64,
        completion_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens:u64,
        estimated_cost:    f64,
    ) -> anyhow::Result<()> {
        let now = unix_now();
        self.conn.lock().unwrap().execute(
            "INSERT INTO session_model_usage
                (session_id, model, provider,
                 prompt_tokens, completion_tokens,
                 cache_read_tokens, cache_write_tokens,
                 api_calls, estimated_cost_usd, recorded_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9)
             ON CONFLICT(session_id, model) DO UPDATE SET
                prompt_tokens      = prompt_tokens      + excluded.prompt_tokens,
                completion_tokens  = completion_tokens  + excluded.completion_tokens,
                cache_read_tokens  = cache_read_tokens  + excluded.cache_read_tokens,
                cache_write_tokens = cache_write_tokens + excluded.cache_write_tokens,
                api_calls          = api_calls          + 1,
                estimated_cost_usd = estimated_cost_usd + excluded.estimated_cost_usd,
                recorded_at        = excluded.recorded_at",
            params![
                session_id, model, provider,
                prompt_tokens as i64, completion_tokens as i64,
                cache_read_tokens as i64, cache_write_tokens as i64,
                estimated_cost, now,
            ],
        )?;
        Ok(())
    }

    /// Get total usage breakdown for a session.
    pub fn get_session_usage(&self, session_id: &str) -> anyhow::Result<Vec<ModelUsageRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT model, provider, prompt_tokens, completion_tokens,
                    cache_read_tokens, cache_write_tokens, api_calls, estimated_cost_usd
             FROM session_model_usage WHERE session_id = ?1
             ORDER BY estimated_cost_usd DESC"
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(ModelUsageRow {
                model:              r.get(0)?,
                provider:           r.get(1)?,
                prompt_tokens:      r.get::<_, i64>(2)? as u64,
                completion_tokens:  r.get::<_, i64>(3)? as u64,
                cache_read_tokens:  r.get::<_, i64>(4)? as u64,
                cache_write_tokens: r.get::<_, i64>(5)? as u64,
                api_calls:          r.get::<_, i64>(6)? as u64,
                estimated_cost_usd: r.get(7)?,
            })
        })?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ── Gateway routing (P4a) ──────────────────────────────────────────────

    /// Resolve or create the session_id for a given (platform, chat_key) pair.
    pub fn gateway_get_or_create_session(
        &self,
        platform:  &str,
        chat_key:  &str,
        model:     &str,
    ) -> anyhow::Result<String> {
        let conn = self.conn.lock().unwrap();
        // Try existing
        if let Some(sid) = conn.query_row(
            "SELECT session_id FROM gateway_routing WHERE platform=?1 AND chat_key=?2",
            params![platform, chat_key],
            |r| r.get::<_, String>(0),
        ).optional()? {
            return Ok(sid);
        }
        // Create new
        let sid = uuid::Uuid::new_v4().to_string();
        let now = unix_now();
        conn.execute(
            "INSERT INTO gateway_routing (platform, chat_key, session_id, model, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![platform, chat_key, sid, model, now],
        )?;
        Ok(sid)
    }

    pub fn gateway_reset_session(
        &self,
        platform: &str,
        chat_key: &str,
        model:    &str,
    ) -> anyhow::Result<String> {
        let sid = uuid::Uuid::new_v4().to_string();
        let now = unix_now();
        self.conn.lock().unwrap().execute(
            "INSERT OR REPLACE INTO gateway_routing (platform, chat_key, session_id, model, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![platform, chat_key, sid, model, now],
        )?;
        Ok(sid)
    }

    // ── Cron jobs (P4c) ───────────────────────────────────────────────────

    pub fn cron_add(
        &self,
        id:       &str,
        schedule: &str,
        prompt:   &str,
        model:    &str,
        next_run: f64,
    ) -> anyhow::Result<()> {
        let now = unix_now();
        self.conn.lock().unwrap().execute(
            "INSERT INTO cron_jobs (id, schedule, prompt, model, enabled, created_at, next_run)
             VALUES (?1,?2,?3,?4,1,?5,?6)",
            params![id, schedule, prompt, model, now, next_run],
        )?;
        Ok(())
    }

    pub fn cron_list(&self) -> anyhow::Result<Vec<CronJobRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, schedule, prompt, model, enabled, last_run, next_run
             FROM cron_jobs ORDER BY next_run ASC"
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CronJobRow {
                id:       r.get(0)?,
                schedule: r.get(1)?,
                prompt:   r.get(2)?,
                model:    r.get(3)?,
                enabled:  r.get::<_,i64>(4)? != 0,
                last_run: r.get(5)?,
                next_run: r.get(6)?,
            })
        })?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn cron_update_run(&self, id: &str, last_run: f64, next_run: f64) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE cron_jobs SET last_run=?1, next_run=?2 WHERE id=?3",
            params![last_run, next_run, id],
        )?;
        Ok(())
    }

    pub fn cron_remove(&self, id: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "DELETE FROM cron_jobs WHERE id=?1", params![id]
        )?;
        Ok(())
    }
}

// ── Schema migrations ────────────────────────────────────────────────────────

/// Run additive migrations for databases created before the current schema.
/// Each ALTER TABLE is wrapped in a try/ignore because SQLite errors if the
/// column already exists — and we want this to be idempotent.
fn run_migrations(conn: &Connection) {
    // v2: system_prompt_hash column on sessions
    let _ = conn.execute_batch(
        "ALTER TABLE sessions ADD COLUMN system_prompt_hash TEXT;"
    );
    // v3: FTS5 virtual table + triggers (already in SCHEMA via CREATE ... IF NOT EXISTS)

    // v4: session_model_usage (already in SCHEMA via CREATE ... IF NOT EXISTS)

    // v4: gateway_routing (already in SCHEMA)

    // v6: cron_jobs (already in SCHEMA)

    debug!("schema migrations applied");
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

// ── New row types ────────────────────────────────────────────────────────────

/// A full-text search result.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub session_id: String,
    pub role:       String,
    pub snippet:    String,
    pub rank:       f64,
}

fn row_to_search(r: &rusqlite::Row<'_>) -> rusqlite::Result<SearchResult> {
    Ok(SearchResult {
        session_id: r.get(0)?,
        role:       r.get(1)?,
        snippet:    r.get(2)?,
        rank:       r.get(3)?,
    })
}

/// Per-model usage for a session.
#[derive(Debug, Clone)]
pub struct ModelUsageRow {
    pub model:              String,
    pub provider:           String,
    pub prompt_tokens:      u64,
    pub completion_tokens:  u64,
    pub cache_read_tokens:  u64,
    pub cache_write_tokens: u64,
    pub api_calls:          u64,
    pub estimated_cost_usd: f64,
}

/// A scheduled cron job.
#[derive(Debug, Clone)]
pub struct CronJobRow {
    pub id:       String,
    pub schedule: String,
    pub prompt:   String,
    pub model:    String,
    pub enabled:  bool,
    pub last_run: Option<f64>,
    pub next_run: Option<f64>,
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FunctionCall, Role, ToolCall};

    fn store() -> SessionStore {
        SessionStore::in_memory().expect("in-memory store")
    }

    // ── Session CRUD ────────────────────────────────────────────────────────

    #[test]
    fn create_and_get_session() {
        let s = store();
        s.create_session("s1", "gpt-4o", "cli", Some("system prompt")).unwrap();
        let row = s.get_session("s1").unwrap().expect("should exist");
        assert_eq!(row.id, "s1");
        assert_eq!(row.model, "gpt-4o");
        assert_eq!(row.platform, "cli");
        assert_eq!(row.system_prompt.as_deref(), Some("system prompt"));
        assert_eq!(row.input_tokens, 0);
        assert_eq!(row.output_tokens, 0);
    }

    #[test]
    fn get_session_returns_none_for_unknown_id() {
        let s = store();
        assert!(s.get_session("does-not-exist").unwrap().is_none());
    }

    #[test]
    fn create_session_without_system_prompt() {
        let s = store();
        s.create_session("s2", "m", "cli", None).unwrap();
        let row = s.get_session("s2").unwrap().unwrap();
        assert!(row.system_prompt.is_none());
    }

    #[test]
    fn list_sessions_empty() {
        assert!(store().list_sessions(10).unwrap().is_empty());
    }

    #[test]
    fn list_sessions_respects_limit() {
        let s = store();
        for i in 0..5 {
            s.create_session(&format!("s{i}"), "m", "cli", None).unwrap();
            s.update_session_activity(&format!("s{i}"), i as u64, 0).unwrap();
        }
        let rows = s.list_sessions(3).unwrap();
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn list_sessions_ordered_by_most_recent_activity() {
        let s = store();
        s.create_session("a", "m", "cli", None).unwrap();
        s.create_session("b", "m", "cli", None).unwrap();
        s.update_session_activity("a", 5, 5).unwrap();
        // b updated after a
        s.update_session_activity("b", 5, 5).unwrap();
        let rows = s.list_sessions(10).unwrap();
        assert_eq!(rows[0].id, "b");
    }

    #[test]
    fn update_session_activity_accumulates_tokens() {
        let s = store();
        s.create_session("t", "m", "cli", None).unwrap();
        s.update_session_activity("t", 100, 50).unwrap();
        s.update_session_activity("t", 200, 75).unwrap();
        let row = s.get_session("t").unwrap().unwrap();
        assert_eq!(row.input_tokens, 300);
        assert_eq!(row.output_tokens, 125);
    }

    #[test]
    fn set_session_title() {
        let s = store();
        s.create_session("titled", "m", "cli", None).unwrap();
        s.set_session_title("titled", "My Session").unwrap();
        let row = s.get_session("titled").unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("My Session"));
    }

    #[test]
    fn set_system_prompt_updates_value() {
        let s = store();
        s.create_session("sp", "m", "cli", Some("old prompt")).unwrap();
        s.set_system_prompt("sp", "new prompt").unwrap();
        let row = s.get_session("sp").unwrap().unwrap();
        assert_eq!(row.system_prompt.as_deref(), Some("new prompt"));
    }

    // ── Message persistence ─────────────────────────────────────────────────

    #[test]
    fn flush_and_load_basic_messages() {
        let s = store();
        s.create_session("m1", "m", "cli", None).unwrap();
        let msgs = vec![
            Message::user("hello"),
            Message::assistant("hi", None),
        ];
        s.flush_messages("m1", &msgs).unwrap();
        let loaded = s.load_messages("m1").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].role, Role::User);
        assert_eq!(loaded[0].content.as_text(), "hello");
        assert_eq!(loaded[1].role, Role::Assistant);
        assert_eq!(loaded[1].content.as_text(), "hi");
    }

    #[test]
    fn flush_empty_messages_is_noop() {
        let s = store();
        s.create_session("empty", "m", "cli", None).unwrap();
        s.flush_messages("empty", &[]).unwrap();
        assert!(s.load_messages("empty").unwrap().is_empty());
    }

    #[test]
    fn flush_is_idempotent_no_duplicates() {
        let s = store();
        s.create_session("idem", "m", "cli", None).unwrap();
        let msgs = vec![Message::user("a"), Message::assistant("b", None)];
        s.flush_messages("idem", &msgs).unwrap();
        s.flush_messages("idem", &msgs).unwrap(); // flush same slice again
        s.flush_messages("idem", &msgs).unwrap(); // and again
        assert_eq!(s.load_messages("idem").unwrap().len(), 2);
    }

    #[test]
    fn flush_incremental_only_appends_new_messages() {
        let s = store();
        s.create_session("inc", "m", "cli", None).unwrap();
        let mut msgs = vec![Message::user("t1"), Message::assistant("r1", None)];
        s.flush_messages("inc", &msgs).unwrap();
        msgs.push(Message::user("t2"));
        msgs.push(Message::assistant("r2", None));
        s.flush_messages("inc", &msgs).unwrap();
        let loaded = s.load_messages("inc").unwrap();
        assert_eq!(loaded.len(), 4);
        assert_eq!(loaded[2].content.as_text(), "t2");
        assert_eq!(loaded[3].content.as_text(), "r2");
    }

    #[test]
    fn ephemeral_messages_are_not_persisted() {
        let s = store();
        s.create_session("eph", "m", "cli", None).unwrap();
        let mut eph = Message::user("skip me");
        eph.ephemeral = true;
        let msgs = vec![Message::user("keep me"), eph, Message::assistant("also keep", None)];
        s.flush_messages("eph", &msgs).unwrap();
        let loaded = s.load_messages("eph").unwrap();
        // only non-ephemeral messages stored
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].content.as_text(), "keep me");
        assert_eq!(loaded[1].content.as_text(), "also keep");
    }

    #[test]
    fn all_messages_ephemeral_stores_nothing() {
        let s = store();
        s.create_session("alleph", "m", "cli", None).unwrap();
        let mut m1 = Message::user("x");
        let mut m2 = Message::user("y");
        m1.ephemeral = true;
        m2.ephemeral = true;
        s.flush_messages("alleph", &[m1, m2]).unwrap();
        assert!(s.load_messages("alleph").unwrap().is_empty());
    }

    #[test]
    fn tool_result_message_round_trips() {
        let s = store();
        s.create_session("tc", "m", "cli", None).unwrap();
        let tc = ToolCall {
            id:   "call_99".into(),
            kind: "function".into(),
            function: FunctionCall { name: "terminal".into(), arguments: r#"{"command":"ls"}"#.into() },
        };
        let msgs = vec![
            Message::user("run ls"),
            Message::assistant("", Some(vec![tc])),
            Message::tool_result("call_99", "terminal", r#"{"stdout":"a.txt","exit_code":0}"#),
        ];
        s.flush_messages("tc", &msgs).unwrap();
        let loaded = s.load_messages("tc").unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[2].role, Role::Tool);
        assert_eq!(loaded[2].tool_call_id.as_deref(), Some("call_99"));
        assert_eq!(loaded[2].name.as_deref(), Some("terminal"));
        let result_text = loaded[2].content.as_text();
        assert!(result_text.contains("a.txt"));
    }

    #[test]
    fn assistant_message_with_tool_calls_round_trips() {
        let s = store();
        s.create_session("atc", "m", "cli", None).unwrap();
        let tc = ToolCall {
            id:   "c1".into(),
            kind: "function".into(),
            function: FunctionCall { name: "read_file".into(), arguments: r#"{"path":"/tmp/x"}"#.into() },
        };
        let msgs = vec![Message::assistant("reading…", Some(vec![tc]))];
        s.flush_messages("atc", &msgs).unwrap();
        let loaded = s.load_messages("atc").unwrap();
        assert_eq!(loaded.len(), 1);
        let tcs = loaded[0].tool_calls.as_ref().expect("tool_calls should be present");
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].id, "c1");
        assert_eq!(tcs[0].function.name, "read_file");
    }

    #[test]
    fn large_message_content_round_trips() {
        let s = store();
        s.create_session("big", "m", "cli", None).unwrap();
        let big = "x".repeat(100_000);
        let msgs = vec![Message::user(big.clone())];
        s.flush_messages("big", &msgs).unwrap();
        let loaded = s.load_messages("big").unwrap();
        assert_eq!(loaded[0].content.as_text().len(), 100_000);
    }

    #[test]
    fn unicode_content_round_trips() {
        let s = store();
        s.create_session("uni", "m", "cli", None).unwrap();
        let text = "こんにちは 🌟 привет";
        let msgs = vec![Message::user(text)];
        s.flush_messages("uni", &msgs).unwrap();
        let loaded = s.load_messages("uni").unwrap();
        assert_eq!(loaded[0].content.as_text(), text);
    }

    #[test]
    fn system_message_is_persisted() {
        let s = store();
        s.create_session("sys", "m", "cli", None).unwrap();
        let msgs = vec![Message::system("be a pirate")];
        s.flush_messages("sys", &msgs).unwrap();
        let loaded = s.load_messages("sys").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].role, Role::System);
    }

    #[test]
    fn load_messages_returns_in_insertion_order() {
        let s = store();
        s.create_session("ord", "m", "cli", None).unwrap();
        let msgs: Vec<Message> = (0..10)
            .map(|i| Message::user(format!("msg {i}")))
            .collect();
        s.flush_messages("ord", &msgs).unwrap();
        let loaded = s.load_messages("ord").unwrap();
        for i in 0..10 {
            assert_eq!(loaded[i].content.as_text(), format!("msg {i}"));
        }
    }

    // ── Compression lock ────────────────────────────────────────────────────

    #[test]
    fn compression_lock_acquire_and_release() {
        let s = store();
        s.create_session("lk", "m", "cli", None).unwrap();
        assert!(s.acquire_compression_lock("lk", 60.0).unwrap(), "first acquire");
        assert!(!s.acquire_compression_lock("lk", 60.0).unwrap(), "second acquire blocked");
        s.release_compression_lock("lk").unwrap();
        assert!(s.acquire_compression_lock("lk", 60.0).unwrap(), "acquire after release");
    }

    #[test]
    fn compression_lock_different_sessions_independent() {
        let s = store();
        s.create_session("lk1", "m", "cli", None).unwrap();
        s.create_session("lk2", "m", "cli", None).unwrap();
        assert!(s.acquire_compression_lock("lk1", 60.0).unwrap());
        // lk2 should still be acquirable
        assert!(s.acquire_compression_lock("lk2", 60.0).unwrap());
    }

    #[test]
    fn compression_lock_expired_allows_reacquire() {
        let s = store();
        s.create_session("exp", "m", "cli", None).unwrap();
        // Acquire with a TTL that expires in the past (negative = already expired)
        // Acquire with TTL of 0 -- the lock expires immediately
        assert!(s.acquire_compression_lock("exp", 0.0).unwrap());
        // Second acquire should succeed because TTL=0 means it already expired
        // (the DELETE of expired locks happens at next acquire)
        assert!(s.acquire_compression_lock("exp", 60.0).unwrap());
    }

    // ── Multiple sessions isolation ─────────────────────────────────────────

    #[test]
    fn messages_isolated_between_sessions() {
        let s = store();
        s.create_session("sess_a", "m", "cli", None).unwrap();
        s.create_session("sess_b", "m", "cli", None).unwrap();
        s.flush_messages("sess_a", &[Message::user("for a")]).unwrap();
        s.flush_messages("sess_b", &[Message::user("for b"), Message::user("also b")]).unwrap();
        let a = s.load_messages("sess_a").unwrap();
        let b = s.load_messages("sess_b").unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 2);
        assert_eq!(a[0].content.as_text(), "for a");
        assert_eq!(b[1].content.as_text(), "also b");
    }
}