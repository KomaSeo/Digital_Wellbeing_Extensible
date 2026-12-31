//! Responsibility: Expose the AI window check's public API.
//!
//! AI window check: an AI judges the front window against the current to-do.
//!
//! While a focus session runs, [`FocusMonitor`] samples the foreground window
//! every few seconds into an activity history. On each check interval it sends
//! the declared task, that history and (optionally) a screenshot to a [`Judge`]
//! (Claude by default). Apps judged off-task enough times in a row are reported
//! to the enforcer through [`AiWindowCheck`]; browser tabs are closed instead.
//!
//! Walkthrough of every module (Korean): `docs/ai_window_check.md`.

pub mod access_review;
mod config;
pub mod grants;
mod judge;
mod monitor;
mod passed_up;
pub mod platform;
pub mod privacy;
mod rule;
mod settings_file;

// The Claude client and the JSON file store live in their own crates (`ai_client`,
// `json_store`); these names keep the paths inside this crate short.
pub(crate) use ai_client::{claude, connection, usage};
pub(crate) use json_store as store;

pub use config::{
    AiFocusConfig, AiFocusStore, ConfigError, BUILT_IN_ALWAYS_ALLOW, DEFAULT_MEDIUM_MODEL,
    DEFAULT_MODEL, DEFAULT_WEAK_MODEL, EFFORT_LEVELS, MAX_SECONDS_BEFORE_FIRST_CHECK,
};
pub use judge::{CheckLevel, ClaudeJudge, Judge, JudgeError, JudgeRequest, Judgement, Verdict};
pub use monitor::{
    claude_judge_provider, AccessError, ActivityEntry, BlockSet, BlockedEntry, FocusMonitor,
    JudgeProvider, MonitorState, NewBlock, SavedBlocks, VerdictLogEntry,
};
pub use passed_up::{PassedUp, PassedWindow};
pub use rule::{AiWindowCheck, AiWindowCheckHandle};

pub use settings_file::SETTINGS_FILE;
