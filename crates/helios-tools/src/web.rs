//! Web tool — fetch a URL and return its text content.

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

        // Very basic HTML strip — remove tags for readability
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
