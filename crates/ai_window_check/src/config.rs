//! Responsibility: Define the AI focus settings, and load, save and reload them from
//! ai_focus.json.

use crate::judge::CheckLevel;
use enforcer::normalize_process_name;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use thiserror::Error;

/// The three sizes of model the user chooses (the owner: "모델을 3단계로 나눠서 강한 모델(지금의
/// opus), 중간 모델(지금의 sonnet), 약한 모델(지금의 Haiku)로 나누고 각각의 모델을 유저가 지정할 수
/// 있게 해줘"): strong, medium, weak.
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
pub const DEFAULT_MEDIUM_MODEL: &str = "claude-sonnet-5-5";
pub const DEFAULT_WEAK_MODEL: &str = "claude-haiku-5-5";
/// The effort levels the Messages API takes, least to most thinking.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Responsibility: Report why the settings could not be loaded or saved.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Responsibility: Hold every AI focus setting and answer questions about it (is this app
/// allowed, private, a browser; which API key to use).
///
/// Persisted settings for [`crate::AiWindowCheck`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiFocusConfig {
    /// A focus session is running: the monitor samples activity and asks the judge.
    pub session_active: bool,
    /// What the user says they are working on right now.
    pub task: String,
    /// Which to-do or appointment the task belongs to (the planner's `Assignment::scope`;
    /// empty without a planner). An approved privacy request holds only for it.
    /// Runtime only, like `task` in the agent: never saved.
    #[serde(skip)]
    pub task_scope: String,
    /// Cheat time runs (the planner's `CheatSession`): no window checks, and the blocks the
    /// AI made are not enforced. Runtime
    /// only: the planner sets it again after a restart.
    #[serde(skip)]
    pub cheat_active: bool,
    /// Seconds a new window (an app or page without a verdict) has to stay open before it is
    /// judged; `0` judges it at the sample that first sees it. The owner: "일정 시간 이상
    /// 웹사이트가 켜져 있으면 그것만 검사하고 싶긴해". At most
    /// [`MAX_SECONDS_BEFORE_FIRST_CHECK`].
    pub seconds_before_first_check: u64,
    /// Seconds after which a window judged unsure (or an app judged off_task that is
    /// still collecting strikes) is judged again; also the pause after a failed call.
    /// New windows wait for `seconds_before_first_check` instead.
    pub check_interval_secs: u64,
    /// The strong model: picks and reviews to-dos, reviews requests, and has the last word in a
    /// window check ([`Self::check_models`]).
    pub model: String,
    /// The medium model: checks again the windows the weak one found off task.
    pub medium_model: String,
    /// The weak model: every window check asks it first, and it chooses a to-do's usage rules.
    pub weak_model: String,
    /// How much the AI thinks before a window check (one of [`EFFORT_LEVELS`]; default
    /// "low": checks are many and simple).
    pub check_effort: String,
    /// How much the AI thinks for every other decision: picking and reviewing tasks, access
    /// requests, the assistant (default "medium").
    pub decision_effort: String,
    /// Used when `ANTHROPIC_API_KEY` is not set in the environment.
    pub api_key: String,
    /// Attach a downscaled screenshot of the foreground monitor to each check.
    pub send_screenshot: bool,
    /// Consecutive off-task verdicts for the same app before it is closed and
    /// blocked. Browser tabs are blocked at the first one. Blocks do not
    /// expire; the user asks for access to lift one.
    pub strikes_to_block: u32,
    /// Minutes after which a window judged on_task is judged again; `0` uses
    /// `check_interval_secs`. Changing the task forgets every verdict.
    pub recheck_minutes: u64,
    /// Never judged, never blocked.
    pub always_allow: BTreeSet<String>,
    /// Judged by process name + title only; never screenshotted.
    pub private_apps: BTreeSet<String>,
    /// Off-task tabs are closed (Ctrl+W) instead of killing the whole browser.
    pub browsers: BTreeSet<String>,
    /// Upper limit for the temporary state an approved access request makes, in minutes
    /// (never over [`Self::max_state_minutes`]).
    pub max_grant_minutes: u32,
    /// The longest any temporary state may hold, in minutes (`ai_client::states`; 5 minutes
    /// to a week, default a day). The agent hands it to the states module.
    pub max_state_minutes: u32,
    /// Estimated US dollars per day after which focus checks stop until the next day
    /// (`0` = no limit). Planner and access-request calls are still allowed: refusing
    /// them could leave the user stuck on a task. See `usage.rs`.
    pub daily_budget_usd: f64,
    /// Temporary states ended in the Settings tab, by id. Kept here (the settings file) so the
    /// settings panels never write an agent's states file; the monitor ends these.
    pub ended_states: BTreeSet<String>,
    /// Block ids lifted in the Settings tab, for the same reason: the panel names
    /// them here and each agent drops them from its own blocks file. The panel
    /// forgets an id once no blocks file holds it any more.
    pub unblocked: BTreeSet<String>,
    /// Programs the service may update as administrator, by their winget id
    /// (`Kakao.KakaoTalk`). The user asks in the Focus app, or the service updates them once
    /// a day; the user never gets administrator rights. See `machine::system_care`.
    pub updatable_programs: BTreeSet<String>,
    /// Update [`Self::updatable_programs`] once a day without being asked.
    pub auto_update_programs: bool,
    /// This program installs only its own releases that have been on GitHub for this many
    /// hours (`system_care::self_update::UpdateWait`; at most a week; 0: at once).
    pub update_wait_hours: u32,
    /// The Windows time zone the service keeps (`Korea Standard Time`, with `_dstoff` when
    /// daylight saving is off). A standard user may change the time zone; the service puts
    /// this one back within seconds, so the life rules' hours cannot be shifted. Empty: the
    /// service writes the PC's time zone here the first time it runs.
    pub time_zone: String,
    /// Installs and uninstalls allowed to run with their windows on the user's screen, with
    /// administrator rights (`system_care::visible`): the labels of their requests. Adding
    /// one loosens the rules, so strict mode schedules it; the service takes it out once used.
    /// Kept on this device only (sync).
    pub visible_runs: BTreeSet<String>,
}

/// The longest a new window may go unjudged ([`AiFocusConfig::seconds_before_first_check`]).
pub const MAX_SECONDS_BEFORE_FIRST_CHECK: u64 = 600;

impl Default for AiFocusConfig {
    fn default() -> Self {
        let set = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        Self {
            session_active: false,
            task: String::new(),
            task_scope: String::new(),
            cheat_active: false,
            seconds_before_first_check: 10,
            check_interval_secs: 60,
            model: DEFAULT_MODEL.to_string(),
            medium_model: DEFAULT_MEDIUM_MODEL.to_string(),
            weak_model: DEFAULT_WEAK_MODEL.to_string(),
            check_effort: "low".to_string(),
            decision_effort: "medium".to_string(),
            api_key: String::new(),
            send_screenshot: true,
            strikes_to_block: 2,
            recheck_minutes: 15,
            always_allow: BTreeSet::new(),
            private_apps: set(&["keepass.exe", "1password.exe", "bitwarden.exe"]),
            browsers: set(&browser_pages::DEFAULT_BROWSER_PROCESSES),
            max_grant_minutes: 120,
            max_state_minutes: ai_client::states::DEFAULT_MAX_STATE_MINUTES,
            daily_budget_usd: 0.0,
            ended_states: BTreeSet::new(),
            unblocked: BTreeSet::new(),
            updatable_programs: BTreeSet::new(),
            update_wait_hours: 0,
            auto_update_programs: true,
            time_zone: String::new(),
            visible_runs: BTreeSet::new(),
        }
    }
}

impl AiFocusConfig {
    /// In [`Self::always_allow`], or one of [`BUILT_IN_ALWAYS_ALLOW`].
    pub fn is_always_allowed(&self, process_name: &str) -> bool {
        let name = normalize_process_name(process_name);
        BUILT_IN_ALWAYS_ALLOW.contains(&name.as_str()) || listed(&self.always_allow, process_name)
    }

    pub fn is_private(&self, process_name: &str) -> bool {
        listed(&self.private_apps, process_name)
    }

    pub fn is_browser(&self, process_name: &str) -> bool {
        listed(&self.browsers, process_name)
    }

    /// The models a window check asks in turn, cheapest first; one chosen for two steps in a row
    /// is asked once (it would only answer the same question again).
    ///
    /// From rc.94 to rc.97 Haiku alone checked, with the steps left in the task (the owner:
    /// "단계를 넣고 Haiku로만 돌려보자"); it made too many mistakes, so the three are back (the
    /// owner: "Haiku만으로 판단하게 했더니 오류가 너무 많다. 롤백하자"). The steps stay.
    pub fn check_models(&self) -> Vec<(CheckLevel, &str)> {
        let mut models: Vec<(CheckLevel, &str)> = Vec::new();
        for (level, model) in [
            (CheckLevel::Weak, &self.weak_model),
            (CheckLevel::Medium, &self.medium_model),
            (CheckLevel::Strong, &self.model),
        ] {
            let model = model.trim();
            if models.last().is_none_or(|(_, before)| *before != model) {
                models.push((level, model));
            }
        }
        models
    }

    /// The effort of window checks; an unknown value counts as "low".
    pub fn check_effort(&self) -> &str {
        known_effort(&self.check_effort).unwrap_or("low")
    }

    /// The effort of every other decision; an unknown value counts as "medium".
    pub fn decision_effort(&self) -> &str {
        known_effort(&self.decision_effort).unwrap_or("medium")
    }

    /// API key from the environment, falling back to the saved one.
    pub fn resolve_api_key(&self) -> Option<String> {
        std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
            .or_else(|| Some(self.api_key.trim().to_string()).filter(|key| !key.is_empty()))
    }
}

/// Responsibility: Share one AiFocusConfig between threads and keep it in sync with its file.
/// The store never writes the file: the agent's settings code (`machine::settings`) does, and
/// the session and task the planner sets stay in memory only.
#[derive(Clone)]
pub struct AiFocusStore {
    path: Option<PathBuf>,
    inner: Arc<RwLock<AiFocusConfig>>,
}

impl AiFocusStore {
    /// Reads `path` (defaults if missing) and never writes it.
    pub fn open_read_only(path: PathBuf) -> Result<Self, ConfigError> {
        let store = Self {
            path: Some(path),
            inner: Arc::new(RwLock::new(AiFocusConfig::default())),
        };
        // A damaged file must not stop the agent: run on defaults (which
        // block nothing extra) and pick up the file once it is readable again.
        if let Err(error) = store.reload_keeping_session() {
            tracing::warn!("cannot read AI focus settings ({error}); using defaults for now");
        }
        Ok(store)
    }

    /// Re-read the file but keep the in-memory `session_active` / `task`, which
    /// the user controls at runtime (see `open_read_only`).
    pub fn reload_keeping_session(&self) -> Result<(), ConfigError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut fresh: AiFocusConfig = if path.exists() {
            serde_json::from_str(&fs::read_to_string(path)?)?
        } else {
            AiFocusConfig::default()
        };
        let mut config = self.inner.write();
        fresh.session_active = config.session_active;
        fresh.task = std::mem::take(&mut config.task);
        fresh.task_scope = std::mem::take(&mut config.task_scope);
        fresh.cheat_active = config.cheat_active;
        *config = fresh;
        Ok(())
    }

    /// Path of the backing file, if any.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// In-memory store for tests.
    pub fn in_memory(config: AiFocusConfig) -> Self {
        Self {
            path: None,
            inner: Arc::new(RwLock::new(config)),
        }
    }

    pub fn get(&self) -> AiFocusConfig {
        self.inner.read().clone()
    }

    /// Apply `change` to the config in memory.
    pub fn update(
        &self,
        change: impl FnOnce(&mut AiFocusConfig),
    ) -> Result<AiFocusConfig, ConfigError> {
        let snapshot = {
            let mut config = self.inner.write();
            change(&mut config);
            config.clone()
        };
        Ok(snapshot)
    }
}

/// Is `process_name` in `list`? Both sides are compared in `normalize_process_name` form, so a
/// hand-edited file with "Chrome" or "firefox" still matches.
/// Programs never judged and never blocked whatever the settings say (the owner's choice):
/// Task Manager, so the user can always see what runs and end a hung program.
pub const BUILT_IN_ALWAYS_ALLOW: [&str; 1] = ["taskmgr.exe"];

fn listed(list: &BTreeSet<String>, process_name: &str) -> bool {
    let name = normalize_process_name(process_name);
    list.contains(&name)
        || list
            .iter()
            .any(|entry| normalize_process_name(entry) == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_chosen_for_two_steps_in_a_row_is_asked_once() {
        let mut config = AiFocusConfig::default();
        assert_eq!(
            config.check_models(),
            [
                (CheckLevel::Weak, DEFAULT_WEAK_MODEL),
                (CheckLevel::Medium, DEFAULT_MEDIUM_MODEL),
                (CheckLevel::Strong, DEFAULT_MODEL),
            ]
        );
        config.medium_model = DEFAULT_WEAK_MODEL.into();
        assert_eq!(
            config.check_models(),
            [
                (CheckLevel::Weak, DEFAULT_WEAK_MODEL),
                (CheckLevel::Strong, DEFAULT_MODEL),
            ]
        );
    }

    #[test]
    fn unknown_efforts_fall_back_to_the_defaults() {
        let config = AiFocusConfig {
            check_effort: "a lot".into(),
            decision_effort: "max".into(),
            ..Default::default()
        };
        assert_eq!(config.check_effort(), "low");
        assert_eq!(config.decision_effort(), "max");
    }

    #[test]
    fn task_manager_is_always_allowed() {
        let config = AiFocusConfig::default();
        assert!(config.is_always_allowed("Taskmgr.exe"));
        assert!(config.is_always_allowed("taskmgr"));
        assert!(!config.is_always_allowed("steam.exe"));
    }

    #[test]
    fn lists_match_names_in_any_spelling() {
        let mut config = AiFocusConfig::default();
        assert!(
            config.is_browser("chromium"),
            "Linux browsers are in the defaults"
        );
        config.browsers.insert("MyBrowser".into()); // hand-edited, not normalized
        assert!(config.is_browser("mybrowser"));
        assert!(!config.is_browser("code"));
    }

    #[test]
    fn read_only_store_keeps_session_across_reload_and_never_writes() {
        let directory = std::env::temp_dir().join(format!("dw_ai_cfg_{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("ai_focus.json");
        let write_interval = |seconds: u64| {
            let config = AiFocusConfig {
                check_interval_secs: seconds,
                ..AiFocusConfig::default()
            };
            fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        };
        write_interval(120);

        let agent = AiFocusStore::open_read_only(path.clone()).unwrap();
        assert_eq!(agent.get().check_interval_secs, 120);
        agent
            .update(|config| {
                config.session_active = true;
                config.task = "thesis".into();
            })
            .unwrap();
        let on_disk: AiFocusConfig =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!on_disk.session_active);

        write_interval(300);
        agent.reload_keeping_session().unwrap();
        let reloaded = agent.get();
        assert_eq!(reloaded.check_interval_secs, 300);
        assert!(reloaded.session_active);
        assert_eq!(reloaded.task, "thesis");
        fs::remove_dir_all(&directory).unwrap();
    }
}

/// `value` when it is one of [`EFFORT_LEVELS`].
fn known_effort(value: &str) -> Option<&'static str> {
    EFFORT_LEVELS
        .iter()
        .find(|level| **level == value.trim())
        .copied()
}
