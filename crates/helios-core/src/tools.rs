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
    /// Optional per-tool output byte limits (tool_name → max bytes).
    /// Applied after dispatch — results exceeding limit are truncated.
    output_limits: HashMap<String, usize>,
}

impl ToolRouter {
    pub fn new() -> Self {
        Self {
            tools:         Vec::new(),
            avail_cache:   RwLock::new(HashMap::new()),
            avail_ttl:     Duration::from_secs(30),
            avail_grace:   Duration::from_secs(60),
            output_limits: HashMap::new(),
        }
    }

    /// Set a per-tool maximum output size in bytes.
    /// Results exceeding this are truncated before being returned to the agent.
    pub fn set_output_limit(&mut self, tool_name: &str, max_bytes: usize) {
        self.output_limits.insert(tool_name.to_owned(), max_bytes);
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

        // Apply per-tool output limit if configured
        let result = if let Some(&max) = self.output_limits.get(name) {
            if result.len() > max {
                warn!("tool {}: result truncated {} → {} bytes", name, result.len(), max);
                serde_json::json!({
                    "truncated": true,
                    "original_bytes": result.len(),
                    "max_bytes": max,
                    "result": &result[..max],
                }).to_string()
            } else {
                result
            }
        } else {
            // Global fallback cap — 40 KB to keep context window manageable
            const MAX_RESULT_CHARS: usize = 40_000;
            if result.len() > MAX_RESULT_CHARS {
                let truncated = &result[..MAX_RESULT_CHARS];
                format!(
                    r#"{{"truncated":true,"chars_total":{},"result":{}}}"#,
                    result.len(),
                    serde_json::to_string(truncated).unwrap()
                )
            } else {
                result
            }
        };

        Ok(result)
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

    /// Create a new `ToolRouter` that shares the same `Arc<dyn Tool>` instances.
    ///
    /// Used by the Telegram gateway and cron scheduler so they can dispatch the
    /// same tools as the main REPL without requiring `ToolRouter: Clone`.
    pub fn clone_router(&self) -> Self {
        Self {
            tools:         self.tools.clone(),
            avail_cache:   RwLock::new(HashMap::new()),
            avail_ttl:     self.avail_ttl,
            avail_grace:   self.avail_grace,
            output_limits: self.output_limits.clone(),
        }
    }

    /// Create a new router containing only tools whose names satisfy the predicate.
    /// Used by `DelegateTaskTool` to give child agents a restricted toolset.
    pub fn clone_with_filter<F>(&self, mut keep: F) -> Self
    where
        F: FnMut(&str) -> bool,
    {
        let filtered_tools: Vec<Arc<dyn Tool>> = self.tools.iter()
            .filter(|t| keep(t.name()))
            .cloned()
            .collect();
        let filtered_limits: HashMap<String, usize> = self.output_limits.iter()
            .filter(|(k, _)| keep(k))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        Self {
            tools:         filtered_tools,
            avail_cache:   RwLock::new(HashMap::new()),
            avail_ttl:     self.avail_ttl,
            avail_grace:   self.avail_grace,
            output_limits: filtered_limits,
        }
    }
}

impl Default for ToolRouter {
    fn default() -> Self { Self::new() }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolSchema;

    // ── Helpers ─────────────────────────────────────────────────────────────

    fn schema(name: &str) -> ToolSchema {
        ToolSchema {
            name:        name.into(),
            description: format!("{name} tool"),
            parameters:  serde_json::json!({"type":"object","properties":{}}),
        }
    }

    struct EchoTool { name: String }
    #[async_trait::async_trait]
    impl Tool for EchoTool {
        fn name(&self)     -> &str    { &self.name }
        fn schema(&self)   -> ToolSchema { schema(&self.name) }
        async fn run(&self, args: Value) -> anyhow::Result<String> {
            Ok(args.to_string())
        }
    }

    struct AlwaysErrorTool;
    #[async_trait::async_trait]
    impl Tool for AlwaysErrorTool {
        fn name(&self)   -> &str { "error_tool" }
        fn schema(&self) -> ToolSchema { schema("error_tool") }
        async fn run(&self, _args: Value) -> anyhow::Result<String> {
            anyhow::bail!("intentional error")
        }
    }

    struct UnavailableTool;
    #[async_trait::async_trait]
    impl Tool for UnavailableTool {
        fn name(&self)      -> &str { "unavailable" }
        fn schema(&self)    -> ToolSchema { schema("unavailable") }
        fn available(&self) -> bool { false }
        async fn run(&self, _a: Value) -> anyhow::Result<String> { Ok("{}".into()) }
    }

    struct BigOutputTool { size: usize }
    #[async_trait::async_trait]
    impl Tool for BigOutputTool {
        fn name(&self)   -> &str { "big" }
        fn schema(&self) -> ToolSchema { schema("big") }
        async fn run(&self, _a: Value) -> anyhow::Result<String> {
            Ok("x".repeat(self.size))
        }
    }

    struct CustomToolsetTool;
    #[async_trait::async_trait]
    impl Tool for CustomToolsetTool {
        fn name(&self)    -> &str { "custom" }
        fn schema(&self)  -> ToolSchema { schema("custom") }
        fn toolset(&self) -> &str { "custom_set" }
        async fn run(&self, _a: Value) -> anyhow::Result<String> { Ok("{}".into()) }
    }

    // ── Registration ────────────────────────────────────────────────────────

    #[test]
    fn register_increases_tool_count() {
        let mut r = ToolRouter::new();
        assert_eq!(r.tool_count(), 0);
        r.register(EchoTool { name: "a".into() });
        assert_eq!(r.tool_count(), 1);
        r.register(EchoTool { name: "b".into() });
        assert_eq!(r.tool_count(), 2);
    }

    #[test]
    fn register_boxed_increases_tool_count() {
        let mut r = ToolRouter::new();
        r.register_boxed(Box::new(EchoTool { name: "boxed".into() }));
        assert_eq!(r.tool_count(), 1);
    }

    #[test]
    fn default_router_is_empty() {
        let r = ToolRouter::default();
        assert_eq!(r.tool_count(), 0);
    }

    // ── api_schemas ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn api_schemas_returns_available_tools() {
        let mut r = ToolRouter::new();
        r.register(EchoTool { name: "echo".into() });
        r.register(EchoTool { name: "echo2".into() });
        let schemas = r.api_schemas().await;
        assert_eq!(schemas.len(), 2);
    }

    #[tokio::test]
    async fn api_schemas_excludes_unavailable_tools() {
        let mut r = ToolRouter::new();
        r.register(EchoTool { name: "visible".into() });
        r.register(UnavailableTool);
        let schemas = r.api_schemas().await;
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0]["function"]["name"], "visible");
    }

    #[tokio::test]
    async fn api_schemas_empty_router_returns_empty() {
        let r = ToolRouter::new();
        assert!(r.api_schemas().await.is_empty());
    }

    #[tokio::test]
    async fn api_schemas_shape_is_openai_function_format() {
        let mut r = ToolRouter::new();
        r.register(EchoTool { name: "my_tool".into() });
        let schemas = r.api_schemas().await;
        let s = &schemas[0];
        assert_eq!(s["type"], "function");
        assert_eq!(s["function"]["name"], "my_tool");
        assert!(!s["function"]["description"].as_str().unwrap_or("").is_empty());
    }

    // ── dispatch ────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn dispatch_calls_correct_tool() {
        let mut r = ToolRouter::new();
        r.register(EchoTool { name: "echo".into() });
        let result = r.dispatch("echo", serde_json::json!({"key":"val"})).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["key"], "val");
    }

    #[tokio::test]
    async fn dispatch_unknown_tool_returns_error() {
        let r = ToolRouter::new();
        let err = r.dispatch("nonexistent", serde_json::json!({})).await;
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("nonexistent"));
    }

    #[tokio::test]
    async fn dispatch_tool_error_returns_error_json() {
        // ToolRouter::dispatch catches tool errors and returns a JSON error string, not Err
        let mut r = ToolRouter::new();
        r.register(AlwaysErrorTool);
        let result = r.dispatch("error_tool", serde_json::json!({})).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(v.get("error").is_some(), "expected {{\"error\": ...}} in result, got: {result}");
    }

    #[tokio::test]
    async fn dispatch_result_truncated_at_40k() {
        let mut r = ToolRouter::new();
        r.register(BigOutputTool { size: 50_000 });
        let result = r.dispatch("big", serde_json::json!({})).await.unwrap();
        // Result should be a truncation wrapper JSON, not the raw 50k string
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["chars_total"], 50_000);
    }

    #[tokio::test]
    async fn dispatch_result_not_truncated_at_40k_boundary() {
        let mut r = ToolRouter::new();
        r.register(BigOutputTool { size: 40_000 });
        let result = r.dispatch("big", serde_json::json!({})).await.unwrap();
        // Exactly 40_000 chars: not truncated, raw string returned
        assert_eq!(result.len(), 40_000);
        assert!(!result.contains("truncated"));
    }

    #[tokio::test]
    async fn dispatch_result_under_40k_not_truncated() {
        let mut r = ToolRouter::new();
        r.register(BigOutputTool { size: 100 });
        let result = r.dispatch("big", serde_json::json!({})).await.unwrap();
        assert_eq!(result.len(), 100);
    }

    #[tokio::test]
    async fn dispatch_with_null_args() {
        let mut r = ToolRouter::new();
        r.register(EchoTool { name: "echo".into() });
        // null is valid JSON
        let result = r.dispatch("echo", serde_json::Value::Null).await.unwrap();
        assert_eq!(result, "null");
    }

    // ── toolset ─────────────────────────────────────────────────────────────

    #[test]
    fn toolset_default_is_default() {
        let t = EchoTool { name: "t".into() };
        assert_eq!(t.toolset(), "default");
    }

    #[test]
    fn toolset_custom_overrides() {
        let t = CustomToolsetTool;
        assert_eq!(t.toolset(), "custom_set");
    }

    // ── available default ───────────────────────────────────────────────────

    #[test]
    fn available_defaults_to_true() {
        let t = EchoTool { name: "t".into() };
        assert!(t.available());
    }

    #[test]
    fn unavailable_tool_is_false() {
        let t = UnavailableTool;
        assert!(!t.available());
    }
}