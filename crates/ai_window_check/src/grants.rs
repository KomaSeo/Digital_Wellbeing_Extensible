//! Responsibility: Define access requests (which app or website, for how long, for which
//! purpose) and their log of the AI's decisions.
//!
//! Access requests: the user asks to use an app or website that the focus check
//! blocks, and says what it is for. If the AI approves, the blocks of that app or
//! site are lifted and the purpose becomes a temporary state (`ai_client::states`)
//! for the minutes granted: every window check then knows it, so the same purpose
//! is allowed on any app or site, and use for anything else is off task (the owner:
//! "허용을 State로 대체"). Before rc.132 an approval was a grant on the app or site
//! itself; the names `Grant…` and the file `grants\<user>.json` stay from then.

use crate::config::AiFocusConfig;
use crate::privacy::PrivacyPass;
use chrono::{DateTime, Utc};
use enforcer::normalize_process_name;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const LOG_CAPACITY: usize = 50;

/// Responsibility: Name what an access request is for (an app, or browser tabs by title
/// keyword) and decide whether a window or a block key falls under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrantTarget {
    /// A program by process name (`spotify` and `Spotify.exe` are the same).
    App { process: String },
    /// Browser tabs whose title contains this text, ignoring case.
    Site { keyword: String },
}

impl GrantTarget {
    /// Process names as `name.exe`, keywords trimmed.
    pub fn normalized(&self) -> Self {
        match self {
            Self::App { process } => Self::App {
                process: normalize_process_name(process),
            },
            Self::Site { keyword } => Self::Site {
                keyword: keyword.trim().to_string(),
            },
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::App { process } => process.trim().is_empty(),
            Self::Site { keyword } => keyword.trim().is_empty(),
        }
    }

    /// Does this window fall under the request?
    pub fn matches(&self, config: &AiFocusConfig, process_name: &str, title: &str) -> bool {
        match self {
            Self::App { process } => normalize_process_name(process_name) == *process,
            Self::Site { keyword } => {
                config.is_browser(process_name) && page_contains(title, keyword)
            }
        }
    }

    /// Does a block-list key (`steam.exe`, or `chrome.exe|tab title`) fall under the request?
    pub fn matches_block_key(&self, key: &str) -> bool {
        match self {
            Self::App { process } => key == process,
            Self::Site { keyword } => key
                .split_once('|')
                .is_some_and(|(_, title)| page_contains(title, keyword)),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::App { process } => process.clone(),
            Self::Site { keyword } => format!("sites with \"{keyword}\" in the tab title"),
        }
    }
}

/// Is `keyword` in the page's own title? The name the browser adds does not count: "google"
/// would otherwise mean every page in Google Chrome.
fn page_contains(title: &str, keyword: &str) -> bool {
    browser_pages::without_browser_name(title)
        .to_lowercase()
        .contains(&keyword.to_lowercase())
}

/// Responsibility: Say how long the user asks for access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrantDuration {
    Minutes {
        minutes: u32,
    },
    /// Until revoked: no longer offered (a state lasts at most a day); kept so older logs
    /// still read, and decided like [`GrantDuration::AiDecides`].
    Permanent,
    /// The user does not choose: the AI grants what the purpose needs, within the settings'
    /// limits. What the Focus app sends.
    AiDecides,
}

/// Responsibility: Say what happened to an access request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrantEvent {
    /// The user asked; `approved` is the AI's decision.
    Requested {
        duration: GrantDuration,
        approved: bool,
        /// Minutes the purpose's state holds; `None` when rejected.
        granted_minutes: Option<u32>,
    },
    /// Older logs only (before rc.132): a grant taken back after off-purpose use. Its state
    /// is now ended instead (the states' own log).
    RevokedForMisuse,
    /// Older logs only (before rc.132): a grant revoked in the settings.
    RevokedByAdmin,
}

/// Responsibility: Record one access request with its target, purpose and the AI's answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantLogEntry {
    pub at: DateTime<Utc>,
    pub target: GrantTarget,
    pub purpose: String,
    pub event: GrantEvent,
    /// The AI's answer.
    pub message: String,
    /// The temporary state an approval made (empty when rejected, and in older logs).
    #[serde(default)]
    pub state_id: String,
    /// It asked that the app or website is not looked at (`privacy.rs`), not for access.
    #[serde(default)]
    pub privacy: bool,
}

impl GrantLogEntry {
    pub fn is_approved(&self) -> bool {
        matches!(self.event, GrantEvent::Requested { approved: true, .. })
    }
}

/// Responsibility: Hold the log of access requests (the contents of `grants\<user>.json`;
/// the grants in force that older versions kept there are read as states once, see
/// `agent_runtime`).
///
/// Only the process running the monitor writes `grants.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GrantState {
    /// Newest last, capped.
    pub log: VecDeque<GrantLogEntry>,
    /// Apps and websites that are not looked at while their to-do runs; the ended ones are
    /// taken out at the next approval.
    pub privacy: Vec<PrivacyPass>,
}

impl GrantState {
    pub fn push_log(&mut self, entry: GrantLogEntry) {
        if self.log.len() >= LOG_CAPACITY {
            self.log.pop_front();
        }
        self.log.push_back(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AiFocusConfig {
        AiFocusConfig::default()
    }

    #[test]
    fn app_target_matches_by_normalized_name() {
        let target = GrantTarget::App {
            process: "Spotify".into(),
        }
        .normalized();
        assert!(target.matches(&config(), "spotify.exe", "whatever"));
        assert!(target.matches_block_key("spotify.exe"));
        assert!(!target.matches(&config(), "steam.exe", "Spotify"));
    }

    #[test]
    fn site_target_matches_browser_titles_only() {
        let target = GrantTarget::Site {
            keyword: "YouTube".into(),
        };
        assert!(target.matches(&config(), "chrome.exe", "Rust 강의 - youtube"));
        assert!(!target.matches(&config(), "notepad.exe", "youtube notes"));
        assert!(target.matches_block_key("chrome.exe|Rust 강의 - YouTube"));
        assert!(!target.matches_block_key("steam.exe"));
    }

    #[test]
    fn older_files_with_grants_in_force_still_read() {
        let state: GrantState = serde_json::from_value(serde_json::json!({
            "grants": [{ "id": "g1" }],
            "log": [{
                "at": "2026-12-01T00:00:00Z",
                "target": { "kind": "app", "process": "spotify.exe" },
                "purpose": "음악",
                "event": { "kind": "revoked_for_misuse" },
                "message": ""
            }]
        }))
        .unwrap();
        assert_eq!(state.log.len(), 1);
        assert!(state.log[0].state_id.is_empty());
    }

    #[test]
    fn json_shapes() {
        let json_value = serde_json::to_value(GrantTarget::Site {
            keyword: "docs.rs".into(),
        })
        .unwrap();
        assert_eq!(
            json_value,
            serde_json::json!({ "kind": "site", "keyword": "docs.rs" })
        );
        let duration: GrantDuration =
            serde_json::from_value(serde_json::json!({ "kind": "minutes", "minutes": 30 }))
                .unwrap();
        assert_eq!(duration, GrantDuration::Minutes { minutes: 30 });
    }
}
