//! Web search tool -- multiple backend providers with automatic selection.
//!
//! # Backend selection (in priority order)
//!
//! 1. **Brave Search** (`BRAVE_API_KEY`) — free tier: 2,000 req/month, best quality
//! 2. **Tavily** (`TAVILY_API_KEY`) — agent-optimized, excellent answer quality
//! 3. **DuckDuckGo HTML scrape** — zero key required, always available as fallback
//!
//! The tool automatically picks the first available backend. Users can force a
//! backend with the `backend` parameter.
//!
//! # web_fetch vs web_search
//!
//! - `web_fetch` — fetch a specific URL (already in helios-tools)
//! - `web_search` — search the web by query, returns ranked snippets + URLs

use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;
use tracing::debug;

use helios_core::{Tool, ToolSchema};

// ── WebSearchTool ─────────────────────────────────────────────────────────────

/// Smart web search — auto-selects Brave → Tavily → DuckDuckGo based on available keys.
#[derive(Default)]
pub struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str { "web_search" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "web_search".into(),
            description: "Search the web and return relevant results with titles, URLs, and snippets. \
                          Auto-selects the best available search backend (Brave, Tavily, or DuckDuckGo). \
                          Set BRAVE_API_KEY or TAVILY_API_KEY for higher quality results.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type":        "string",
                        "description": "Search query"
                    },
                    "num_results": {
                        "type":        "integer",
                        "description": "Number of results to return (default 5, max 10)",
                        "default":     5
                    },
                    "backend": {
                        "type":        "string",
                        "enum":        ["auto", "brave", "tavily", "duckduckgo"],
                        "description": "Force a specific backend (default: auto)",
                        "default":     "auto"
                    }
                },
                "required": ["query"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let query       = args["query"].as_str().ok_or_else(|| anyhow::anyhow!("missing: query"))?;
        let num_results = args["num_results"].as_u64().unwrap_or(5).min(10) as usize;
        let backend     = args["backend"].as_str().unwrap_or("auto");

        let result = match backend {
            "brave"      => search_brave(query, num_results).await,
            "tavily"     => search_tavily(query, num_results).await,
            "duckduckgo" => search_duckduckgo(query, num_results).await,
            _            => search_auto(query, num_results).await,
        };

        match result {
            Ok(v)  => Ok(v.to_string()),
            Err(e) => Ok(json!({ "error": e.to_string(), "query": query }).to_string()),
        }
    }
}

// ── Auto-selection ────────────────────────────────────────────────────────────

async fn search_auto(query: &str, n: usize) -> anyhow::Result<Value> {
    if std::env::var("BRAVE_API_KEY").is_ok() {
        if let Ok(r) = search_brave(query, n).await { return Ok(r); }
    }
    if std::env::var("TAVILY_API_KEY").is_ok() {
        if let Ok(r) = search_tavily(query, n).await { return Ok(r); }
    }
    search_duckduckgo(query, n).await
}

// ── Brave Search ──────────────────────────────────────────────────────────────

async fn search_brave(query: &str, n: usize) -> anyhow::Result<Value> {
    let api_key = std::env::var("BRAVE_API_KEY")
        .map_err(|_| anyhow::anyhow!("BRAVE_API_KEY not set"))?;

    let client = Client::builder().timeout(Duration::from_secs(10)).build()?;

    debug!("brave search: {:?}", query);

    let resp = client
        .get("https://api.search.brave.com/res/v1/web/search")
        .header("Accept", "application/json")
        .header("Accept-Encoding", "gzip")
        .header("X-Subscription-Token", &api_key)
        .query(&[("q", query), ("count", &n.to_string())])
        .send()
        .await?;

    if !resp.status().is_success() {
        anyhow::bail!("Brave search error {}: {}", resp.status(), resp.text().await.unwrap_or_default());
    }

    let data: Value = resp.json().await?;
    let results = data["web"]["results"].as_array()
        .map(|arr| arr.iter().take(n).map(|r| json!({
            "title":   r["title"],
            "url":     r["url"],
            "snippet": r["description"],
        })).collect::<Vec<_>>())
        .unwrap_or_default();

    Ok(json!({
        "backend": "brave",
        "query":   query,
        "results": results,
        "count":   results.len(),
    }))
}

// ── Tavily Search ─────────────────────────────────────────────────────────────

async fn search_tavily(query: &str, n: usize) -> anyhow::Result<Value> {
    let api_key = std::env::var("TAVILY_API_KEY")
        .map_err(|_| anyhow::anyhow!("TAVILY_API_KEY not set"))?;

    let client = Client::builder().timeout(Duration::from_secs(15)).build()?;

    debug!("tavily search: {:?}", query);

    let resp = client
        .post("https://api.tavily.com/search")
        .header("Content-Type", "application/json")
        .json(&json!({
            "api_key":        api_key,
            "query":          query,
            "max_results":    n,
            "include_answer": true,
        }))
        .send()
        .await?;

    if !resp.status().is_success() {
        anyhow::bail!("Tavily search error {}: {}", resp.status(), resp.text().await.unwrap_or_default());
    }

    let data: Value = resp.json().await?;

    let results = data["results"].as_array()
        .map(|arr| arr.iter().take(n).map(|r| json!({
            "title":   r["title"],
            "url":     r["url"],
            "snippet": r["content"],
            "score":   r["score"],
        })).collect::<Vec<_>>())
        .unwrap_or_default();

    let answer = data["answer"].as_str().map(|s| s.to_owned());

    Ok(json!({
        "backend": "tavily",
        "query":   query,
        "answer":  answer,
        "results": results,
        "count":   results.len(),
    }))
}

// ── DuckDuckGo (HTML scrape fallback) ─────────────────────────────────────────

async fn search_duckduckgo(query: &str, n: usize) -> anyhow::Result<Value> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("Mozilla/5.0 (compatible; helios-agent/0.1)")
        .build()?;

    debug!("duckduckgo search: {:?}", query);

    // Use DuckDuckGo HTML endpoint — no API key required
    let resp = client
        .get("https://html.duckduckgo.com/html/")
        .query(&[("q", query)])
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await?;

    if !resp.status().is_success() {
        anyhow::bail!("DuckDuckGo error: {}", resp.status());
    }

    let html = resp.text().await?;
    let results = parse_ddg_html(&html, n);

    Ok(json!({
        "backend": "duckduckgo",
        "query":   query,
        "results": results,
        "count":   results.len(),
        "note":    "DuckDuckGo fallback — set BRAVE_API_KEY or TAVILY_API_KEY for better results",
    }))
}

/// Minimal HTML scraper for DuckDuckGo results.
/// Parses `<a class="result__a">` anchors and sibling `.result__snippet` spans.
fn parse_ddg_html(html: &str, max: usize) -> Vec<Value> {
    let mut results = Vec::new();
    // Very simple state-machine — avoids pulling in an HTML parser crate
    let mut remaining = html;

    while results.len() < max {
        // Find result link
        let Some(a_start) = remaining.find("class=\"result__a\"") else { break };
        remaining = &remaining[a_start..];

        // Extract href
        let href = extract_attr(remaining, "href").unwrap_or_default();
        // Extract link text
        let title = extract_tag_content(remaining, "a").unwrap_or_default();

        // Advance past this link
        let Some(a_end) = remaining.find("</a>") else { break };
        remaining = &remaining[a_end + 4..];

        // Find snippet (may come before the next result link)
        let snippet = if let Some(sn_pos) = remaining.find("result__snippet") {
            let snip_area = &remaining[sn_pos..];
            extract_tag_content(snip_area, "a")
                .or_else(|| extract_tag_content(snip_area, "span"))
                .unwrap_or_default()
        } else {
            String::new()
        };

        if !href.is_empty() && !title.is_empty() {
            // Skip DuckDuckGo internal URLs
            if !href.starts_with("//duckduckgo") && !href.contains("duckduckgo.com") {
                results.push(json!({
                    "title":   clean_text(&title),
                    "url":     clean_href(&href),
                    "snippet": clean_text(&snippet),
                }));
            }
        }
    }

    results
}

fn extract_attr(s: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start  = s.find(&needle)? + needle.len();
    let end    = s[start..].find('"')?;
    Some(s[start..start + end].to_owned())
}

fn extract_tag_content(s: &str, tag: &str) -> Option<String> {
    let start = s.find('>')? + 1;
    let close = format!("</{tag}>");
    let end   = s[start..].find(&close)?;
    Some(s[start..start + end].to_owned())
}

fn clean_text(s: &str) -> String {
    // Strip HTML tags and decode basic entities
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _   => if !in_tag { out.push(c); }
        }
    }
    out.replace("&amp;", "&")
       .replace("&lt;", "<")
       .replace("&gt;", ">")
       .replace("&quot;", "\"")
       .replace("&#x27;", "'")
       .trim()
       .to_owned()
}

fn clean_href(href: &str) -> String {
    // DuckDuckGo wraps URLs: //duckduckgo.com/l/?uddg=<encoded-url>
    if let Some(pos) = href.find("uddg=") {
        let encoded = &href[pos + 5..];
        let end = encoded.find('&').unwrap_or(encoded.len());
        if let Ok(decoded) = urlencoding_decode(&encoded[..end]) {
            return decoded;
        }
    }
    href.to_owned()
}

fn urlencoding_decode(s: &str) -> Result<String, std::string::FromUtf8Error> {
    let mut out: Vec<u8> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i+1..i+3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out)
}

// ── WebFetchTool (kept for direct URL fetching) ───────────────────────────────

/// Fetch the contents of a specific URL (distinct from web_search).
#[derive(Default)]
pub struct WebFetchTool;

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str { "web_fetch" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "web_fetch".into(),
            description: "Fetch the contents of a specific URL. Strips HTML tags. Use web_search \
                          to find URLs by query; use this tool to read a specific page.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type":        "string",
                        "description": "URL to fetch"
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
        let url     = args["url"].as_str().ok_or_else(|| anyhow::anyhow!("missing: url"))?;
        let timeout = args["timeout"].as_u64().unwrap_or(15);

        let client = Client::builder()
            .timeout(Duration::from_secs(timeout))
            .user_agent("Mozilla/5.0 (compatible; helios-agent/0.1)")
            .build()?;

        let resp = client.get(url).send().await
            .map_err(|e| anyhow::anyhow!("fetch error: {e}"))?;

        if !resp.status().is_success() {
            return Ok(json!({
                "error":  "http_error",
                "status": resp.status().as_u16(),
                "url":    url,
            }).to_string());
        }

        let content_type = resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        let body = resp.text().await.unwrap_or_default();
        let text = if content_type.contains("text/html") || body.trim_start().starts_with('<') {
            strip_html(&body)
        } else {
            body.clone()
        };

        const MAX_CHARS: usize = 20_000;
        let truncated = text.len() > MAX_CHARS;
        let output = if truncated { text[..MAX_CHARS].to_owned() } else { text };

        Ok(json!({
            "url":          url,
            "content":      output,
            "truncated":    truncated,
            "content_type": content_type,
        }).to_string())
    }
}

fn strip_html(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag    = false;
    let mut in_script = false;
    let mut i = 0;
    let bytes = html.as_bytes();

    while i < bytes.len() {
        // Detect <script> / <style> blocks to skip entirely
        if !in_tag && i + 7 < bytes.len() {
            let sl = &html[i..i+7].to_lowercase();
            if sl.starts_with("<script") || sl.starts_with("<style") {
                in_script = true;
            }
        }
        if in_script {
            if i + 9 < bytes.len() {
                let sl = &html[i..i+9].to_lowercase();
                if sl.starts_with("</script") || sl.starts_with("</style") {
                    in_script = false;
                    i += 9;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        match bytes[i] {
            b'<' => { in_tag = true; }
            b'>' => { in_tag = false; out.push(' '); }
            _ if !in_tag => {
                out.push(html.chars().nth(i).unwrap_or(' '));
            }
            _ => {}
        }
        i += 1;
    }

    // Collapse whitespace and decode entities
    out.split_whitespace()
       .collect::<Vec<_>>()
       .join(" ")
       .replace("&amp;", "&")
       .replace("&lt;", "<")
       .replace("&gt;", ">")
       .replace("&nbsp;", " ")
       .replace("&quot;", "\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_basic() {
        let r = strip_html("<h1>Hello</h1><p>World</p>");
        assert!(r.contains("Hello"));
        assert!(r.contains("World"));
        assert!(!r.contains('<'));
    }

    #[test]
    fn strip_html_removes_scripts() {
        let r = strip_html("<p>keep</p><script>evil()</script><p>this</p>");
        assert!(r.contains("keep"));
        assert!(r.contains("this"));
        assert!(!r.contains("evil"));
    }

    #[test]
    fn clean_text_strips_tags() {
        assert_eq!(clean_text("<b>hello</b>"), "hello");
    }

    #[test]
    fn parse_ddg_html_empty() {
        let results = parse_ddg_html("no results here", 5);
        assert!(results.is_empty());
    }
}
