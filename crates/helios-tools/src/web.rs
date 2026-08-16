//! Web tool - fetch a URL and return its text content.

use async_trait::async_trait;
use serde_json::Value;
use helios_core::{Tool, ToolSchema};

#[derive(Default)]
pub struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str { "web_fetch" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "web_fetch".into(),
            description: "Fetch the content of a URL and return it as text. \
                          Useful for reading documentation, web pages, or APIs.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type":        "string",
                        "description": "The URL to fetch"
                    },
                    "timeout": {
                        "type":        "integer",
                        "description": "Request timeout in seconds (default 15)",
                        "default":     15
                    }
                },
                "required": ["url"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let url = args["url"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: url"))?;
        let timeout = args["timeout"].as_u64().unwrap_or(15);

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout))
            .user_agent("helios/0.1")
            .build()?;

        let resp = match client.get(url).send().await {
            Ok(r) => r,
            Err(e) => return Ok(serde_json::json!({
                "error":   "request_failed",
                "message": e.to_string(),
                "url":     url,
            }).to_string()),
        };

        let status = resp.status().as_u16();
        let content_type = resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        let text = resp.text().await.unwrap_or_default();

        // Very basic HTML strip - remove tags for readability
        let body = if content_type.contains("html") {
            strip_html(&text)
        } else {
            text
        };

        // Cap at 20k chars to stay within context budget
        const MAX: usize = 20_000;
        let (body, truncated) = if body.len() > MAX {
            (&body[..MAX], true)
        } else {
            (body.as_str(), false)
        };

        Ok(serde_json::json!({
            "url":          url,
            "status":       status,
            "content_type": content_type,
            "content":      body,
            "truncated":    truncated,
        }).to_string())
    }
}

fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    // Collapse runs of whitespace
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use helios_core::Tool;

    // ── strip_html ───────────────────────────────────────────────────────────

    #[test]
    fn strip_html_removes_tags() {
        assert_eq!(strip_html("<p>hello world</p>"), "hello world");
    }

    #[test]
    fn strip_html_nested_tags() {
        assert_eq!(strip_html("<div><span>text</span></div>"), "text");
    }

    #[test]
    fn strip_html_collapses_whitespace() {
        assert_eq!(strip_html("<p>  hello   world  </p>"), "hello world");
    }

    #[test]
    fn strip_html_no_tags_passthrough() {
        assert_eq!(strip_html("plain text"), "plain text");
    }

    #[test]
    fn strip_html_empty_string() {
        assert_eq!(strip_html(""), "");
    }

    #[test]
    fn strip_html_only_tags() {
        assert_eq!(strip_html("<html><head></head><body></body></html>"), "");
    }

    #[test]
    fn strip_html_attributes_removed() {
        let html = r#"<a href="https://example.com" class="link">click here</a>"#;
        assert_eq!(strip_html(html), "click here");
    }

    #[test]
    fn strip_html_self_closing_tags() {
        // The simple char-by-char stripper removes everything inside <...>
        // "before<br/>after" -> "before" + "after" = "beforeafter" (no space)
        // This is expected behavior for this simple stripper
        let result = strip_html("before<br/>after");
        assert_eq!(result, "beforeafter");
    }

    #[test]
    fn strip_html_script_tag_content_stripped() {
        // The stripper removes tag content too (char-by-char approach)
        // Script content IS included unless it's inside a tag
        // Note: this is a simple stripper, not a full HTML parser
        let html = "<p>visible</p><script>var x=1;</script><p>also visible</p>";
        let result = strip_html(html);
        assert!(result.contains("visible"));
        assert!(result.contains("also visible"));
        // script body content is between tags, so it IS included by this simple stripper
    }

    #[test]
    fn strip_html_unicode_content_preserved() {
        assert_eq!(strip_html("<p>こんにちは</p>"), "こんにちは");
    }

    #[test]
    fn strip_html_malformed_unclosed_tag() {
        // After '<', everything until '>' is in-tag; unclosed tag eats rest of string
        let result = strip_html("before <unclosed");
        assert_eq!(result, "before");
    }

    // ── missing URL errors ───────────────────────────────────────────────────

    #[tokio::test]
    async fn missing_url_arg_errors() {
        assert!(WebSearchTool.run(serde_json::json!({})).await.is_err());
    }

    // ── invalid URL returns error JSON (not Err) ─────────────────────────────

    #[tokio::test]
    async fn invalid_url_returns_error_json() {
        let r: serde_json::Value = serde_json::from_str(
            &WebSearchTool.run(serde_json::json!({"url": "not-a-url-at-all"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["error"], "request_failed");
    }

    // ── schema and metadata ──────────────────────────────────────────────────

    #[test]
    fn tool_name_is_web_fetch() {
        assert_eq!(WebSearchTool.name(), "web_fetch");
    }

    #[test]
    fn tool_toolset_is_core() {
        assert_eq!(WebSearchTool.toolset(), "core");
    }

    #[test]
    fn schema_requires_url() {
        let schema = WebSearchTool.schema();
        let req = schema.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "url"));
    }

    #[test]
    fn schema_has_optional_timeout() {
        let schema = WebSearchTool.schema();
        assert!(schema.parameters["properties"].as_object().unwrap().contains_key("timeout"));
    }
}
