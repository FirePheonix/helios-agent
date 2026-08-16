//! helios-managed — subagent delegation with shared iteration budget.
//!
//! # The `delegate_task` tool
//!
//! The agent can call `delegate_task` to spin up a focused child agent
//! for a specific subtask. The child:
//! - Gets its own isolated session (fresh UUID, fresh history)
//! - Shares the same provider (same API credentials)
//! - Has a restricted tool set (only tools the parent allows)
//! - Is bounded by an `IterationBudget` capped at a fraction of the parent's remaining
//!
//! The child runs synchronously inside the parent's tool dispatch and its
//! final response is returned as the tool result.
//!
//! # IterationBudget
//!
//! A shared atomic counter prevents child agents from consuming the entire
//! session budget while the parent waits. When the budget hits zero, the
//! child stops cleanly and returns whatever it has so far.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::Value;
use tracing::{info, warn};

use helios_core::{
    Agent, AgentEvent, LoopConfig, Provider, Session, SessionStore, ToolRouter, Tool, ToolSchema,
};

// ── IterationBudget ─────────────────────────────────────────────────────────

/// Shared iteration counter between parent and child agents.
///
/// When the parent creates a child, it allocates a slice of its remaining
/// budget. Both share the same `Arc<IterationBudget>` instance, so every
/// iteration consumed by the child reduces the parent's available budget.
#[derive(Debug)]
pub struct IterationBudget {
    remaining: AtomicUsize,
}

impl IterationBudget {
    pub fn new(total: usize) -> Arc<Self> {
        Arc::new(Self { remaining: AtomicUsize::new(total) })
    }

    /// Try to consume one iteration. Returns `false` if budget exhausted.
    pub fn consume(&self) -> bool {
        let current = self.remaining.load(Ordering::Relaxed);
        if current == 0 { return false; }
        self.remaining.fetch_sub(1, Ordering::Relaxed);
        true
    }

    pub fn remaining(&self) -> usize {
        self.remaining.load(Ordering::Relaxed)
    }
}

// ── DelegateTask tool ────────────────────────────────────────────────────────

/// The `delegate_task` tool — spawns a focused child agent.
pub struct DelegateTaskTool {
    pub provider: Arc<dyn Provider>,
    pub store:    Arc<SessionStore>,
    pub config:   LoopConfig,
    pub budget:   Arc<IterationBudget>,
}

#[async_trait]
impl Tool for DelegateTaskTool {
    fn name(&self)    -> &str { "delegate_task" }
    fn toolset(&self) -> &str { "managed" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "delegate_task".into(),
            description:
                "Delegate a focused subtask to a child agent. The child gets its own \
                 session, runs the task, and returns the result. Use for well-scoped \
                 subtasks that benefit from a clean context: research, code review, \
                 data extraction, summarization."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type":        "string",
                        "description": "Complete description of the subtask for the child agent"
                    },
                    "budget": {
                        "type":        "integer",
                        "description": "Max iterations for the child (default: 10, max: 25)",
                        "default":     10
                    },
                    "system_prompt": {
                        "type":        "string",
                        "description": "Optional custom system prompt for the child (default: generic assistant)"
                    }
                },
                "required": ["task"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let task = args["task"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: task"))?;
        let child_budget_cap = args["budget"].as_u64().unwrap_or(10).min(25) as usize;
        let system_prompt = args["system_prompt"].as_str()
            .unwrap_or("You are a focused AI assistant. Complete the given task concisely.")
            .to_owned();

        // Check parent budget
        let parent_remaining = self.budget.remaining();
        if parent_remaining == 0 {
            return Ok(serde_json::json!({
                "error": "delegation cancelled — parent iteration budget exhausted"
            }).to_string());
        }

        // Child gets min(child_budget_cap, parent_remaining / 2) iterations
        let child_budget = child_budget_cap.min(parent_remaining / 2).max(1);

        info!("delegating task to child agent (budget={child_budget}): {}",
              &task[..task.len().min(100)]);

        // Build child session
        let child_session_id = uuid::Uuid::new_v4().to_string();
        let mut child_session = Session::new(system_prompt, &self.config.model);
        child_session.id = child_session_id.clone();

        // Child tool router is empty by default — parent controls what child can use
        let child_tools = ToolRouter::new();

        let child_config = LoopConfig {
            max_iterations: child_budget,
            ..self.config.clone()
        };

        let mut child_agent = Agent::new(
            self.provider.clone(),
            child_tools,
            self.store.clone(),
            child_config,
        );

        // Extract the interrupt handle before the mutable borrow in run()
        let child_interrupt = child_agent.interrupt.clone();

        // Run the child
        let mut response_text = String::new();
        let mut error_text: Option<String> = None;
        let budget_ref = self.budget.clone();

        let result = child_agent.run(&mut child_session, task, &mut |event| {
            // Consume parent budget on each child turn-complete
            match &event {
                AgentEvent::TurnComplete { .. } => {
                    if !budget_ref.consume() {
                        warn!("parent budget exhausted during child run — interrupting");
                        child_interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                AgentEvent::Done { text } => {
                    response_text = text.clone();
                }
                AgentEvent::Error { message } => {
                    error_text = Some(message.clone());
                }
                _ => {}
            }
        }).await;

        match result {
            Ok(text) => {
                let final_text = if !text.is_empty() { text } else { response_text };
                info!("child agent completed, {} tokens used",
                      child_session.input_tokens + child_session.output_tokens);
                Ok(serde_json::json!({
                    "result":        final_text,
                    "input_tokens":  child_session.input_tokens,
                    "output_tokens": child_session.output_tokens,
                }).to_string())
            }
            Err(e) => {
                let err = error_text.unwrap_or_else(|| e.to_string());
                Ok(serde_json::json!({ "error": err }).to_string())
            }
        }
    }
}
