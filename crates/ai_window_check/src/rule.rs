//! Responsibility: Connect the window check's monitor to the enforcer (BlockRule).

use crate::grants::GrantTarget;
use crate::monitor::FocusMonitor;
use chrono::Utc;
use enforcer::{normalize_process_name, BlockEvent, BlockRule, ProcessSnapshot};
use std::collections::HashSet;
use std::sync::Arc;

/// Responsibility: Report the monitor's blocked processes to the enforcer.
///
/// Blocks apps that an AI judge finds unrelated to the declared task.
pub struct AiWindowCheck {
    monitor: Arc<FocusMonitor>,
}

impl AiWindowCheck {
    pub fn new(monitor: Arc<FocusMonitor>) -> Self {
        Self { monitor }
    }
}

impl BlockRule for AiWindowCheck {
    fn id(&self) -> &str {
        "ai_window_check"
    }

    fn name(&self) -> &str {
        "AI window check"
    }

    fn description(&self) -> &str {
        "Periodically shows the AI your recent windows and a screenshot, and blocks \
         apps or closes browser tabs it judges unrelated to your current task"
    }

    fn evaluate(&self, processes: &[ProcessSnapshot]) -> Vec<BlockEvent> {
        // Cheat time: the blocks the AI made rest (they come back when it ends).
        if self.monitor.store().get().cheat_active {
            return Vec::new();
        }
        let blocks = self.monitor.state().process_blocks();
        if blocks.is_empty() {
            return Vec::new();
        }
        processes
            .iter()
            .filter_map(|process| {
                let name = normalize_process_name(&process.name);
                blocks
                    .iter()
                    .find(|(blocked, _)| *blocked == name)
                    .map(|(_, reason)| BlockEvent::new(process, format!("off-task: {reason}")))
            })
            .collect()
    }

    /// Always-allowed programs, browsers (their tabs are judged instead) and an app whose
    /// access request was approved, while its temporary state holds, or that is not looked at
    /// after a privacy request, are never closed as
    /// another program's helper (one in the same folder, such as Excel beside a blocked
    /// Outlook).
    fn keeps(&self, process: &ProcessSnapshot) -> bool {
        let config = self.monitor.store().get();
        if config.is_always_allowed(&process.name) || config.is_browser(&process.name) {
            return true;
        }
        if self
            .monitor
            .privacy_in_force(&config, Utc::now())
            .iter()
            .any(|pass| pass.covers(&config, &process.name, ""))
        {
            return true;
        }
        let in_force: HashSet<String> = ai_client::states::active(Utc::now())
            .into_iter()
            .map(|state| state.id)
            .collect();
        if in_force.is_empty() {
            return false;
        }
        self.monitor.access_log().get().log.iter().any(|entry| {
            in_force.contains(&entry.state_id)
                && matches!(entry.target, GrantTarget::App { .. })
                && entry.target.matches(&config, &process.name, "")
        })
    }
}

/// Responsibility: Hand out a shared AiWindowCheck as a block rule.
#[derive(Clone)]
pub struct AiWindowCheckHandle {
    inner: Arc<AiWindowCheck>,
}

impl AiWindowCheckHandle {
    pub fn new(monitor: Arc<FocusMonitor>) -> Self {
        Self {
            inner: Arc::new(AiWindowCheck::new(monitor)),
        }
    }

    pub fn rule(&self) -> Arc<dyn BlockRule> {
        Arc::clone(&self.inner) as Arc<dyn BlockRule>
    }
}
