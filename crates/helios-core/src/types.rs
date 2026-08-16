//! Core types — the wire shapes for the OpenAI chat completions API.
//! These are shared across every crate in the workspace.

use serde::{Deserialize, Serialize};

// ── Roles ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

// ── Message content ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl Content {
    pub fn as_text(&self) -> &str {
        match self {
            Content::Text(s) => s,
            Content::Parts(parts) => parts.first()
                .and_then(|p| p.text.as_deref())
                .unwrap_or(""),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentPart {
    #[serde(rename = "type")]
    pub kind: String, // "text" | "image_url"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Anthropic prompt-cache marker — wire-only, never persisted
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<serde_json::Value>,
}

// ── Tool call ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String, // always "function"
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// Raw JSON string — e.g. `{"command":"ls","workdir":"/tmp"}`
    pub arguments: String,
}

impl FunctionCall {
    /// Parse arguments to a Value. Returns Null on parse failure.
    pub fn parse_args(&self) -> serde_json::Value {
        serde_json::from_str(&self.arguments).unwrap_or(serde_json::Value::Null)
    }

    /// Re-serialize with sorted keys — required for Anthropic prompt-cache stability.
    pub fn canonicalize(&mut self) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&self.arguments) {
            if let Ok(s) = serde_json::to_string(&v) {
                self.arguments = s;
            }
        }
    }
}

// ── Message ────────────────────────────────────────────────────────────────

/// A single message in the conversation history.
///
/// This is the **storage** form. Before sending to the LLM, call
/// [`Message::to_wire`] to get the API-safe JSON value (strips internal
/// fields, applies `api_content` overrides, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Content,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,

    /// Populated on `role = Tool` messages — links back to the ToolCall.id
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,

    /// Tool name — optional but recommended on tool-result messages
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    // ── Storage-only fields (stripped before wire send) ─────────────────
    /// Model reasoning / thinking block — display-only, not sent on wire
    #[serde(skip_serializing, default)]
    pub reasoning: Option<String>,

    /// Wire-override for content (e.g. scrubbed results, voice prefix)
    #[serde(skip_serializing, default)]
    pub api_content: Option<String>,

    /// If true, do not persist this message to the session DB
    #[serde(skip_serializing, default)]
    pub ephemeral: bool,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Content::Text(text.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning: None,
            api_content: None,
            ephemeral: false,
        }
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self { role: Role::System, content: Content::Text(text.into()),
               tool_calls: None, tool_call_id: None, name: None,
               reasoning: None, api_content: None, ephemeral: false }
    }

    pub fn assistant(text: impl Into<String>, tool_calls: Option<Vec<ToolCall>>) -> Self {
        Self {
            role: Role::Assistant,
            content: Content::Text(text.into()),
            tool_calls,
            tool_call_id: None,
            name: None,
            reasoning: None,
            api_content: None,
            ephemeral: false,
        }
    }

    pub fn tool_result(
        call_id: impl Into<String>,
        tool_name: impl Into<String>,
        result: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: Content::Text(result.into()),
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
            name: Some(tool_name.into()),
            reasoning: None,
            api_content: None,
            ephemeral: false,
        }
    }

    /// Build the wire JSON value.
    /// - Applies `api_content` override if present
    /// - Strips all storage-only fields (already handled by serde skip)
    pub fn to_wire(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).expect("Message serialization never fails");
        if let Some(ref override_content) = self.api_content {
            v["content"] = serde_json::Value::String(override_content.clone());
        }
        v
    }
}

// ── Token usage ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens:     u64,
    pub completion_tokens: u64,
    pub total_tokens:      u64,
    #[serde(default)]
    pub cache_read_tokens:  u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

// ── Tool schema ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name:        String,
    pub description: String,
    /// JSON Schema object for parameters
    pub parameters:  serde_json::Value,
}

impl ToolSchema {
    /// Wrap into the OpenAI `{"type":"function","function":{...}}` shape
    pub fn to_api_value(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "function",
            "function": {
                "name":        self.name,
                "description": self.description,
                "parameters":  self.parameters,
            }
        })
    }
}

// ── Events ────────────────────────────────────────────────────────────────

/// Everything the agent loop emits. Frontends subscribe to this.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// A streaming text token from the model
    TextDelta { text: String },
    /// Thinking / reasoning token (display-only -- NOT appended to history)
    Thinking { text: String },
    /// A tool call is about to be executed
    ToolStart { name: String, args: String },
    /// A tool call finished
    ToolDone { name: String, result_len: usize },
    /// One full LLM call completed
    TurnComplete { iteration: usize, usage: Option<TokenUsage> },
    /// The agent produced a final text response -- loop done
    Done { text: String },
    /// The agent is retrying after a recoverable error (shown to user as status)
    Retrying { reason: String, attempt: usize, message: String },
    /// Something went wrong (shown to user, then agent exits)
    Error { message: String },
}

// ── Stream events from provider ────────────────────────────────────────────

/// Raw events coming out of the provider stream parser.
#[derive(Debug)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallStart { index: usize, id: String, name: String },
    ToolCallArgsDelta { index: usize, fragment: String },
    Done {
        finish_reason: String,
        usage: Option<TokenUsage>,
    },
}

// ── Turn result ────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
pub struct TurnResult {
    pub text:       String,
    pub thinking:   String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub usage:      Option<TokenUsage>,
}

// ── Chat request ───────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model:      String,
    pub messages:   Vec<serde_json::Value>, // already wire-form
    pub tools:      Vec<serde_json::Value>, // already wrapped tool schemas
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub stream:     bool,
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Message constructors ────────────────────────────────────────────────

    #[test]
    fn user_message_constructor() {
        let m = Message::user("hello");
        assert_eq!(m.role, Role::User);
        assert_eq!(m.content.as_text(), "hello");
        assert!(m.tool_calls.is_none());
        assert!(m.tool_call_id.is_none());
        assert!(!m.ephemeral);
    }

    #[test]
    fn system_message_constructor() {
        let m = Message::system("you are helpful");
        assert_eq!(m.role, Role::System);
        assert_eq!(m.content.as_text(), "you are helpful");
    }

    #[test]
    fn assistant_message_no_tools() {
        let m = Message::assistant("done", None);
        assert_eq!(m.role, Role::Assistant);
        assert!(m.tool_calls.is_none());
    }

    #[test]
    fn assistant_message_with_tool_calls() {
        let tc = vec![ToolCall {
            id:   "c1".into(),
            kind: "function".into(),
            function: FunctionCall { name: "terminal".into(), arguments: "{}".into() },
        }];
        let m = Message::assistant("running…", Some(tc.clone()));
        assert_eq!(m.tool_calls.as_ref().unwrap().len(), 1);
        assert_eq!(m.tool_calls.as_ref().unwrap()[0].id, "c1");
    }

    #[test]
    fn tool_result_message_fields() {
        let m = Message::tool_result("call_abc", "terminal", r#"{"exit_code":0}"#);
        assert_eq!(m.role, Role::Tool);
        assert_eq!(m.tool_call_id.as_deref(), Some("call_abc"));
        assert_eq!(m.name.as_deref(), Some("terminal"));
        assert_eq!(m.content.as_text(), r#"{"exit_code":0}"#);
        assert!(m.tool_calls.is_none());
    }

    #[test]
    fn user_message_empty_string() {
        let m = Message::user("");
        assert_eq!(m.content.as_text(), "");
    }

    // ── Message::to_wire ───────────────────────────────────────────────────

    #[test]
    fn to_wire_basic_user_message() {
        let m = Message::user("hi");
        let w = m.to_wire();
        assert_eq!(w["role"], "user");
        assert_eq!(w["content"], "hi");
        assert!(w.get("reasoning").is_none() || w["reasoning"].is_null());
        assert!(w.get("ephemeral").is_none() || w["ephemeral"].is_null());
    }

    #[test]
    fn to_wire_applies_api_content_override() {
        let mut m = Message::assistant("original", None);
        m.api_content = Some("scrubbed".into());
        let w = m.to_wire();
        assert_eq!(w["content"], "scrubbed");
    }

    #[test]
    fn to_wire_strips_reasoning_field() {
        let mut m = Message::assistant("answer", None);
        m.reasoning = Some("let me think…".into());
        let w = m.to_wire();
        // reasoning must not appear on the wire
        assert!(w.get("reasoning").map_or(true, |v| v.is_null()));
    }

    #[test]
    fn to_wire_strips_ephemeral_field() {
        let mut m = Message::user("temp");
        m.ephemeral = true;
        let w = m.to_wire();
        assert!(w.get("ephemeral").map_or(true, |v| v.is_null()));
    }

    #[test]
    fn to_wire_no_api_content_keeps_original_content() {
        let m = Message::user("keep me");
        let w = m.to_wire();
        assert_eq!(w["content"], "keep me");
    }

    #[test]
    fn to_wire_includes_tool_calls() {
        let tc = vec![ToolCall {
            id:   "x".into(),
            kind: "function".into(),
            function: FunctionCall { name: "f".into(), arguments: r#"{"k":"v"}"#.into() },
        }];
        let m = Message::assistant("", Some(tc));
        let w = m.to_wire();
        let calls = w["tool_calls"].as_array().expect("tool_calls should be array");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["id"], "x");
        assert_eq!(calls[0]["function"]["name"], "f");
    }

    #[test]
    fn to_wire_tool_result_includes_tool_call_id() {
        let m = Message::tool_result("call_99", "my_tool", "result");
        let w = m.to_wire();
        assert_eq!(w["role"], "tool");
        assert_eq!(w["tool_call_id"], "call_99");
        assert_eq!(w["name"], "my_tool");
    }

    // ── Content ────────────────────────────────────────────────────────────

    #[test]
    fn content_text_as_text() {
        assert_eq!(Content::Text("hello".into()).as_text(), "hello");
    }

    #[test]
    fn content_text_empty() {
        assert_eq!(Content::Text(String::new()).as_text(), "");
    }

    #[test]
    fn content_parts_returns_first_text() {
        let c = Content::Parts(vec![
            ContentPart { kind: "text".into(), text: Some("first".into()), cache_control: None },
            ContentPart { kind: "text".into(), text: Some("second".into()), cache_control: None },
        ]);
        assert_eq!(c.as_text(), "first");
    }

    #[test]
    fn content_parts_first_has_no_text_returns_empty() {
        let c = Content::Parts(vec![
            ContentPart { kind: "image_url".into(), text: None, cache_control: None },
        ]);
        assert_eq!(c.as_text(), "");
    }

    #[test]
    fn content_parts_empty_vec_returns_empty() {
        let c = Content::Parts(vec![]);
        assert_eq!(c.as_text(), "");
    }

    // ── FunctionCall ───────────────────────────────────────────────────────

    #[test]
    fn parse_args_valid_object() {
        let fc = FunctionCall {
            name: "t".into(),
            arguments: r#"{"command":"ls","workdir":"/tmp"}"#.into(),
        };
        let a = fc.parse_args();
        assert_eq!(a["command"], "ls");
        assert_eq!(a["workdir"], "/tmp");
    }

    #[test]
    fn parse_args_empty_string_returns_null() {
        let fc = FunctionCall { name: "t".into(), arguments: "".into() };
        assert!(fc.parse_args().is_null());
    }

    #[test]
    fn parse_args_invalid_json_returns_null() {
        let fc = FunctionCall { name: "t".into(), arguments: "not json at all".into() };
        assert!(fc.parse_args().is_null());
    }

    #[test]
    fn parse_args_json_array_is_valid() {
        let fc = FunctionCall { name: "t".into(), arguments: "[1,2,3]".into() };
        let a = fc.parse_args();
        assert!(a.is_array());
        assert_eq!(a[0], 1);
    }

    #[test]
    fn parse_args_nested_json() {
        let fc = FunctionCall {
            name: "t".into(),
            arguments: r#"{"a":{"b":{"c":42}}}"#.into(),
        };
        assert_eq!(fc.parse_args()["a"]["b"]["c"], 42);
    }

    #[test]
    fn canonicalize_produces_deterministic_output() {
        // Different key orderings should produce same canonical form
        let mut fc1 = FunctionCall { name: "t".into(), arguments: r#"{"b":2,"a":1}"#.into() };
        let mut fc2 = FunctionCall { name: "t".into(), arguments: r#"{"a":1,"b":2}"#.into() };
        fc1.canonicalize();
        fc2.canonicalize();
        assert_eq!(fc1.arguments, fc2.arguments);
    }

    #[test]
    fn canonicalize_noop_on_invalid_json() {
        let mut fc = FunctionCall { name: "t".into(), arguments: "bad".into() };
        fc.canonicalize(); // should not panic
        assert_eq!(fc.arguments, "bad");
    }

    // ── ToolSchema ─────────────────────────────────────────────────────────

    #[test]
    fn tool_schema_to_api_value_shape() {
        let s = ToolSchema {
            name:        "my_tool".into(),
            description: "does stuff".into(),
            parameters:  serde_json::json!({"type":"object","properties":{"x":{"type":"string"}}}),
        };
        let api = s.to_api_value();
        assert_eq!(api["type"], "function");
        assert_eq!(api["function"]["name"], "my_tool");
        assert_eq!(api["function"]["description"], "does stuff");
        assert_eq!(api["function"]["parameters"]["properties"]["x"]["type"], "string");
    }

    #[test]
    fn tool_schema_to_api_value_preserves_parameters() {
        let params = serde_json::json!({
            "type": "object",
            "properties": { "cmd": {"type":"string"} },
            "required": ["cmd"]
        });
        let s = ToolSchema { name: "n".into(), description: "d".into(), parameters: params.clone() };
        let api = s.to_api_value();
        assert_eq!(api["function"]["parameters"], params);
    }

    // ── TokenUsage ─────────────────────────────────────────────────────────

    #[test]
    fn token_usage_default_all_zero() {
        let u = TokenUsage::default();
        assert_eq!(u.prompt_tokens, 0);
        assert_eq!(u.completion_tokens, 0);
        assert_eq!(u.total_tokens, 0);
        assert_eq!(u.cache_read_tokens, 0);
        assert_eq!(u.cache_write_tokens, 0);
    }

    #[test]
    fn token_usage_serialization_roundtrip() {
        let u = TokenUsage {
            prompt_tokens:     100,
            completion_tokens: 50,
            total_tokens:      150,
            cache_read_tokens: 80,
            cache_write_tokens: 20,
        };
        let json = serde_json::to_string(&u).unwrap();
        let back: TokenUsage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.prompt_tokens, 100);
        assert_eq!(back.cache_write_tokens, 20);
    }

    // ── Role serialization ─────────────────────────────────────────────────

    #[test]
    fn role_serializes_lowercase() {
        assert_eq!(serde_json::to_value(Role::User).unwrap(), "user");
        assert_eq!(serde_json::to_value(Role::Assistant).unwrap(), "assistant");
        assert_eq!(serde_json::to_value(Role::System).unwrap(), "system");
        assert_eq!(serde_json::to_value(Role::Tool).unwrap(), "tool");
    }

    #[test]
    fn role_deserializes_from_lowercase() {
        let r: Role = serde_json::from_str(r#""user""#).unwrap();
        assert_eq!(r, Role::User);
    }

    // ── ToolCall ────────────────────────────────────────────────────────────

    #[test]
    fn tool_call_serializes_type_as_function() {
        let tc = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall { name: "f".into(), arguments: "{}".into() },
        };
        let v = serde_json::to_value(&tc).unwrap();
        assert_eq!(v["type"], "function");
        assert_eq!(v["id"], "c1");
    }
}