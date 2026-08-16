//! Async session title generator.
//!
//! After the first completed user+assistant exchange, ask the auxiliary LLM to
//! produce a short title for the session (≤ 8 words). The title is written to
//! the session store only if one hasn't been set yet, so it never overwrites a
//! user-provided title.
//!
//! The generator runs in a background tokio task (`tokio::spawn`) so it never
//! blocks the main agent loop.

use std::sync::Arc;
use tracing::{debug, warn};

use crate::provider::Provider;
use crate::store::SessionStore;
use crate::types::{ChatRequest, StreamEvent};

/// Generate a short session title from the first user+assistant exchange.
///
/// Spawns a background tokio task. Returns the task handle (callers can
/// `.await` it or just `.detach()` it by dropping the handle).
pub fn spawn_title_generation(
    provider:   Arc<dyn Provider>,
    model:      String,
    store:      Arc<SessionStore>,
    session_id: String,
    user_msg:   String,
    asst_msg:   String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(e) = generate_title(
            &provider, &model, &store, &session_id, &user_msg, &asst_msg,
        ).await {
            warn!("title generation failed: {e}");
        }
    })
}

async fn generate_title(
    provider:   &Arc<dyn Provider>,
    model:      &str,
    store:      &SessionStore,
    session_id: &str,
    user_msg:   &str,
    asst_msg:   &str,
) -> anyhow::Result<()> {
    // Don't generate a title if the session already has one
    if let Ok(Some(row)) = store.get_session(session_id) {
        if row.title.as_deref().map(|t| !t.is_empty()).unwrap_or(false) {
            return Ok(());
        }
    }

    let user_excerpt = &user_msg[..user_msg.len().min(300)];
    let asst_excerpt = &asst_msg[..asst_msg.len().min(300)];

    let prompt = format!(
        "Generate a very short title (max 6 words, no quotes, no punctuation at end) \
         for this conversation:\n\
         User: {user_excerpt}\n\
         Assistant: {asst_excerpt}\n\n\
         Title:"
    );

    let req = ChatRequest {
        model:       model.to_owned(),
        messages:    vec![serde_json::json!({ "role": "user", "content": prompt })],
        tools:       vec![],
        max_tokens:  30,
        temperature: Some(0.3),
        stream:      true,
    };

    let mut title = String::new();
    let mut stream = provider.stream(req).await?;

    use futures::StreamExt;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(t) => title.push_str(&t),
            StreamEvent::Done { .. }  => break,
            _ => {}
        }
    }

    let title = title.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_end_matches('.')
        .to_owned();

    if title.is_empty() || title.len() > 120 {
        return Ok(());
    }

    debug!("generated title for {}: {:?}", session_id, title);
    store.set_session_title_if_empty(session_id, &title)?;
    Ok(())
}
