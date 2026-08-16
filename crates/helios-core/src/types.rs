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
    /// Thinking / reasoning token (display-only — NOT appended to history)
    Thinking { text: String },
    /// A tool call is about to be executed
    ToolStart { name: String, args: String },
    /// A tool call finished
    ToolDone { name: String, result_len: usize },
    /// One full LLM call completed
    TurnComplete { iteration: usize, usage: Option<TokenUsage> },
    /// The agent produced a final text response — loop done
    Done { text: String },
    /// Something went wrong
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

    #[test]
    fn message_to_wire_strips_internal_fields() {
        let mut msg = Message::assistant("hello", None);
        msg.reasoning  = Some("internal thought".into());
        msg.api_content = Some("override".into());
        msg.ephemeral   = true;

        let wire = msg.to_wire();
        assert_eq!(wire["role"], "assistant");
        // api_content override is applied
        assert_eq!(wire["content"], "override");
        // storage-only fields are absent
        assert!(wire.get("reasoning").is_none() || wire["reasoning"].is_null());
        assert!(wire.get("ephemeral").is_none() || wire["ephemeral"].is_null());
    }

    #[test]
    fn tool_result_message_fields() {
        let msg = Message::tool_result("call_abc", "terminal", r#"{"exit_code":0}"#);
        assert_eq!(msg.role, Role::Tool);
        assert_eq!(msg.tool_call_id.as_deref(), Some("call_abc"));
        assert_eq!(msg.name.as_deref(), Some("terminal"));
        assert_eq!(msg.content.as_text(), r#"{"exit_code":0}"#);
    }

    #[test]
    fn tool_schema_to_api_value() {
        let schema = ToolSchema {
            name:        "my_tool".into(),
            description: "does stuff".into(),
            parameters:  serde_json::json!({"type": "object", "properties": {}}),
        };
        let api = schema.to_api_value();
        assert_eq!(api["type"], "function");
        assert_eq!(api["function"]["name"], "my_tool");
        assert_eq!(api["function"]["description"], "does stuff");
    }

    #[test]
    fn function_call_parse_args() {
        let fc = FunctionCall {
            name:      "terminal".into(),
            arguments: r#"{"command":"ls","workdir":"/tmp"}"#.into(),
        };
        let args = fc.parse_args();
        assert_eq!(args["command"], "ls");
        assert_eq!(args["workdir"], "/tmp");
    }

    #[test]
    fn function_call_parse_args_invalid_json_returns_null() {
        let fc = FunctionCall {
            name:      "bad".into(),
            arguments: "not json".into(),
        };
        let args = fc.parse_args();
        assert!(args.is_null());
    }

    #[test]
    fn content_as_text_text_variant() {
        let c = Content::Text("hello".into());
        assert_eq!(c.as_text(), "hello");
    }

    #[test]
    fn content_as_text_parts_variant() {
        let c = Content::Parts(vec![
            ContentPart { kind: "text".into(), text: Some("first".into()), cache_control: None },
            ContentPart { kind: "text".into(), text: Some("second".into()), cache_control: None },
        ]);
        // as_text returns first part
        assert_eq!(c.as_text(), "first");
    }

    #[test]
    fn token_usage_default_is_zero() {
        let u = TokenUsage::default();
        assert_eq!(u.prompt_tokens, 0);
        assert_eq!(u.completion_tokens, 0);
        assert_eq!(u.cache_read_tokens, 0);
    }
}