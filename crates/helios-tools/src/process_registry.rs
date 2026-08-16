//! Process registry — tracks background terminal processes.
//!
//! When `terminal` is called with `background=true`, the process is spawned
//! detached and registered here. The agent can later read its output with
//! `read_process` or kill it with `kill_process`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::process::Child;

/// Entry for a running background process.
pub struct ProcessEntry {
    pub pid:     u32,
    pub command: String,
    pub child:   Child,
}

/// Global process registry — shared across tool calls within a session.
#[derive(Default, Clone)]
pub struct ProcessRegistry {
    inner: Arc<Mutex<HashMap<u32, ProcessEntry>>>,
}

impl ProcessRegistry {
    pub fn new() -> Self { Self::default() }

    pub fn insert(&self, entry: ProcessEntry) -> u32 {
        let pid = entry.pid;
        self.inner.lock().unwrap().insert(pid, entry);
        pid
    }

    pub fn pids(&self) -> Vec<(u32, String)> {
        self.inner.lock().unwrap()
            .values()
            .map(|e| (e.pid, e.command.clone()))
            .collect()
    }

    pub fn kill(&self, pid: u32) -> bool {
        if let Some(mut entry) = self.inner.lock().unwrap().remove(&pid) {
            let _ = entry.child.start_kill();
            true
        } else {
            false
        }
    }

    pub fn is_running(&self, pid: u32) -> bool {
        self.inner.lock().unwrap().contains_key(&pid)
    }
}
