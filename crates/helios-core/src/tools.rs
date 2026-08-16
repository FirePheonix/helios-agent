//! Tool registry and dispatch.
//!
//! Tools are registered at startup (or discovered at runtime via plugin-host).
//! The router holds `Box<dyn Tool>` so any implementation works — native Rust,
//! subprocess sidecar, or dynamically-loaded library.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::RwLock;
use tracing::{debug, warn};

use crate::types::ToolSchema;

// ── The Tool trait ─────────────────────────────────────────────────────────

/// Anything that can be called as a tool.
///
/// Implement this trait for:
/// - Native Rust tools (in helios-tools crate)
/// - MCP/subprocess wrappers (in helios-mcp crate)
/// - Any external process that speaks the Helios tool protocol
#[async_trait]
pub trait Tool: Send + Sync {
    /// Unique tool name — must match what the model uses in tool_calls
    fn name(&self) -> &str;

    /// Human-readable description + JSON Schema for parameters
    fn schema(&self) -> ToolSchema;

    /// Toolset group name — used for enabling/disabling sets of tools
    fn toolset(&self) -> &str { "default" }

    /// Return false to hide this tool from the model schema entirely.
    /// Called before every schema build — keep it fast.
    /// Default: always available.
    fn available(&self) -> bool { true }

    /// Execute the tool. Args is the parsed JSON object from the model.
    /// MUST return a JSON string — either a result object or an error object.
    async fn run(&self, args: Value) -> anyhow::Result<String>;
}

// ── Availability cache entry ───────────────────────────────────────────────

struct AvailabilityEntry {
    value:      bool,
    checked_at: Instant,
    /// Grace period: serve last-good `true` this long after a probe turns false.
    /// Prevents mid-session tool disappearance from transient failures.
    grace_until: Option<Instant>,
}

impl AvailabilityEntry {
    fn is_fresh(&self, ttl: Duration) -> bool {
        self.checked_at.elapsed() < ttl
    }
    fn grace_active(&self) -> bool {
        self.grace_until.map_or(false, |g| Instant::now() < g)
    }
}

// ── Tool Router ────────────────────────────────────────────────────────────

/// Holds all registered tools and dispatches calls by name.
pub struct ToolRouter {
    tools:      Vec<Arc<dyn Tool>>,
    /// TTL-cached availability results (30s TTL, 60s grace)
    avail_cache: RwLock<HashMap<String, AvailabilityEntry>>,
    avail_ttl:   Duration,
    avail_grace: Duration,
}

impl ToolRouter {
    pub fn new() -> Self {
        Self {
            tools:       Vec::new(),
            avail_cache: RwLock::new(HashMap::new()),
            avail_ttl:   Duration::from_secs(30),
            avail_grace: Duration::from_secs(60),
        }
    }

    /// Register a tool. Call this at startup for built-in tools, or at any
    /// time for dynamically discovered plugin tools.
    pub fn register(&mut self, tool: impl Tool + 'static) {
        debug!("registered tool: {}", tool.name());
        self.tools.push(Arc::new(tool));
    }

    /// Register a boxed tool (for plugin-host use).
    pub fn register_boxed(&mut self, tool: Box<dyn Tool>) {
        debug!("registered tool (boxed): {}", tool.name());
        self.tools.push(Arc::from(tool));
    }

    /// Build the tools array for the API request.
    /// Skips tools where `available()` returns false (TTL-cached).
    pub async fn api_schemas(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        for tool in &self.tools {
            if self.cached_available(tool.as_ref()).await {
                out.push(tool.schema().to_api_value());
            }
        }
        out
    }

    /// Dispatch a tool call by name. Returns a JSON string result.
    pub async fn dispatch(&self, name: &str, args: Value) -> anyhow::Result<String> {
        let tool = self.tools.iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| anyhow::anyhow!("unknown tool: {name}"))?;

        let result = tool.run(args).await
            .unwrap_or_else(|e| {
                warn!("tool {} error: {}", name, e);
                serde_json::json!({"error": e.to_string()}).to_string()
            });

        // Bound result size — prevent blowing the context window
        const MAX_RESULT_CHARS: usize = 40_000;
        if result.len() > MAX_RESULT_CHARS {
            let truncated = &result[..MAX_RESULT_CHARS];
            Ok(format!(
                r#"{{"truncated":true,"chars_total":{},"result":{}}}"#,
                result.len(),
                serde_json::to_string(truncated).unwrap()
            ))
        } else {
            Ok(result)
        }
    }

    /// Check tool availability with TTL caching and grace-period flap protection.
    async fn cached_available(&self, tool: &dyn Tool) -> bool {
        let name = tool.name().to_owned();

        // Fast path: read lock
        {
            let cache = self.avail_cache.read().await;
            if let Some(entry) = cache.get(&name) {
                if entry.is_fresh(self.avail_ttl) {
                    return entry.value;
                }
                // Stale but grace window active — keep last-good true
                if !entry.value && entry.grace_active() {
                    return true;
                }
            }
        }

        // Slow path: re-probe and update cache
        let fresh_value = tool.available();
        let mut cache = self.avail_cache.write().await;
        let grace_until = cache.get(&name).and_then(|e| {
            // If previously true and now false, start grace window
            if e.value && !fresh_value {
                Some(Instant::now() + self.avail_grace)
            } else {
                None
            }
        });
        cache.insert(name, AvailabilityEntry {
            value: fresh_value,
            checked_at: Instant::now(),
            grace_until,
        });
        fresh_value
    }

    pub fn tool_count(&self) -> usize { self.tools.len() }
}

impl Default for ToolRouter {
    fn default() -> Self { Self::new() }
}