//! Background skill review — real self-improvement after every session.
//!
//! After a session ends, `BackgroundReviewer::run()` fires as a detached
//! tokio task. It:
//!
//! 1. Summarises the recent conversation into a short transcript.
//! 2. Asks the LLM: "Should a reusable SKILL.md be created or updated?"
//! 3. If yes: calls `SkillWriteTool::run()` with the generated content.
//! 4. If a skill with that name already exists: patches it (increments version).
//! 5. Records the creation/patch in UsageMap.
//!
//! This is what "self-improving" actually means — not just the agent being
//! able to write skills on demand, but skills being generated passively
//! after every non-trivial session.
//!
//! The review runs in `tokio::spawn` — it never blocks the REPL or the
//! next user message.

use tracing::{info, warn};
use crate::skill::Skill;
use crate::tool::SkillWriteTool;
use crate::curator::UsageMap;
use helios_config::helios_home;

// ── Transcript helpers ──────────────────────────────────────────────────────

/// Build a short transcript string from a list of (role, content) pairs.
/// Truncates to avoid blowing the auxiliary LLM's context.
pub fn build_transcript(messages: &[(String, String)]) -> String {
    let mut out = String::new();
    for (role, content) in messages.iter().take(30) {
        let snippet = if content.len() > 300 {
            format!("{}...", &content[..300])
        } else {
            content.clone()
        };
        out.push_str(&format!("{}: {}\n", role, snippet));
    }
    out
}

// ── Review prompt ───────────────────────────────────────────────────────────

fn build_review_prompt(transcript: &str) -> String {
    format!(
        "You are reviewing a recent AI assistant conversation to decide if a \
         reusable SKILL.md should be created or updated.\n\n\
         A skill is only worth creating if it describes a REUSABLE PROCEDURE \
         that would help in future tasks (not a one-off answer).\n\n\
         Transcript:\n{}\n\n\
         Decision:\n\
         - If NO skill is needed, respond with exactly: NO_SKILL\n\
         - If a skill SHOULD be created or updated, respond with a complete \
           SKILL.md in this exact format:\n\n\
         ---\n\
         name = \"<kebab-case-name>\"\n\
         description = \"<one line>\"\n\
         version = 1\n\
         tags = [\"<tag1>\", \"<tag2>\"]\n\
         ---\n\n\
         <markdown body with steps, tips, examples>\n\n\
         Respond with NO_SKILL or the complete skill file, nothing else.",
        transcript
    )
}

// ── BackgroundReviewer ──────────────────────────────────────────────────────

/// Drives the post-session skill generation loop.
///
/// Call `BackgroundReviewer::run()` inside a `tokio::spawn()` after a session
/// completes. It returns immediately if there's nothing to learn.
pub struct BackgroundReviewer {
    /// Conversation messages as (role, content) pairs.
    pub messages: Vec<(String, String)>,
    /// Provider for the auxiliary LLM call.
    pub provider: std::sync::Arc<dyn helios_core::Provider>,
    /// Model to use (typically cheaper than main model).
    pub model:    String,
}

impl BackgroundReviewer {
    pub async fn run(&self) {
        if self.messages.len() < 4 {
            // Too short to learn anything
            return;
        }

        let transcript    = build_transcript(&self.messages);
        let review_prompt = build_review_prompt(&transcript);

        info!("background review: asking model for skill suggestion");

        // Build a simple ChatRequest
        let req = helios_core::ChatRequest {
            model:       self.model.clone(),
            messages:    vec![serde_json::json!({
                "role":    "user",
                "content": review_prompt,
            })],
            tools:       vec![],
            max_tokens:  800,
            temperature: Some(0.3),
            stream:      true,
        };

        let response_text = match self.provider.stream(req).await {
            Err(e) => {
                warn!("background review LLM call failed: {e}");
                return;
            }
            Ok(mut stream) => {
                use futures::StreamExt;
                let mut text = String::new();
                while let Some(event) = stream.next().await {
                    match event {
                        Ok(helios_core::StreamEvent::TextDelta(t)) => text.push_str(&t),
                        Ok(helios_core::StreamEvent::Done { .. })  => break,
                        Err(e) => { warn!("background review stream error: {e}"); return; }
                        _ => {}
                    }
                }
                text
            }
        };

        let response = response_text.trim();

        if response == "NO_SKILL" || response.is_empty() {
            info!("background review: no skill needed");
            return;
        }

        // The response should be a complete SKILL.md — parse and write it
        match Skill::parse(response, std::path::PathBuf::from("review.md")) {
            Err(e) => {
                warn!("background review: could not parse skill response: {e}");
                return;
            }
            Ok(skill) => {
                let name = skill.meta.name.clone();
                if name.is_empty() || name == "unnamed" {
                    warn!("background review: skill has no name — skipping");
                    return;
                }

                // Check if skill already exists — if so, increment version
                let skills_dir = helios_home().join("skills");
                let existing_path = skills_dir.join(format!("{}.md", name.replace(' ', "-").to_lowercase()));
                let version = if existing_path.exists() {
                    // Read existing version and increment
                    tokio::fs::read_to_string(&existing_path).await
                        .ok()
                        .and_then(|c| Skill::parse(&c, existing_path.clone()).ok())
                        .map(|s| s.meta.version + 1)
                        .unwrap_or(2)
                } else {
                    1
                };

                // Build the args for skill_write
                let tags_json: Vec<serde_json::Value> = skill.meta.tags.iter()
                    .map(|t| serde_json::Value::String(t.clone()))
                    .collect();

                let args = serde_json::json!({
                    "name":        name,
                    "description": skill.meta.description,
                    "tags":        tags_json,
                    "body":        skill.body,
                    "version":     version,
                });

                match SkillWriteTool::run(&args).await {
                    Ok(_) => {
                        info!("background review: wrote skill '{}'", name);
                        // Record usage
                        let mut usage = UsageMap::load();
                        usage.record_use(&name);
                        let _ = usage.save();
                    }
                    Err(e) => warn!("background review: failed to write skill: {e}"),
                }
            }
        }
    }
}
