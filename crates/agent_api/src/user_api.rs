//! Responsibility: Carry requests from the Focus app to the agent of its session (server and
//! client), exposing only what the user may control.
//!
//! The agent runs as SYSTEM, so the user cannot reach its settings; this API
//! exposes only what the user is meant to control: their own focus session.
//! Admin settings (lists, AI settings) are changed through the files in
//! [`machine::data_dir`], which standard users cannot write.
//!
//! Transport: TCP on `127.0.0.1:(BASE_PORT + session id)`, one JSON request
//! per connection, one JSON line back.
//!
//! | method           | params                                   | result     |
//! |------------------|------------------------------------------|------------|
//! | `status`         | `{}`                                     | [`Status`] |
//! | `start_session`  | `{ "task": "..." }` (planner inactive)   | [`Status`] |
//! | `stop_session`   | `{}` (planner inactive)                  | [`Status`] |
//! | `assign`         | `{ situation? }` (planner active)        | [`Status`] |
//! | `install_program` | `{ path, kind }` (a signed installer, run by the service) | `system_care::CareStatus` |
//! | `uninstall_program` | `{ program }` (a winget id from the service's list, uninstalled by the service) | `system_care::CareStatus` |
//! | `program_visible` | `{ "action": "install", path, kind, mode? }` or `{ "action": "uninstall", program, mode? }`. `mode` `"shown"` (default): run with its windows on this screen as administrator, once allowed: at once during setup, after the confirmations in strict mode (`system_care::visible`). `"relayed"`: hidden, the Focus app answers a copy of its windows; at once (`system_care::relay`) | `{ status: system_care::CareStatus, permission: machine::settings::PutOutcome \| null }` |
//! | `relay_answer` | `system_care::relay::RelayAnswer` (the answer to the window shown now) | `system_care::CareStatus` |
//! | `program_visible_cancel` | `{ "id": "…" }` (give up a waiting install or uninstall) | `{}` |
//! | `program_stop` | `{}` (stop the installer or uninstaller the service runs now) | `{}` |
//! | `relay_status` | `{}` | `system_care::relay::RelayState` or `null` (no relayed run going on) |
//! | `estimate_miss` | `{ todo_id, cause }` (why a to-do went over its estimate: `not_split`, `not_known`, `other`) | [`Status`] |
//! | `block_safe_mode` | `{}` ("안전 모드 끄기": shut the ways into safe mode; the agent runs as SYSTEM) | `{ blocked, outcomes }` |
//! | `waiting_add` | `{ title, notes?, check_on: "YYYY-MM-DD" }` | [`Status`] |
//! | `waiting_end` | `{ id, arrived }` (arrived: dealing with it becomes a to-do) | [`Status`] |
//! | `request_change` | `{ "request": ChangeKind, "reason": "…", "todo_id"? }` (`already_done`, `changed` and `repick` are about the offer; the first two name the offered to-do; `switch_todo` during an offer asks for another to-do) | [`Status`], `last_decision` set |
//! | `request_access` | `{ "target": GrantTarget, "duration": GrantDuration, "purpose": "…" }` (an approval lifts the target's blocks and makes the purpose a temporary state) | [`Status`], `last_access` set |
//! | `request_privacy` | `{ "target": GrantTarget, "purpose": "…" }` (an approval keeps the app or website from being looked at during the current to-do) | [`Status`] with `last_access` |
//! | `end_privacy` | `{ "id": "…" }` | [`Status`] |
//! | `end_state` | `{ "id": "…" }` (ends a temporary state now; `ai_client::states`) | [`Status`] |
//! | `propose_todo`   | `{ "todo": ProposalInput, "via": "…" }` (= `todo_change` add) | [`Status`], `last_proposal` set |
//! | `todo_change`    | `{ "change": TodoChange, "reason": "…", "via": "…" }` | [`Status`], `last_todo_change` set; approved = in force |
//! | `todo_change_schedule` | `{ "id": "…" }` (a change the AI did not approve) | [`Status`], `last_todo_change` set |
//! | `task_notes_put` | `{ "todo_id": "…", "notes": TaskNotes }` | [`Status`] |
//! | `graph_positions_put` | `{ "positions": { "<to-do id>": { "left": …, "top": … }, … } }` (boxes in the graph view; no review) | [`Status`] |
//! | `simulation_start` | `task_planner::SimulationSetup` (`{ at, situation, draft? }`) | `{ active, view, cost }` |
//! | `simulation_act` | `{ action: task_planner::SimulationAction }` (runs on its own thread) | `{ active, view, cost }` |
//! | `simulation_status` / `simulation_stop` / `simulation_end` | `{}` | `{ active, view?, cost? }` |
//! | `phone_code` | `{}` (a one-time code a phone joins with; this PC must sync) | `{ code, expires_at, server, app }` |
//! | `phone_remove` | `{ id }` (takes a phone off) | `{ ok }` |
//! | `cheat_start` | `{}` (cheat time given by charges, for what is left; no AI) | [`Status`] |
//! | `cheat_end` | `{}` (ends cheat time early) | [`Status`] |
//! | `settings_get`   | `{}`                                     | [`machine::settings::SettingsSnapshot`] |
//! | `settings_put`   | `{ "name": "ai_focus"\|"planner", "content": {…}, "via": "…" }` | [`machine::settings::PutOutcome`] (what is in force now, and one scheduled update per item) |
//! | `settings_answer` | `{ "id": "…", "approve": true\|false }` (once the question is due) | [`machine::settings::AnswerOutcome`] |
//! | `settings_withdraw` | `{ "id": "…" }`                        | `{ "ok": true }` |
//! | `timetable` | `{ "from": "YYYY-MM-DD", "to": "YYYY-MM-DD" }` | [`task_planner::TimetableEntry`] list |
//! | `settings_protect` | `{ mode, starts_at? }` ([`machine::settings::ProtectionChoice`]: administrator or password; `starts_at`: start later) | [`ProtectionView`] |
//! | `settings_protect_cancel` | `{}` (cancel a protection set to start later) | `{ ok }` |
//! | `settings_unprotect` | `{ password? }` (time over, or the password) | `{ protected: false }`; every block lifted |
//! | `settings_pause` | `{ minutes, password? }` (5 minutes to 7 days; on again by itself) | `{ protected: false }`; every block lifted |
//! | `settings_resume` | `{}` (ends a pause now) | `{ protected: true }` |
//! | `program_update` | `{ "program": "Kakao.KakaoTalk" }` (listed in `updatable_programs`) | [`system_care::CareStatus`] |
//! | `system_care_status` | `{}`                                 | [`system_care::CareStatus`] |
//! | `installed_programs_refresh` | `{}` (the service lists the programs winget can update) | [`system_care::CareStatus`] |
//! | `self_update` | `{ "action": "check"\|"install" }` (the service does it; see `system_care::self_update`) | [`system_care::self_update::UpdateStatus`] |
//! | `self_update_status` | `{}`                                 | [`system_care::self_update::UpdateStatus`] |
//!
//! The `settings_*` methods let a standard user edit the admin settings: during setup an
//! edit takes effect at once; once protected it is scheduled and takes effect only after
//! three "yes" answers two hours apart (by default); see [`machine::settings`].
//!
//!
//! `propose_todo` asks the AI to add a to-do to the planner's list; it judges
//! the proposal against the admin's life rules (see `task_planner`).
//!
//! While the task planner is active the user cannot pick a task or stop
//! freely: `start_session` / `stop_session` are refused and the Focus app uses
//! `assign` and `request_change` (which the AI reviews) instead.

use ai_client::states::{StateLogEntry, TemporaryState};
use ai_window_check::grants::{GrantDuration, GrantLogEntry, GrantTarget};
use ai_window_check::privacy::PrivacyPass;
use ai_window_check::{FocusMonitor, PassedWindow, VerdictLogEntry};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use std::time::Instant;
pub use sync::rule_key::RuleRight;
use task_planner::{
    ChangeKind, ChangeRecord, PlannerStatus, ProposalInput, ProposalRecord, TaskNotes, TaskPlanner,
    TodoChange, TodoChangeRecord, TodoListWrite,
};

/// Re-exported so clients need not depend on the rule crates.
pub use ai_window_check::grants;
pub use ai_window_check::Verdict;
pub use task_planner::{AssignmentSource, ProposalInput as TodoProposal, TodoItem};

pub const BASE_PORT: u16 = 8770;
/// Where a phone downloads the phone app (the newest release's APK).
pub const PHONE_APP_DOWNLOAD: &str = sync::phone::APP_DOWNLOAD;
/// Large enough for a whole settings file in `settings_put`.
const MAX_REQUEST: usize = 512 * 1024;
/// The list of `planner.json` that holds the to-dos that start without the AI.
const ALWAYS_ALLOWED: &str = "always_allowed";

/// TCP port of the agent of `session` (on Linux the uid): `BASE_PORT + session % 1000`.
/// `DW_PORT_BASE` moves the base (tests run several agents side by side).
pub fn port_for_session(session: u32) -> u16 {
    let base = std::env::var("DW_PORT_BASE")
        .ok()
        .and_then(|base_text| base_text.parse::<u16>().ok())
        .unwrap_or(BASE_PORT);
    base.saturating_add((session % 1000) as u16)
}

/// Responsibility: Describe one block for the Focus app.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockedItem {
    /// Process name, `process|site` for a browser tab, or
    /// `process|youtube channel: …` / `process|youtube page: …` on YouTube.
    pub key: String,
    pub reason: String,
}

/// Responsibility: Carry everything the Focus app shows; every API call returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub session_active: bool,
    pub task: String,
    pub last_check: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub check_interval_secs: u64,
    /// Newest first.
    pub verdicts: Vec<VerdictLogEntry>,
    /// Windows Haiku passed on to Sonnet or Opus, which a usage rule may settle (see
    /// `ai_window_check::PassedUp`), the most often passed on first.
    #[serde(default)]
    pub passed_up: Vec<PassedWindow>,
    pub blocked: Vec<BlockedItem>,
    /// `None` when no planner is configured for this agent.
    pub planner: Option<PlannerStatus>,
    /// Set only in the reply to `request_change`.
    pub last_decision: Option<ChangeRecord>,
    /// Temporary states in force (`ai_client::states`), soonest to end first.
    #[serde(default)]
    pub states: Vec<TemporaryState>,
    /// Recent events of the temporary states, newest first.
    #[serde(default)]
    pub state_log: Vec<StateLogEntry>,
    /// Recent access requests, newest first.
    #[serde(default)]
    pub access_log: Vec<GrantLogEntry>,
    /// Apps and websites that are not looked at during the current to-do.
    #[serde(default)]
    pub privacy: Vec<PrivacyPass>,
    /// Set only in the reply to `request_access` and `request_privacy`.
    pub last_access: Option<GrantLogEntry>,
    /// Set only in the reply to `propose_todo`.
    #[serde(default)]
    pub last_proposal: Option<ProposalRecord>,
    /// Set only in the reply to `todo_change`, `propose_todo` and `todo_change_schedule`.
    #[serde(default)]
    pub last_todo_change: Option<TodoChangeRecord>,
    /// Setup is over: settings edits are scheduled and need three confirmations.
    #[serde(default)]
    pub settings_protected: bool,
    /// How the protection may end (`None` during setup).
    #[serde(default)]
    pub settings_protection: Option<ProtectionView>,
    /// A protection set to start later (`since` is its start), during setup.
    #[serde(default)]
    pub settings_protection_scheduled: Option<ProtectionView>,
    /// Scheduled settings updates whose "is this update really right?" question is due.
    #[serde(default)]
    pub settings_questions_due: usize,
    /// Estimated cost of today's Claude calls on this PC, and the admin's daily
    /// budget for focus checks (`0` = none).
    #[serde(default)]
    pub ai_cost_today_usd: Option<f64>,
    #[serde(default)]
    pub daily_budget_usd: f64,
    /// Every app is locked: the settings are protected and the AI connection is broken.
    #[serde(default)]
    pub lockdown: Option<machine::lockdown::Lockdown>,
    /// The Claude API has given no answer since then (no network): every app closes once
    /// that lasts `machine::lockdown::offline_grace` in strict mode; the Focus app warns
    /// meanwhile.
    #[serde(default)]
    pub offline_since: Option<DateTime<Utc>>,
    /// The block the AI made last: the Focus app asks at once what to do about it.
    #[serde(default)]
    pub last_block: Option<ai_window_check::NewBlock>,
    /// Programs the enforcer closed (or could not close) lately, newest first: AI blocks and
    /// the lockdown alike, windowless background programs included.
    #[serde(default)]
    pub recent_kills: Vec<enforcer::BlockEvent>,
    /// Multi-device sync of this PC (`None`: it does not sync). See `docs/sync.md`.
    #[serde(default)]
    pub sync: Option<SyncStatus>,
    /// The login of this Windows account (sync logins; see `machine::login`).
    #[serde(default)]
    pub login: machine::login::LoginStatus,
}

/// Responsibility: Tell the Focus app how this PC's sync went.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncStatus {
    pub server_url: String,
    pub device_id: String,
    pub last_success: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// Changes the server refused (e.g. turning the protection off), with the reason.
    pub refused: Vec<String>,
    /// Other PCs on an older version (they wait for an update): "<device> (<version>)".
    pub outdated_devices: Vec<String>,
    /// The server refused this PC because another PC runs a newer version: the service
    /// installs the update by itself ([`sync::protocol::refused_as_outdated`]).
    #[serde(default)]
    pub behind: bool,
    /// Every paired device: (id, name), as the server last told.
    pub devices: Vec<(String, String)>,
    /// The account this PC logged in with; none when it was paired with a code (then it does
    /// not come back by itself after the server is set up again).
    pub account: Option<String>,
    /// Every paired device with its version and last sync, as the server last told.
    #[serde(default)]
    pub device_details: Vec<sync::protocol::DeviceSummary>,
    /// Devices the last sync asked to take off the list that the server kept: (id, why).
    #[serde(default)]
    pub not_forgotten: Vec<(String, String)>,
    /// Which devices may change what the others keep in strict mode ([`sync::rule_key`]); empty
    /// while the server knows no rule key.
    #[serde(default)]
    pub rule_rights: std::collections::BTreeMap<String, RuleRight>,
    /// The phones connected to the server ([`sync::phone`]), as this PC last got them.
    #[serde(default)]
    pub phones: Vec<sync::phone::Phone>,
}

/// Responsibility: Hold this agent's simulation (one at a time) and today's AI cost when it
/// started, to show what it cost.
struct SimulationSlot {
    simulation: Arc<task_planner::Simulation>,
    cost_at_start: f64,
}

static SIMULATION: std::sync::Mutex<Option<SimulationSlot>> = std::sync::Mutex::new(None);

/// What the Focus app gets about the simulation.
fn simulation_answer() -> Value {
    let slot = SIMULATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match slot.as_ref() {
        Some(slot) => json!({
            "active": true,
            "view": slot.simulation.view(),
            "cost": (ai_client::usage::installed_today_cost().unwrap_or(0.0) - slot.cost_at_start).max(0.0),
        }),
        None => json!({ "active": false }),
    }
}

/// The simulation does not spend past the AI daily budget (the window check stops there).
fn simulation_budget_check(api: &AgentApi) -> Result<f64, String> {
    let limit = api.monitor.store().get().daily_budget_usd;
    match ai_client::usage::installed_over_budget(limit) {
        Some((spent, limit)) => Err(format!(
            "오늘의 AI 비용(${spent:.2})이 하루 예산(${limit:.2})에 닿아서 시뮬레이션을 돌리지 않습니다"
        )),
        None => Ok(limit),
    }
}

/// How long a phone code is good for.
pub const PHONE_CODE_MINUTES: i64 = sync::phone::CODE_MINUTES;

/// Days without a sync after which the server takes a device off its list.
pub const DEVICE_PRUNE_DAYS: i64 = sync::server::PRUNE_AFTER_DAYS;

/// Read from `sync.json` and `sync_state.json` (written by the service).
pub fn sync_status(data_directory: &std::path::Path) -> Option<SyncStatus> {
    let read = |name: &str| -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(data_directory.join(name)).ok()?).ok()
    };
    let config = read("sync.json")?;
    let state = read("sync_state.json").unwrap_or(Value::Null);
    let text = |value: &Value| value.as_str().map(str::to_string);
    let removed = serde_json::from_value::<sync::phone::PhoneAccess>(
        read(sync::phone::ACCESS_DOCUMENT).unwrap_or(Value::Null),
    )
    .unwrap_or_default()
    .removed;
    Some(SyncStatus {
        // Taken off here but not yet by the server: no longer shown.
        phones: sync::phone::phones(data_directory)
            .phones
            .into_iter()
            .filter(|phone| !removed.contains(&phone.id))
            .collect(),
        rule_rights: sync::rule_key::rights(data_directory),
        device_details: serde_json::from_value(state["device_details"].clone()).unwrap_or_default(),
        not_forgotten: serde_json::from_value(state["not_forgotten"].clone()).unwrap_or_default(),
        devices: serde_json::from_value(state["devices"].clone()).unwrap_or_default(),
        account: text(&config["account"]["name"]),
        server_url: text(&config["server_url"]).unwrap_or_default(),
        device_id: text(&config["device_id"]).unwrap_or_default(),
        last_success: serde_json::from_value(state["last_success"].clone())
            .ok()
            .flatten(),
        last_error: text(&state["last_error"]),
        behind: text(&state["last_error"])
            .is_some_and(|error| sync::protocol::refused_as_outdated(&error)),
        refused: state["refused"]
            .as_array()
            .map(|refusals| {
                refusals
                    .iter()
                    .map(|refusal| {
                        format!(
                            "{} ({})",
                            refusal["name"].as_str().unwrap_or_default(),
                            refusal["reason"].as_str().unwrap_or_default()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        outdated_devices: state["outdated_devices"]
            .as_array()
            .map(|devices| {
                devices
                    .iter()
                    .map(|device| {
                        format!(
                            "{} ({})",
                            device[0].as_str().unwrap_or_default(),
                            device[1]
                                .as_str()
                                .filter(|version| !version.is_empty())
                                .unwrap_or("버전 모름")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Responsibility: Show the Focus app how the protection may end, without the password hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProtectionView {
    pub since: Option<DateTime<Utc>>,
    /// `permanent`, `until`, `administrator` or `password`.
    pub kind: String,
    /// The end of a time protection.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    /// The sync device whose administrator may turn an administrator protection off
    /// (`None`: any computer's); older Focus apps read it.
    #[serde(default)]
    pub device: Option<String>,
    /// The sync devices whose administrator may turn an administrator protection off (empty:
    /// any administrator of a PC that does not sync).
    #[serde(default)]
    pub devices: Vec<String>,
    /// When it was paused (`since` is then when it turns on again by itself); `None`: not
    /// paused.
    #[serde(default)]
    pub paused_at: Option<DateTime<Utc>>,
}

impl ProtectionView {
    pub fn of(protection: &machine::settings::Protection) -> Self {
        use machine::settings::ProtectionMode;
        let (kind, until) = match &protection.mode {
            ProtectionMode::Permanent => ("permanent", None),
            ProtectionMode::Until { until } => ("until", Some(*until)),
            ProtectionMode::Administrator { .. } => ("administrator", None),
            ProtectionMode::Password { .. } => ("password", None),
        };
        let devices = protection.mode.administrator_devices();
        Self {
            since: protection.protected_since,
            kind: kind.to_string(),
            until,
            device: devices.first().cloned(),
            devices,
            paused_at: protection.paused_at,
        }
    }
}

/// Responsibility: Hold what the agent exposes (focus monitor, optional planner) and tell
/// whether the planner restricts a request.
pub struct AgentApi {
    pub monitor: Arc<FocusMonitor>,
    /// The enforcer of this session, for its log of terminated programs (`None` in tests).
    pub enforcer: Option<Arc<enforcer::Enforcer>>,
    pub planner: Option<Arc<TaskPlanner>>,
}

impl AgentApi {
    fn planner_active(&self) -> bool {
        self.planner
            .as_ref()
            .is_some_and(|planner| planner.is_active())
    }
}

/// Withdraw the scheduled permissions of the visible runs `labels`, which will not run: their
/// confirmation questions would be asked for nothing.
fn withdraw_permissions(data_directory: &std::path::Path, labels: &[String]) -> Result<(), String> {
    if labels.is_empty() {
        return Ok(());
    }
    machine::settings::withdraw_unwanted_additions(
        data_directory,
        Utc::now(),
        ai_window_check::SETTINGS_FILE.name,
        &[system_care::visible::FIELD],
        &|item| !labels.iter().any(|label| item == &json!(label)),
    )
    .map(|_| ())
}

/// Would a usage rule that allows this window save the larger models' checks? One they found off
/// task too goes to them in any case.
pub fn a_rule_saves(window: &PassedWindow) -> bool {
    window.verdict != ai_window_check::Verdict::OffTask
}

fn status(api: &AgentApi) -> Status {
    let monitor = &api.monitor;
    let access_log = monitor.access_log().get();
    let config = monitor.store().get();
    let now = Utc::now();
    let mut states = ai_client::states::active(now);
    states.sort_by_key(|state| state.until);
    let state_log = ai_client::states::installed()
        .map(|book| book.get().log.into_iter().rev().take(10).collect())
        .unwrap_or_default();
    let state = monitor.state();
    let blocked = state
        .blocked_processes
        .iter()
        .chain(state.blocked_tabs.iter())
        .map(|(key, block)| BlockedItem {
            key: key.clone(),
            reason: block.reason.clone(),
        })
        .collect();
    let passed_up = monitor.passed_up(now);
    Status {
        session_active: config.session_active,
        task: config.task.clone(),
        last_check: state.last_check,
        last_error: state.last_error.clone(),
        check_interval_secs: config.check_interval_secs,
        verdicts: state.verdicts.iter().rev().take(30).cloned().collect(),
        blocked,
        planner: api.planner.as_ref().map(|planner| {
            let status = planner.status();
            PlannerStatus {
                always_allowed_scheduled: scheduled_to_be_always_allowed(&machine::data_dir()),
                // Windows a rule may settle are a reason to reflect too.
                reflection_due: status.reflection_due.or_else(|| {
                    passed_up
                        .iter()
                        .any(a_rule_saves)
                        .then(|| planner.reminder_due(now))
                        .flatten()
                }),
                ..status
            }
        }),
        passed_up,
        last_decision: None,
        states,
        state_log,
        access_log: access_log.log.into_iter().rev().take(10).collect(),
        privacy: monitor.privacy_in_force(&config, now),
        last_access: None,
        last_proposal: None,
        last_todo_change: None,
        settings_protected: machine::settings::is_protected(&machine::data_dir()),
        settings_protection: machine::settings::protection(&machine::data_dir())
            .map(|protection| ProtectionView::of(&protection)),
        settings_protection_scheduled:
            machine::settings::scheduled_protection(&machine::data_dir())
                .map(|protection| ProtectionView::of(&protection)),
        settings_questions_due: machine::settings::questions_due(&machine::data_dir(), Utc::now()),
        ai_cost_today_usd: monitor.usage().map(|usage| usage.today_cost()),
        daily_budget_usd: config.daily_budget_usd,
        lockdown: lockdown_now(api.planner.as_deref()),
        offline_since: ai_client::connection::unreachable().map(|unreachable| unreachable.since),
        last_block: state.last_block.clone(),
        recent_kills: api
            .enforcer
            .as_ref()
            .map(|enforcer| enforcer.recent_blocks(30))
            .unwrap_or_default(),
        sync: sync_status(&machine::data_dir()),
        login: machine::login::status(&machine::data_dir()),
    }
}

/// The lockdown in force now (see [`machine::lockdown`]): a broken AI connection, no network
/// for a few minutes, a sync login not made yet, a paused task, a task whose time is up, or
/// to-dos with none assigned. During cheat time only the first two can lock: nothing covers
/// the screen, and with no AI check running, no network is no reason to lock either.
pub fn lockdown_now(planner: Option<&TaskPlanner>) -> Option<machine::lockdown::Lockdown> {
    let unreachable = ai_client::connection::unreachable();
    // Cheat time, or outside the strict hours: nothing is locked for the task.
    let cheating = planner.is_some_and(|planner| planner.resting(Utc::now()));
    machine::lockdown::lockdown(
        machine::settings::is_protected(&machine::data_dir()),
        &ai_client::connection::current().0,
        unreachable
            .as_ref()
            .filter(|_| !cheating)
            .map(|unreachable| (Utc::now() - unreachable.since, unreachable.detail.as_str())),
        planner.and_then(|planner| {
            if machine::login::required(&machine::data_dir()) {
                Some(machine::lockdown::TaskLock::LoginRequired)
            } else if cheating {
                None
            } else if planner.paused() {
                Some(machine::lockdown::TaskLock::Paused)
            } else if planner.report_due(chrono::Utc::now()) {
                Some(machine::lockdown::TaskLock::ReportDue)
            } else {
                planner
                    .waiting_for_task()
                    .then_some(machine::lockdown::TaskLock::WaitingForTask)
            }
        }),
    )
}

/// Apply what the user wrote for the rules the reflection pointed at: rule texts and usage
/// rules through the settings like any edit (in strict mode a looser one is a scheduled
/// update), a to-do edit as a to-do change (reviewed as the owner set it). Returns the ids of
/// the ones that went through, and one line for each on the screen.
fn apply_reflection(
    planner: &TaskPlanner,
    data_directory: &std::path::Path,
    written: &[task_planner::reflection::WrittenRule],
) -> Result<(Vec<String>, Vec<String>), String> {
    use machine::setting_edits::Edit;
    use task_planner::reflection::{instruction_in_force, rewritten, ProposalKind};
    const CHANGED_SINCE: &str = "그 사이에 규칙이 바뀌어 적용하지 못함";
    let proposals = planner
        .status()
        .reflection_proposals
        .ok_or("돌아보기에서 찾은 규칙이 없습니다. 먼저 고칠 규칙을 찾으세요")?
        .proposals;
    let config = planner.config_store().get();
    // The texts as they become; several of the written rules may be in one text.
    let mut texts: std::collections::BTreeMap<Vec<String>, String> = Default::default();
    let mut edits: Vec<Edit> = Vec::new();
    let mut mended: Vec<String> = Vec::new();
    // Each rule's line, and the edit path it waits on (to tell applied from scheduled).
    let mut lines: Vec<(String, Option<Vec<String>>)> = Vec::new();
    let now = Utc::now();
    let path = |keys: &[&str]| keys.iter().map(|key| key.to_string()).collect::<Vec<_>>();
    for (index, rule) in written.iter().enumerate() {
        let Some(proposal) = proposals.iter().find(|proposal| proposal.id == rule.id) else {
            continue;
        };
        let text = rule.text.trim();
        let when = rule.when.trim();
        let missing = match proposal.kind {
            ProposalKind::UsageRule => text.is_empty() || when.is_empty(),
            ProposalKind::TodoEdit => {
                text.is_empty() && rule.estimate_minutes == 0 && rule.priority == 0
            }
            _ => text.is_empty(),
        };
        if missing {
            return Err(format!("\"{}\"에 적은 글이 없습니다", proposal.title));
        }
        let text_path = match proposal.kind {
            ProposalKind::LifeRules => path(&["life_rules"]),
            ProposalKind::AppointmentRules => path(&["appointment_rules"]),
            ProposalKind::Instruction => path(&["instructions", &proposal.which]),
            ProposalKind::UsageRule => {
                let edited = !proposal.which.is_empty();
                if edited
                    && !config
                        .usage_rules
                        .iter()
                        .any(|usage_rule| usage_rule.id == proposal.which)
                {
                    lines.push((format!("{}: {CHANGED_SINCE}", proposal.title), None));
                    continue;
                }
                let rule_id = if edited {
                    proposal.which.clone()
                } else {
                    format!("u{}{index}", now.timestamp_millis())
                };
                edits.push(Edit::PutListItem {
                    path: path(&["usage_rules"]),
                    id: rule_id.clone(),
                    item: Some(json!({ "id": rule_id, "when": when, "rule": text })),
                });
                mended.push(proposal.id.clone());
                lines.push((proposal.title.clone(), Some(path(&["usage_rules"]))));
                continue;
            }
            ProposalKind::TodoEdit => {
                let change = TodoChange::Edit {
                    todo_id: proposal.todo_id.clone(),
                    todo: ProposalInput {
                        constraints: text.to_string(),
                        estimate_minutes: (rule.estimate_minutes > 0)
                            .then_some(rule.estimate_minutes),
                        priority: (rule.priority > 0).then_some(rule.priority),
                        ..Default::default()
                    },
                };
                let line = match run_todo_change(
                    planner,
                    data_directory,
                    change,
                    &format!("돌아보기: {}", proposal.why),
                    "reflection",
                ) {
                    Ok(record) if record.approved => {
                        mended.push(proposal.id.clone());
                        format!("{}: 적용됨", proposal.title)
                    }
                    Ok(record) => {
                        format!("{}: 받아들여지지 않음 ({})", proposal.title, record.reply)
                    }
                    Err(error) => format!("{}: 적용하지 못함 ({error})", proposal.title),
                };
                lines.push((line, None));
                continue;
            }
        };
        let before = match texts.get(&text_path) {
            Some(changed) => changed.clone(),
            None => match proposal.kind {
                ProposalKind::LifeRules => config.life_rules.clone(),
                ProposalKind::AppointmentRules => config.appointment_rules.clone(),
                _ => {
                    instruction_in_force(&config.instructions, &proposal.which).unwrap_or_default()
                }
            },
        };
        match rewritten(&before, &proposal.current, text) {
            Some(after) => {
                texts.insert(text_path.clone(), after);
                mended.push(proposal.id.clone());
                lines.push((proposal.title.clone(), Some(text_path)));
            }
            None => lines.push((format!("{}: {CHANGED_SINCE}", proposal.title), None)),
        }
    }
    edits.extend(texts.into_iter().map(|(path, text)| Edit::Set {
        path,
        value: json!(text),
    }));
    // The scheduled edits as described ("instructions.pick = …"), by their paths.
    let scheduled: Vec<String> = if edits.is_empty() {
        Vec::new()
    } else {
        let outcome = machine::settings::put_separately(
            data_directory,
            now,
            task_planner::SETTINGS_FILE.name,
            &edits,
            "reflection",
            "돌아보기에서 고쳐 쓴 규칙",
        )?;
        planner
            .config_store()
            .reload()
            .map_err(|error| error.to_string())?;
        outcome
            .scheduled
            .into_iter()
            .flat_map(|update| update.edits)
            .collect()
    };
    let lines = lines
        .into_iter()
        .map(|(line, waits_on)| match waits_on {
            None => line,
            Some(path)
                if scheduled
                    .iter()
                    .any(|described| described.starts_with(&path.join("."))) =>
            {
                format!("{line}: 예약됨 (확인 질문에 답하면 적용됩니다)")
            }
            Some(_) => format!("{line}: 적용됨"),
        })
        .collect();
    Ok((mended, lines))
}

/// A to-do change as the To-do tab sends it, reviewed as the protection says, and put in force
/// when approved (also for the reflection's to-do edits).
fn run_todo_change(
    planner: &TaskPlanner,
    data_directory: &std::path::Path,
    change: TodoChange,
    reason: &str,
    via: &str,
) -> Result<task_planner::TodoChangeRecord, String> {
    // In the setup stage anyone may change anything at once, so editing and removing
    // a to-do needs no AI there (the owner's request).
    let mut record = if machine::settings::is_protected(data_directory) {
        planner.review_todo_change(Utc::now(), change, reason, via)
    } else {
        planner.todo_change_without_review(Utc::now(), change, reason, via)
    }
    .map_err(|error| error.to_string())?;
    if record.approved {
        // Approved (by the AI, or in the setup stage): in force at once.
        // Skipping one day of a repeating appointment writes nothing to the list.
        let writes = planner.writes_for(&record);
        if !writes.is_empty() {
            machine::settings::apply_now(
                data_directory,
                task_planner::SETTINGS_FILE.name,
                &todo_list_edits(&writes),
            )?;
            planner
                .config_store()
                .reload()
                .map_err(|error| error.to_string())?;
        }
        // An edited appointment that runs now starts again on its new times.
        if let TodoChange::EditAppointment { appointment_id, .. } = &record.change {
            planner
                .appointment_edited(Utc::now(), appointment_id)
                .map_err(|error| error.to_string())?;
        }
        // The steps go with their parts; the current task may go on as a new to-do.
        planner
            .split_applied(Utc::now(), &record)
            .map_err(|error| error.to_string())?;
        record.overlaps_scheduled = overlapped_scheduled_appointments(data_directory, &record);
        // Under another title it is other work: "언제나 허용" was for the old one.
        if let (TodoChange::Edit { todo_id, .. }, Some(before), Some(after)) =
            (&record.change, &record.before, &record.after)
        {
            if before.title != after.title && machine::settings::is_protected(data_directory) {
                set_always_allowed(planner, data_directory, todo_id, false, via)?;
            }
        }
    }
    Ok(record)
}

/// The to-dos that a scheduled update would make always allowed.
fn scheduled_to_be_always_allowed(
    data_directory: &std::path::Path,
) -> std::collections::BTreeSet<String> {
    machine::settings::scheduled_additions(
        data_directory,
        task_planner::SETTINGS_FILE.name,
        &[ALWAYS_ALLOWED],
    )
    .iter()
    .filter_map(|todo_id| todo_id.as_str().map(str::to_string))
    .collect()
}

/// Let `todo_id` start without the AI from now on, or no longer. In strict mode allowing it is
/// scheduled and confirmed like a setting; taking it back works at once, a scheduled update
/// included.
fn set_always_allowed(
    planner: &TaskPlanner,
    data_directory: &std::path::Path,
    todo_id: &str,
    allowed: bool,
    via: &str,
) -> Result<(), String> {
    let path = vec![ALWAYS_ALLOWED.to_string()];
    let items = vec![json!(todo_id)];
    let edit = if allowed {
        let status = planner.status();
        let todo = status
            .open_todos
            .iter()
            .find(|todo| todo.id == todo_id && !todo.group)
            .ok_or("목록에 없는 할 일이거나 묶음입니다")?;
        if status.always_allowed.contains(todo_id) {
            return Ok(());
        }
        if scheduled_to_be_always_allowed(data_directory).contains(todo_id) {
            return Err(format!("\"{}\"은(는) 이미 예약되어 있습니다", todo.title));
        }
        machine::setting_edits::Edit::AddItems { path, items }
    } else {
        machine::settings::withdraw_unwanted_additions(
            data_directory,
            Utc::now(),
            task_planner::SETTINGS_FILE.name,
            &[ALWAYS_ALLOWED],
            &|item| item.as_str() != Some(todo_id),
        )?;
        machine::setting_edits::Edit::RemoveItems { path, items }
    };
    machine::settings::put_separately(
        data_directory,
        Utc::now(),
        task_planner::SETTINGS_FILE.name,
        &[edit],
        via,
        "",
    )?;
    planner
        .config_store()
        .reload()
        .map_err(|error| error.to_string())
}

/// The appointment the scheduled update `update_id` puts on the list, if it does.
fn scheduled_appointment(
    data_directory: &std::path::Path,
    update_id: &str,
) -> Option<task_planner::Appointment> {
    appointment_put_by(machine::settings::scheduled_update(
        data_directory,
        update_id,
    )?)
}

/// The titles of the scheduled appointments, not on the list yet, at whose time `record` adds
/// or moves one. It is no reason to refuse it: the scheduled one is not settled.
fn overlapped_scheduled_appointments(
    data_directory: &std::path::Path,
    record: &task_planner::TodoChangeRecord,
) -> Vec<String> {
    let (TodoChange::AddAppointment { .. } | TodoChange::EditAppointment { .. }, Some(appointment)) =
        (&record.change, &record.appointment)
    else {
        return Vec::new();
    };
    machine::settings::scheduled_updates(data_directory)
        .into_iter()
        .filter_map(appointment_put_by)
        .filter(|scheduled| {
            // Its own scheduled edit is the same appointment; one that is over never comes.
            scheduled.id != appointment.id
                && (scheduled.repeats() || scheduled.end > Utc::now())
                && scheduled.overlaps(appointment)
        })
        .map(|scheduled| scheduled.title)
        .collect()
}

/// The appointment `update` puts on the list, if it does.
fn appointment_put_by(update: machine::settings::Reservation) -> Option<task_planner::Appointment> {
    update.edits.into_iter().find_map(|edit| match edit {
        machine::setting_edits::Edit::PutListItem {
            path,
            item: Some(item),
            ..
        } if path == ["appointments"] => serde_json::from_value(item).ok(),
        _ => None,
    })
}

/// An error when `appointment` cannot be put on the list now that the user says yes to it. One
/// that can never be is withdrawn; one that overlaps another waits until the user has moved
/// either.
fn refuse_a_hindered_appointment(
    planner: &TaskPlanner,
    data_directory: &std::path::Path,
    update_id: &str,
    appointment: &task_planner::Appointment,
) -> Result<(), String> {
    use task_planner::AppointmentHindrance;
    let title = &appointment.title;
    let refusal = match planner.appointment_hindrance(Utc::now(), update_id, appointment) {
        None => return Ok(()),
        Some(AppointmentHindrance::Overlaps(overlapped)) => {
            return Err(format!(
                "\"{title}\" 약속이 \"{overlapped}\" 약속과 시간이 겹쳐서 적용하지 않았습니다. \
                 겹치는 약속을 고치거나 지운 뒤 다시 답하세요"
            ))
        }
        Some(AppointmentHindrance::Over) => {
            format!("\"{title}\" 약속의 시간이 이미 지나서 적용하지 않고 예약을 거두었습니다")
        }
        Some(AppointmentHindrance::Gone) => format!(
            "\"{title}\" 약속이 그 사이에 목록에서 지워져서 고치지 않고 예약을 거두었습니다"
        ),
    };
    machine::settings::withdraw(data_directory, Utc::now(), update_id)?;
    tracing::info!("settings update {update_id} withdrawn: {refusal}");
    Err(refusal)
}

/// Put `writes` into `planner.json` at once (they come from the user's own decisions, like a
/// to-do from the waiting list) and reload it.
fn apply_list_writes(
    data_directory: &std::path::Path,
    planner: &task_planner::TaskPlanner,
    writes: &[TodoListWrite],
) -> Result<(), String> {
    if writes.is_empty() {
        return Ok(());
    }
    machine::settings::apply_now(
        data_directory,
        task_planner::SETTINGS_FILE.name,
        &todo_list_edits(writes),
    )?;
    planner
        .config_store()
        .reload()
        .map_err(|error| error.to_string())
}

/// The settings edits that write `writes` to `planner.json`.
fn todo_list_edits(writes: &[TodoListWrite]) -> Vec<machine::setting_edits::Edit> {
    task_planner::list_write_edits(writes)
}

/// Handle one request.
pub fn dispatch(api: &AgentApi, method: &str, params: &Value) -> Result<Value, String> {
    const PLANNER_ON: &str =
        "플래너가 켜져 있습니다. 할 일 받기나 변경 요청(이유 필요)을 쓰세요 (assign / request_change)";
    let mut last_decision = None;
    let mut last_access = None;
    let mut last_proposal = None;
    let mut last_todo_change = None;
    let data_directory = machine::data_dir();
    match method {
        "settings_get" => {
            let snapshot = machine::settings::snapshot(&data_directory)?;
            return serde_json::to_value(snapshot).map_err(|error| error.to_string());
        }
        "settings_put" => {
            let name = params["name"].as_str().ok_or("params.name required")?;
            let via = params["via"].as_str().unwrap_or("settings tab");
            // While a broken AI connection locks every app, fixing the key works at once.
            let fix_now = lockdown_now(api.planner.as_deref())
                .map(|lockdown| lockdown.fix_now)
                .unwrap_or_default();
            // A new model is put in force (or scheduled) only once the API knows it.
            if name == ai_window_check::SETTINGS_FILE.name {
                let in_force = api.monitor.store().get();
                let edited: ai_window_check::AiFocusConfig =
                    serde_json::from_value(params["content"].clone()).unwrap_or_default();
                let key = edited
                    .resolve_api_key()
                    .or_else(|| in_force.resolve_api_key());
                for (field, now_used) in [
                    ("model", &in_force.model),
                    ("medium_model", &in_force.medium_model),
                    ("weak_model", &in_force.weak_model),
                ] {
                    if let Some(model) = params["content"][field].as_str() {
                        if model.trim() != now_used {
                            machine::model_catalog::check(key.clone(), model)?;
                        }
                    }
                }
            }
            let outcome = machine::settings::put(
                &data_directory,
                Utc::now(),
                name,
                &params["content"],
                via,
                &fix_now,
            )?;
            if !outcome.applied.is_empty() {
                tracing::info!(
                    "settings '{name}' via {via}: in force now: {}",
                    outcome.applied.join("; ")
                );
            }
            for scheduled in &outcome.scheduled {
                tracing::info!(
                    "settings '{name}' via {via}: update {} scheduled ({}); first question at {}",
                    scheduled.id,
                    scheduled.edits.join("; "),
                    scheduled.first_question_at
                );
            }
            return serde_json::to_value(outcome).map_err(|error| error.to_string());
        }
        "settings_answer" => {
            let id = params["id"].as_str().ok_or("params.id required")?;
            let approve = params["approve"]
                .as_bool()
                .ok_or("params.approve (true or false) required")?;
            let appointment = scheduled_appointment(&data_directory, id);
            if let (true, Some(planner), Some(appointment)) =
                (approve, api.planner.as_ref(), &appointment)
            {
                refuse_a_hindered_appointment(planner, &data_directory, id, appointment)?;
            }
            let outcome = machine::settings::answer(&data_directory, Utc::now(), id, approve)?;
            tracing::info!("settings update {id}: answered {approve}: {outcome:?}");
            if let (machine::settings::AnswerOutcome::Applied, Some(planner), Some(appointment)) =
                (&outcome, api.planner.as_ref(), &appointment)
            {
                planner
                    .config_store()
                    .reload()
                    .map_err(|error| error.to_string())?;
                // One that runs now starts (again) on its times.
                planner
                    .appointment_edited(Utc::now(), &appointment.id)
                    .map_err(|error| error.to_string())?;
            }
            return serde_json::to_value(outcome).map_err(|error| error.to_string());
        }
        "settings_withdraw" => {
            let id = params["id"].as_str().ok_or("params.id required")?;
            machine::settings::withdraw(&data_directory, Utc::now(), id)?;
            tracing::info!("settings update {id} withdrawn");
            return Ok(json!({ "ok": true }));
        }
        "program_update" => {
            let program = params["program"]
                .as_str()
                .ok_or("params.program required")?;
            let config = api.monitor.store().get();
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            let request =
                system_care::request_update(&data_directory, &config, program, &user, Utc::now())?;
            tracing::info!("update of {} requested by {user}", request.program);
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        // Install from an installer file the user chose (signed files only, fixed silent
        // arguments; see `system_care::installer`). No AI decides (the owner's choice).
        "install_program" => {
            let path = params["path"]
                .as_str()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or("params.path required")?;
            let kind: system_care::installer::InstallerKind =
                serde_json::from_value(params["kind"].clone())
                    .map_err(|error| format!("params.kind: {error}"))?;
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            let request = system_care::installer::request_install(
                &data_directory,
                std::path::Path::new(path),
                kind,
                &user,
                Utc::now(),
                &system_care::installer::check_signature,
            )?;
            tracing::info!(
                "install of {} ({}) requested by {user}",
                request.file_name,
                request.publisher
            );
            let config = api.monitor.store().get();
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        // A stricter change, so anyone may make it, in strict mode too. Opening safe mode again
        // needs the administrator's approval (`digital-wellbeing-service safe-mode-open`).
        "block_safe_mode" => {
            let outcomes = machine::safe_mode::block();
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            tracing::info!(
                "the ways into safe mode were shut by {user}: {}",
                machine::safe_mode::outcome_lines(&outcomes).join(" | ")
            );
            return Ok(json!({
                "blocked": machine::safe_mode::runs_in_safe_mode(),
                "outcomes": outcomes,
            }));
        }
        // An install or uninstall with its windows on the user's screen: a looser change, so
        // in strict mode its permission is scheduled like any other (`system_care::visible`).
        // Stop the installer or uninstaller the service runs now (`system_care::stop`).
        "program_stop" => {
            system_care::stop::request(&data_directory)?;
            return Ok(json!({}));
        }
        // Give up an install or uninstall that waits for its turn or its permission.
        "program_visible_cancel" => {
            let id = params["id"].as_str().ok_or("params.id required")?;
            let (_, request) = system_care::visible::pending(&data_directory)
                .into_iter()
                .find(|(_, request)| request.id == id)
                .ok_or("이미 시작했거나 없는 요청입니다")?;
            system_care::visible::cancel(&data_directory, &request);
            withdraw_permissions(&data_directory, std::slice::from_ref(&request.label))?;
            tracing::info!("visible run given up: {}", request.label);
            return Ok(json!({}));
        }
        "program_visible" => {
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            let now = Utc::now();
            let mode: system_care::visible::VisibleMode = if params["mode"].is_null() {
                system_care::visible::VisibleMode::Shown
            } else {
                serde_json::from_value(params["mode"].clone())
                    .map_err(|error| format!("params.mode: {error}"))?
            };
            let waited: Vec<String> = system_care::visible::pending(&data_directory)
                .into_iter()
                .map(|(_, request)| request.label)
                .collect();
            let request = match params["action"].as_str() {
                Some("install") => {
                    let path = params["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|path| !path.is_empty())
                        .ok_or("params.path required")?;
                    let kind: system_care::installer::InstallerKind =
                        serde_json::from_value(params["kind"].clone())
                            .map_err(|error| format!("params.kind: {error}"))?;
                    system_care::visible::request_install(
                        &data_directory,
                        std::path::Path::new(path),
                        kind,
                        mode,
                        &user,
                        now,
                        &system_care::installer::check_signature,
                    )?
                }
                Some("uninstall") => system_care::visible::request_uninstall(
                    &data_directory,
                    params["program"]
                        .as_str()
                        .ok_or("params.program required")?,
                    mode,
                    &user,
                    now,
                )?,
                _ => return Err("params.action is \"install\" or \"uninstall\"".into()),
            };
            // The request may have taken the place of one that waited for its permission.
            let still_waiting = system_care::visible::pending(&data_directory);
            let replaced: Vec<String> = waited
                .into_iter()
                .filter(|label| {
                    !still_waiting
                        .iter()
                        .any(|(_, request)| &request.label == label)
                })
                .collect();
            withdraw_permissions(&data_directory, &replaced)?;
            // Relayed: the user never gets the program's windows, so nothing to allow.
            if mode == system_care::visible::VisibleMode::Relayed {
                tracing::info!("relayed run requested by {user}: {}", request.label);
                let config = api.monitor.store().get();
                return Ok(json!({
                    "status": system_care::status(&data_directory, &config),
                    "permission": null,
                }));
            }
            let permission = machine::settings::put_separately(
                &data_directory,
                now,
                ai_window_check::SETTINGS_FILE.name,
                &[machine::setting_edits::Edit::AddItems {
                    path: vec![system_care::visible::FIELD.into()],
                    items: vec![json!(request.label)],
                }],
                "Focus 앱",
                &request.label,
            )
            .inspect_err(|_| system_care::visible::cancel(&data_directory, &request))?;
            tracing::info!(
                "visible run requested by {user}: {} ({})",
                request.label,
                if permission.scheduled.is_empty() {
                    "allowed"
                } else {
                    "scheduled"
                }
            );
            let config = api.monitor.store().get();
            return Ok(json!({
                "status": system_care::status(&data_directory, &config),
                "permission": permission,
            }));
        }
        // The relayed run going on, for the Focus app's relay window (asked every second).
        "relay_status" => {
            return serde_json::to_value(system_care::relay::read_state(&data_directory))
                .map_err(|error| error.to_string());
        }
        // The user's answer to the window a relayed run shows now (`system_care::relay`).
        "relay_answer" => {
            let answer: system_care::relay::RelayAnswer =
                serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
            system_care::relay::send_answer(&data_directory, &answer)?;
            let config = api.monitor.store().get();
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        "uninstall_program" => {
            let program = params["program"]
                .as_str()
                .ok_or("params.program required")?;
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            let request = system_care::uninstall::request_uninstall(
                &data_directory,
                program,
                &user,
                Utc::now(),
            )?;
            tracing::info!(
                "uninstall of {} ({}) requested by {user}",
                request.program,
                request.name
            );
            let config = api.monitor.store().get();
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        "self_update" => {
            let kind = match params["action"].as_str() {
                Some("check") => system_care::self_update::RequestKind::Check,
                Some("install") => system_care::self_update::RequestKind::Install,
                _ => return Err("params.action is \"check\" or \"install\"".into()),
            };
            let user = machine::session::session_user(machine::session::current_session_id())
                .unwrap_or_default();
            system_care::self_update::request(&data_directory, kind, &user, Utc::now())?;
            tracing::info!("self-update {kind:?} requested by {user}");
            return serde_json::to_value(system_care::self_update::status(&data_directory))
                .map_err(|error| error.to_string());
        }
        "self_update_status" => {
            return serde_json::to_value(system_care::self_update::status(&data_directory))
                .map_err(|error| error.to_string());
        }
        "installed_programs_refresh" => {
            system_care::request_installed_list(&data_directory)?;
            let config = api.monitor.store().get();
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        "system_care_status" => {
            let config = api.monitor.store().get();
            return serde_json::to_value(system_care::status(&data_directory, &config))
                .map_err(|error| error.to_string());
        }
        "settings_protect" => {
            // Administrator or password: the other ways can no longer be chosen.
            let choice: machine::settings::ProtectionChoice = match params.get("mode") {
                Some(mode) => serde_json::from_value(mode.clone())
                    .map_err(|error| format!("params.mode: {error}"))?,
                None => return Err("params.mode required (administrator or password)".into()),
            };
            let starts_at = match params.get("starts_at") {
                Some(Value::Null) | None => None,
                Some(start) => Some(
                    serde_json::from_value::<chrono::DateTime<Utc>>(start.clone())
                        .map_err(|error| format!("params.starts_at: {error}"))?,
                ),
            };
            let protection =
                machine::settings::protect_from(&data_directory, Utc::now(), choice, starts_at)?;
            tracing::info!(
                "settings protected from {:?} ({:?})",
                protection.protected_since,
                ProtectionView::of(&protection).kind
            );
            return serde_json::to_value(ProtectionView::of(&protection))
                .map_err(|error| error.to_string());
        }
        // A protection set to start later is cancelled before its time (setup stage).
        "settings_protect_cancel" => {
            machine::settings::cancel_scheduled_protection(&data_directory, Utc::now())?;
            tracing::info!("the strict mode set to start later was cancelled");
            return Ok(json!({ "ok": true }));
        }
        // A time protection whose time is over, or a password protection with its password.
        // An administrator protection ends only through `settings-unlock` run as administrator.
        "protection_admin_remove" => {
            let device = params["device"].as_str().ok_or("params.device required")?;
            machine::settings::remove_administrator_device(&data_directory, device)?;
            tracing::info!("strict mode: {device} may no longer end it");
            return Ok(json!({ "ok": true }));
        }
        "protection_admin_add" => {
            let device = params["device"].as_str().ok_or("params.device required")?;
            let scheduled = machine::settings::schedule_administrator_device(
                &data_directory,
                Utc::now(),
                device,
                "settings tab",
            )?;
            tracing::info!("strict mode: adding {device} is scheduled");
            return serde_json::to_value(scheduled).map_err(|error| error.to_string());
        }
        // Pause strict mode for `minutes`, with its password (an administrator protection is
        // paused through `settings-unlock --pause` run as administrator); it turns on again by
        // itself. Like turning it off, every block is lifted.
        "settings_pause" => {
            let minutes = params["minutes"]
                .as_i64()
                .ok_or("params.minutes required")?;
            let unlock = match params["password"].as_str() {
                Some(password) => machine::settings::Unlock::Password(password),
                None => machine::settings::Unlock::Press,
            };
            if let Err(error) =
                machine::settings::pause(&data_directory, Utc::now(), unlock, minutes)
            {
                // Slows down guessing a password.
                std::thread::sleep(Duration::from_secs(1));
                return Err(error);
            }
            api.monitor.lift_all_blocks();
            tracing::warn!("strict mode paused for {minutes} minutes; every block lifted");
            return Ok(json!({ "protected": false }));
        }
        // End a pause now (a stricter change: nothing to unlock).
        "settings_resume" => {
            machine::settings::resume(&data_directory, Utc::now())?;
            tracing::info!("strict mode resumed");
            return Ok(json!({ "protected": true }));
        }
        "settings_unprotect" => {
            let unlock = match params["password"].as_str() {
                Some(password) => machine::settings::Unlock::Password(password),
                None => machine::settings::Unlock::Press,
            };
            if let Err(error) = machine::settings::unprotect(&data_directory, Utc::now(), unlock) {
                // Slows down guessing a password.
                std::thread::sleep(Duration::from_secs(1));
                return Err(error);
            }
            api.monitor.lift_all_blocks();
            tracing::warn!("settings protection turned off; every block lifted");
            return Ok(json!({ "protected": false }));
        }
        _ => {}
    }
    match method {
        "status" => {}
        // What the user did between two local dates (inclusive): `{ "from": "YYYY-MM-DD",
        // "to": "YYYY-MM-DD" }`.
        "timetable" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let date = |key: &str| -> Result<chrono::NaiveDate, String> {
                params[key]
                    .as_str()
                    .and_then(|text| text.parse().ok())
                    .ok_or(format!("params.{key}: a date like 2026-11-03"))
            };
            let (from, to) = (date("from")?, date("to")?);
            if to < from || (to - from).num_days() > 366 {
                return Err("the period is one day to a year".into());
            }
            let start_of = |day: chrono::NaiveDate| {
                day.and_hms_opt(0, 0, 0)
                    .and_then(|midnight| midnight.and_local_timezone(chrono::Local).earliest())
                    .map(|midnight| midnight.with_timezone(&Utc))
                    .ok_or("a day without a midnight")
            };
            let entries = planner.timetable(
                start_of(from)?,
                start_of(to + chrono::Duration::days(1))?,
                Utc::now(),
            );
            return serde_json::to_value(entries).map_err(|error| error.to_string());
        }
        // Cheap, for the Focus app to ask several times a second and show its check window
        // the moment a block is made.
        "last_block" => return Ok(json!(api.monitor.state().last_block)),
        "start_session" => {
            if api.planner_active() {
                return Err(PLANNER_ON.into());
            }
            let task = params
                .get("task")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|task_text| !task_text.is_empty())
                .ok_or("params.task required")?
                .to_string();
            api.monitor
                .store()
                .update(|config| {
                    config.task = task;
                    config.session_active = true;
                })
                .map_err(|error| error.to_string())?;
        }
        "stop_session" => {
            if api.planner_active() {
                return Err(PLANNER_ON.into());
            }
            api.monitor
                .store()
                .update(|config| config.session_active = false)
                .map_err(|error| error.to_string())?;
        }
        "assign" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            // The situation the user wrote next to "할 일 받기" (kept for later picks too).
            if let Some(situation) = params["situation"].as_str() {
                planner
                    .set_situation(situation)
                    .map_err(|error| error.to_string())?;
            }
            // What was awaited until today becomes a to-do to check on it.
            let due = planner
                .waiting_due(Utc::now())
                .map_err(|error| error.to_string())?;
            apply_list_writes(&data_directory, planner, &due)?;
            // The user picks from the offer (in the status); `direct` starts the AI's first.
            if params["direct"].as_bool() == Some(true) {
                planner.assign(Utc::now()).map(Some)
            } else {
                planner.offer(Utc::now())
            }
            .map_err(|error| error.to_string())?;
        }
        "choose" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .choose(Utc::now(), params["todo_id"].as_str())
                .map_err(|error| error.to_string())?;
        }
        "choose_again" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .choose_again(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        "waiting_add" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let check_on = params["check_on"]
                .as_str()
                .and_then(|text| text.trim().parse::<chrono::NaiveDate>().ok())
                .ok_or("params.check_on: a date like 2026-11-20")?;
            planner
                .add_waiting(
                    Utc::now(),
                    params["title"].as_str().unwrap_or_default(),
                    params["notes"].as_str().unwrap_or_default(),
                    check_on,
                )
                .map_err(|error| error.to_string())?;
        }
        // `arrived`: it came, so dealing with it becomes a to-do; otherwise it is dropped.
        "waiting_end" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let id = params["id"].as_str().ok_or("params.id required")?;
            let writes = planner
                .end_waiting(Utc::now(), id, params["arrived"].as_bool().unwrap_or(false))
                .map_err(|error| error.to_string())?;
            apply_list_writes(&data_directory, planner, &writes)?;
        }
        // The rule simulation under the AI rules (the owner: "AI규칙창 아래에 시뮬레이션
        // 돌려보기를 하나 만들어줄래?"): a sandbox copy of the planner with a virtual clock.
        "simulation_start" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let setup: task_planner::SimulationSetup = serde_json::from_value(params.clone())
                .map_err(|error| format!("params: {error}"))?;
            simulation_budget_check(api)?;
            let simulation = Arc::new(planner.simulation(
                setup,
                task_planner::claude_advisor_provider_labeled("simulation: "),
                machine::settings::is_protected(&data_directory),
            ));
            let mut slot = SIMULATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(old) = slot.take() {
                old.simulation.request_stop();
            }
            *slot = Some(SimulationSlot {
                simulation,
                cost_at_start: ai_client::usage::installed_today_cost().unwrap_or(0.0),
            });
            drop(slot);
            return Ok(simulation_answer());
        }
        "simulation_act" => {
            let action: task_planner::SimulationAction =
                serde_json::from_value(params["action"].clone())
                    .map_err(|error| format!("params.action: {error}"))?;
            let limit = simulation_budget_check(api)?;
            let simulation = SIMULATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .map(|slot| Arc::clone(&slot.simulation))
                .ok_or("시뮬레이션을 먼저 시작하세요")?;
            if simulation.running() {
                return Err("시뮬레이션이 아직 진행 중입니다".into());
            }
            simulation.mark_running();
            thread::spawn(move || {
                simulation.run(&action, &move || {
                    ai_client::usage::installed_over_budget(limit).is_some()
                });
            });
            return Ok(simulation_answer());
        }
        "simulation_status" => return Ok(simulation_answer()),
        "simulation_stop" => {
            if let Some(slot) = SIMULATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
            {
                slot.simulation.request_stop();
            }
            return Ok(simulation_answer());
        }
        "simulation_end" => {
            if let Some(slot) = SIMULATION
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                slot.simulation.request_stop();
            }
            return Ok(json!({ "active": false }));
        }
        // A code the phone app joins with (the owner: "핸드폰에서 할 일 만 관리할 수 있게 만들
        // 수 있나."), with the server address to type next to it. It reaches the server with the
        // next sync.
        "phone_code" => {
            let config = sync::client::ClientConfig::load(&data_directory).ok_or(
                "이 PC가 동기화 서버에 연결되어 있지 않습니다. 휴대폰은 동기화 서버를 거쳐 연결합니다",
            )?;
            let now = Utc::now();
            let code = sync::phone::new_code(&data_directory, now)?;
            return Ok(json!({
                "code": code,
                "expires_at": now + chrono::Duration::minutes(sync::phone::CODE_MINUTES),
                "server": config.server_url.trim_end_matches('/'),
                "app": sync::phone::APP_DOWNLOAD,
            }));
        }
        "phone_remove" => {
            let id = params["id"].as_str().ok_or("params.id required")?;
            sync::phone::remove_phone(&data_directory, id)?;
            return Ok(json!({ "ok": true }));
        }
        "logout" => {
            let user = machine::login::session_user().ok_or("이 세션의 Windows 계정을 모릅니다")?;
            machine::login::log_out(&machine::data_dir(), &user)?;
            tracing::info!("{user} logged out");
            machine::login::changed();
        }
        // The user pauses the current task and goes on with it (no AI: in strict mode the Focus
        // app covers the screen during a pause, so it frees nothing).
        "pause_task" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .pause(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        "unpause_task" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .unpause(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        // Cheat time: the task is paused and the AI's checks rest; the budget in the settings
        // is the limit, so no AI is asked (cheat times of day start by themselves).
        "cheat_start" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .start_cheat(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        "cheat_end" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .end_cheat(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        "request_change" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let request: ChangeKind = serde_json::from_value(params["request"].clone())
                .map_err(|error| format!("params.request: {error}"))?;
            let reason = params["reason"].as_str().unwrap_or_default();
            let protected = machine::settings::is_protected(&data_directory);
            // Said on the offer, before a task starts.
            let about_offer = match request {
                ChangeKind::AlreadyDone | ChangeKind::Changed | ChangeKind::Repick => true,
                ChangeKind::SwitchTodo { .. } => planner.status().assignment.is_none(),
                _ => false,
            };
            let mut record = if about_offer {
                planner.request_about_offer(
                    Utc::now(),
                    params["todo_id"].as_str(),
                    request,
                    reason,
                    protected,
                )
            } else if request == ChangeKind::Done {
                // No report takes proof (the owner: "증거 시스템이 없어도 될 거 같아. 사용자가
                // 거짓말을 할 동기가 딱히 없다").
                planner.report_done(Utc::now(), reason, protected)
            } else {
                planner.request_change(Utc::now(), request, reason)
            }
            .map_err(|error| error.to_string())?;
            // The list changes the AI made with an approved request: in force at once, like
            // an approved to-do change.
            if record.approved && !record.list_writes.is_empty() {
                machine::settings::apply_now(
                    &data_directory,
                    task_planner::SETTINGS_FILE.name,
                    &todo_list_edits(&record.list_writes),
                )?;
                planner
                    .config_store()
                    .reload()
                    .map_err(|error| error.to_string())?;
            }
            // After a report about an offered to-do: a new offer from the list as it is now,
            // unless others still stand. The report holds even when that fails.
            if record.approved && about_offer {
                if let Err(error) = planner.offer(Utc::now()) {
                    record
                        .reply
                        .push_str(&format!("\n다음에 할 일은 고르지 못했습니다. {error}"));
                }
            }
            last_decision = Some(record);
        }
        "request_access" => {
            let target: GrantTarget = serde_json::from_value(params["target"].clone())
                .map_err(|error| format!("params.target: {error}"))?;
            let duration: GrantDuration = serde_json::from_value(params["duration"].clone())
                .map_err(|error| format!("params.duration: {error}"))?;
            let purpose = params["purpose"].as_str().unwrap_or_default();
            let entry = api
                .monitor
                .request_access(Utc::now(), target, duration, purpose)
                .map_err(|error| error.to_string())?;
            last_access = Some(entry);
        }
        // The app or website is not looked at during the current to-do, if the AI agrees.
        "request_privacy" => {
            let target: GrantTarget = serde_json::from_value(params["target"].clone())
                .map_err(|error| format!("params.target: {error}"))?;
            let rules = api.planner.as_ref().map_or_else(String::new, |planner| {
                planner.config_store().get().privacy_rules.clone()
            });
            let entry = api
                .monitor
                .request_privacy(
                    Utc::now(),
                    target,
                    params["purpose"].as_str().unwrap_or_default(),
                    &rules,
                )
                .map_err(|error| error.to_string())?;
            last_access = Some(entry);
        }
        // Being looked at again is stricter, so it is allowed at any time.
        "end_privacy" => {
            let id = params["id"].as_str().unwrap_or_default();
            if !api
                .monitor
                .end_privacy(id)
                .map_err(|error| error.to_string())?
            {
                return Err("이미 끝난 프라이버시 요청입니다".into());
            }
        }
        "end_state" => {
            // Ending takes back what the state allowed, so it is allowed at any time, also in
            // strict mode; the window check judges the windows again without it.
            let id = params["id"].as_str().unwrap_or_default();
            let ended = ai_client::states::update(|book| book.end(id, None, "", Utc::now()))
                .unwrap_or(false);
            if !ended {
                return Err(format!("no temporary state {id} in force"));
            }
        }
        // The AI's suggestions for the empty fields of a to-do being written; saves nothing.
        "todo_fill" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let draft: ProposalInput = serde_json::from_value(params["todo"].clone())
                .map_err(|error| format!("params.todo: {error}"))?;
            let filled = planner
                .fill_todo(Utc::now(), &draft, params["todo_id"].as_str())
                .map_err(|error| error.to_string())?;
            return serde_json::to_value(filled).map_err(|error| error.to_string());
        }
        "propose_todo" | "todo_change" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let change: TodoChange = if method == "propose_todo" {
                let input: ProposalInput = serde_json::from_value(params["todo"].clone())
                    .map_err(|error| format!("params.todo: {error}"))?;
                TodoChange::Add { todo: input }
            } else {
                serde_json::from_value(params["change"].clone())
                    .map_err(|error| format!("params.change: {error}"))?
            };
            let via = params["via"].as_str().unwrap_or("to-do tab");
            let reason = params["reason"].as_str().unwrap_or_default();
            let record = run_todo_change(planner, &data_directory, change, reason, via)?;
            last_proposal = Some(ProposalRecord {
                at: record.at,
                item: record
                    .after
                    .clone()
                    .or_else(|| record.before.clone())
                    .unwrap_or_else(|| TodoItem::new("")),
                via: record.via.clone(),
                approved: record.approved,
                reply: record.reply.clone(),
            });
            last_todo_change = Some(record);
        }
        // The reflection (돌아보기): the box, the rules the AI points at, applying
        // what the user wrote for them.
        "reflection_add" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let input: task_planner::reflection::ReflectionInput =
                serde_json::from_value(params["item"].clone())
                    .map_err(|error| format!("params.item: {error}"))?;
            planner
                .add_reflection(Utc::now(), input)
                .map_err(|error| error.to_string())?;
        }
        "reflection_remove" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let id = params["id"].as_str().ok_or("params.id required")?;
            planner
                .remove_reflection(id)
                .map_err(|error| error.to_string())?;
        }
        "reflection_put_off" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            planner
                .put_off_reflection(Utc::now())
                .map_err(|error| error.to_string())?;
        }
        "reflection_propose" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let date = |key: &str| -> Result<chrono::NaiveDate, String> {
                params[key]
                    .as_str()
                    .and_then(|text| text.parse().ok())
                    .ok_or(format!("params.{key}: a date like 2026-11-03"))
            };
            planner
                .propose_rules(Utc::now(), date("from")?, date("to")?)
                .map_err(|error| error.to_string())?;
        }
        // `{ "written": [{ "id": "p1", "text": "…" }] }`: the user's own wording for the rules
        // the AI pointed at (see `WrittenRule`).
        "reflection_apply" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let written: Vec<task_planner::reflection::WrittenRule> =
                serde_json::from_value(params["written"].clone())
                    .map_err(|error| format!("params.written: {error}"))?;
            let (mended, result) = apply_reflection(planner, &data_directory, &written)?;
            planner
                .finish_reflection(Utc::now(), &mended, result)
                .map_err(|error| error.to_string())?;
        }
        // `{ "id": "p1", "reason": "…" }`: the user will not write the rule the AI pointed at.
        "reflection_refuse" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let id = params["id"].as_str().ok_or("params.id required")?;
            planner
                .refuse_proposal(
                    Utc::now(),
                    id,
                    params["reason"].as_str().unwrap_or_default(),
                )
                .map_err(|error| error.to_string())?;
        }
        "reflection_refusal_remove" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let id = params["id"].as_str().ok_or("params.id required")?;
            planner
                .forget_refusal(id)
                .map_err(|error| error.to_string())?;
        }
        // `{ "ids": ["e1"], "when": "…", "rule": "…" }`: a usage rule the user wrote for windows
        // passed on to a larger model; without a rule, they need none.
        "passed_up_settle" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let ids: Vec<String> = serde_json::from_value(params["ids"].clone())
                .map_err(|error| format!("params.ids: {error}"))?;
            let when = params["when"].as_str().unwrap_or_default().trim();
            let rule = params["rule"].as_str().unwrap_or_default().trim();
            let now = Utc::now();
            if !when.is_empty() || !rule.is_empty() {
                if when.is_empty() || rule.is_empty() {
                    return Err("\"적용할 때\"와 \"규칙\"을 모두 적으세요".into());
                }
                let rule_id = format!("u{}", now.timestamp_millis());
                machine::settings::put_separately(
                    &data_directory,
                    now,
                    task_planner::SETTINGS_FILE.name,
                    &[machine::setting_edits::Edit::PutListItem {
                        path: vec!["usage_rules".into()],
                        id: rule_id.clone(),
                        item: Some(json!({ "id": rule_id, "when": when, "rule": rule })),
                    }],
                    "reflection",
                    "돌아보기에서 윗단계 모델로 넘어간 창을 보고 쓴 규칙",
                )?;
                planner
                    .config_store()
                    .reload()
                    .map_err(|error| error.to_string())?;
            }
            api.monitor
                .settle_passed_up(&ids)
                .map_err(|error| error.to_string())?;
            // Nothing is left to look at: the reminder waits for its next time.
            if planner.status().reflections.is_empty()
                && !api.monitor.passed_up(now).iter().any(a_rule_saves)
            {
                planner
                    .put_off_reflection(now)
                    .map_err(|error| error.to_string())?;
            }
        }
        "task_notes_put" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let todo_id = params["todo_id"]
                .as_str()
                .ok_or("params.todo_id required")?;
            let notes: TaskNotes = serde_json::from_value(params["notes"].clone())
                .map_err(|error| format!("params.notes: {error}"))?;
            planner
                .put_task_notes(todo_id, notes)
                .map_err(|error| error.to_string())?;
        }
        "graph_positions_put" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let positions: std::collections::BTreeMap<String, task_planner::GraphPlace> =
                serde_json::from_value(params["positions"].clone())
                    .map_err(|error| format!("params.positions: {error}"))?;
            planner
                .put_graph_positions(&positions)
                .map_err(|error| error.to_string())?;
        }
        // Why a to-do went over its estimate, asked when it is reported unfinished.
        "estimate_miss" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let todo_id = params["todo_id"]
                .as_str()
                .ok_or("params.todo_id required")?;
            let cause: task_planner::MissCause = serde_json::from_value(params["cause"].clone())
                .map_err(|error| format!("params.cause: {error}"))?;
            planner
                .record_estimate_miss(Utc::now(), todo_id, cause)
                .map_err(|error| error.to_string())?;
        }
        // `{ "todo_id": "t1", "allowed": true }`: the to-do starts without the AI.
        "todo_always_allowed" => {
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let todo_id = params["todo_id"]
                .as_str()
                .ok_or("params.todo_id required")?;
            let allowed = params["allowed"]
                .as_bool()
                .ok_or("params.allowed (true or false) required")?;
            let via = params["via"].as_str().unwrap_or("to-do tab");
            set_always_allowed(planner, &data_directory, todo_id, allowed, via)?;
        }
        "todo_change_schedule" => {
            // The user's way around an AI that said no (or could not answer): the change
            // takes effect after the to-do change confirmations set in the settings.
            let planner = api.planner.as_ref().ok_or("no task planner")?;
            let id = params["id"].as_str().ok_or("params.id required")?;
            let record = planner
                .todo_change(id)
                .ok_or_else(|| format!("no to-do change '{id}'"))?;
            if record.approved {
                return Err("AI가 이미 승인해서 적용된 변경입니다".into());
            }
            if record.scheduled_update.is_some() {
                return Err("이미 예약된 변경입니다".into());
            }
            // An appointment has its own numbers (the owner: "일단 디폴트는 1시간 1번으로").
            let numbers = machine::settings::confirmations(&data_directory);
            let questions = if record.change.is_about_an_appointment() {
                (
                    numbers.appointment_change_interval_seconds(),
                    numbers.appointment_change_times(),
                )
            } else {
                (
                    numbers.todo_change_interval_seconds(),
                    numbers.todo_change_times(),
                )
            };
            if let TodoChange::AddAppointment { appointment }
            | TodoChange::EditAppointment { appointment, .. } = &record.change
            {
                if appointment.over_before_confirmed(Utc::now(), questions) {
                    return Err(
                        "확인 질문이 끝나기 전에 약속이 끝나서 AI 없이 할 수 없습니다. \
                                이유나 내용을 보태어 다시 보내 주세요"
                            .into(),
                    );
                }
            }
            let note = format!(
                "{} — reason: {} — AI: {}",
                task_planner::change_summary(&record.change, record.before.as_ref()),
                record.reason,
                record.reply
            );
            let edits = todo_list_edits(&planner.writes_for(&record));
            if edits.is_empty() {
                // Skipping one day of an appointment changes no file: there is nothing to
                // schedule.
                return Err(
                    "이 변경은 예약할 수 없습니다(이번만 빼기는 파일을 바꾸지 않습니다)".into(),
                );
            }
            let scheduled = machine::settings::schedule(
                &data_directory,
                Utc::now(),
                task_planner::SETTINGS_FILE.name,
                edits,
                questions,
                &record.via,
                &note,
            )?;
            planner
                .mark_scheduled(id, &scheduled.id)
                .map_err(|error| error.to_string())?;
            tracing::info!("to-do change {id} scheduled as update {}", scheduled.id);
            last_todo_change = planner.todo_change(id).map(|mut record| {
                record.overlaps_scheduled =
                    overlapped_scheduled_appointments(&data_directory, &record);
                record
            });
        }
        other => return Err(format!("unknown method '{other}'")),
    }
    let mut status = status(api);
    status.last_decision = last_decision;
    status.last_access = last_access;
    status.last_proposal = last_proposal;
    status.last_todo_change = last_todo_change;
    serde_json::to_value(status).map_err(|error| error.to_string())
}

/// Serve forever on the port of `session` (blocking; run in a thread).
pub fn serve(api: Arc<AgentApi>, session: u32) -> std::io::Result<()> {
    let port = port_for_session(session);
    // The port may still be held by an agent that is shutting down: retry.
    let listener = loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => break listener,
            Err(error) => {
                tracing::warn!("user api cannot bind 127.0.0.1:{port} ({error}); retrying");
                thread::sleep(Duration::from_secs(5));
            }
        }
    };
    tracing::info!("user api listening on 127.0.0.1:{port}");
    let active_connections = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if active_connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active_connections.fetch_sub(1, Ordering::SeqCst);
            let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
            let _ = reply(&mut stream, &json!({ "error": "agent busy" }));
            continue;
        }
        let (api, thread_active_connections) = (Arc::clone(&api), Arc::clone(&active_connections));
        let spawned = thread::Builder::new().spawn(move || {
            if let Err(error) = handle(&api, stream) {
                tracing::debug!("user api client error: {error}");
            }
            thread_active_connections.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            active_connections.fetch_sub(1, Ordering::SeqCst);
        }
    }
    Ok(())
}

/// Most simultaneous clients; the API runs in a SYSTEM process any local
/// user can connect to, so it must not be possible to exhaust it.
const MAX_CONNECTIONS: usize = 16;
/// The whole request line must arrive within this time.
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);

fn handle(api: &Arc<AgentApi>, mut stream: TcpStream) -> std::io::Result<()> {
    // Answers may wait for the AI, so the write timeout is generous.
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let response = match read_line(&mut stream) {
        Ok(line) => match serde_json::from_str::<Value>(&line) {
            Ok(request) => {
                let method = request["method"].as_str().unwrap_or_default();
                match dispatch(api, method, &request["params"]) {
                    Ok(result) => json!({ "result": result }),
                    Err(message) => json!({ "error": message }),
                }
            }
            Err(error) => json!({ "error": format!("parse error: {error}") }),
        },
        Err(error) => json!({ "error": error }),
    };
    reply(&mut stream, &response)
}

/// One request line, within [`REQUEST_DEADLINE`] overall and
/// [`MAX_REQUEST`] bytes (a per-read timeout alone lets a slow client keep
/// the connection for minutes).
fn read_line(stream: &mut TcpStream) -> Result<String, String> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let time_left = deadline.saturating_duration_since(Instant::now());
        if time_left.is_zero() {
            return Err("request timed out".into());
        }
        stream
            .set_read_timeout(Some(time_left))
            .map_err(|error| error.to_string())?;
        let bytes_read = stream
            .read(&mut chunk)
            .map_err(|_| "request timed out".to_string())?;
        if bytes_read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..bytes_read]);
        if buffer.contains(&b'\n') {
            break;
        }
        if buffer.len() > MAX_REQUEST {
            return Err("request too large".into());
        }
    }
    let end = buffer
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).map_err(|_| "request is not UTF-8".into())
}

fn reply(stream: &mut TcpStream, value: &Value) -> std::io::Result<()> {
    stream.write_all(serde_json::to_string(value)?.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

/// Client side, used by the Focus app.
pub fn call(session: u32, method: &str, params: Value) -> Result<Status, String> {
    serde_json::from_value(call_value(session, method, params)?).map_err(|error| error.to_string())
}

/// Like [`call`] for methods whose result is not a [`Status`] (`settings_*`).
pub fn call_value(session: u32, method: &str, params: Value) -> Result<Value, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port_for_session(session)));
    let mut stream =
        TcpStream::connect_timeout(&address, Duration::from_millis(500)).map_err(|error| {
            format!(
                "agent not running for this session (session {session}, port {}: {error}). \
                 Is the service installed and this account managed? An administrator can \
                 read C:\\ProgramData\\DigitalWellbeing\\logs\\service.log and \
                 agent-session{session}.log.",
                address.port()
            )
        })?;
    stream
        // assign / request_change wait for the AI; an approved "done" makes two
        // calls of up to 90 s each, so allow more than that.
        .set_read_timeout(Some(Duration::from_secs(300)))
        .map_err(|error| error.to_string())?;
    let request = json!({ "method": method, "params": params });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    let mut response: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    Ok(response["result"].take())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_client::JudgeError;
    use ai_window_check::{platform, AiFocusConfig, AiFocusStore};

    #[test]
    fn start_status_stop_over_tcp() {
        let monitor = Arc::new(FocusMonitor::new(
            AiFocusStore::in_memory(AiFocusConfig::default()),
            platform::native(),
            Arc::new(|_: &AiFocusConfig| Err(JudgeError::NoApiKey)),
        ));
        let api = Arc::new(AgentApi {
            enforcer: None,
            monitor,
            planner: None,
        });
        // A session id far from real ones so the test port is free.
        let session = 900;
        thread::spawn(move || serve(api, session));
        thread::sleep(Duration::from_millis(200));

        let status = call(session, "start_session", json!({ "task": "논문 쓰기" })).unwrap();
        assert!(status.session_active);
        assert_eq!(status.task, "논문 쓰기");
        assert!(call(session, "start_session", json!({ "task": " " })).is_err());
        let status = call(session, "stop_session", json!({})).unwrap();
        assert!(!status.session_active);
        assert!(call(session, "set_blacklist", json!({})).is_err());
        assert!(call(session, "assign", json!({})).is_err());
        // No focus session running: access requests are refused before any AI call.
        let error = call(
            session,
            "request_access",
            json!({
                "target": { "kind": "site", "keyword": "youtube" },
                "duration": { "kind": "minutes", "minutes": 30 },
                "purpose": "Rust 강의 시청"
            }),
        )
        .unwrap_err();
        assert!(error.contains("데일리 웰빙"));
        let status = call(session, "status", json!({})).unwrap();
        assert!(status.states.is_empty());
    }

    #[test]
    fn a_client_that_never_finishes_its_request_is_cut_off() {
        let monitor = Arc::new(FocusMonitor::new(
            AiFocusStore::in_memory(AiFocusConfig::default()),
            platform::native(),
            Arc::new(|_: &AiFocusConfig| Err(JudgeError::NoApiKey)),
        ));
        let api = Arc::new(AgentApi {
            enforcer: None,
            monitor,
            planner: None,
        });
        let session = 901;
        thread::spawn(move || serve(api, session));
        thread::sleep(Duration::from_millis(200));
        let mut stream = TcpStream::connect(("127.0.0.1", port_for_session(session))).unwrap();
        stream.write_all(b"{\"method\":").unwrap(); // and then nothing
        let started = Instant::now();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(line.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn free_task_and_stop_are_refused_while_planner_is_active() {
        use task_planner::{JsonStore, PlannerConfig, PlannerState, TodoItem};
        let monitor = Arc::new(FocusMonitor::new(
            AiFocusStore::in_memory(AiFocusConfig::default()),
            platform::native(),
            Arc::new(|_: &AiFocusConfig| Err(JudgeError::NoApiKey)),
        ));
        let planner = Arc::new(TaskPlanner::new(
            JsonStore::in_memory(PlannerConfig {
                enabled: true,
                todos: vec![TodoItem::new("논문 3장")],
                ..Default::default()
            }),
            JsonStore::in_memory(PlannerState::default()),
            Arc::new(crate::focus_link::MonitorLink(Arc::clone(&monitor))),
            Arc::new(|_: &ai_client::AiSettings| Err(JudgeError::NoApiKey)),
        ));
        let api = AgentApi {
            enforcer: None,
            monitor,
            planner: Some(planner),
        };
        let error = dispatch(&api, "start_session", &json!({ "task": "유튜브" })).unwrap_err();
        assert!(error.contains("플래너"));
        assert!(dispatch(&api, "stop_session", &json!({})).is_err());
        let status = dispatch(&api, "status", &json!({})).unwrap();
        assert_eq!(status["planner"]["active"], true);
        // The AI call fails: nothing changes.
        assert!(dispatch(&api, "assign", &json!({})).is_err());
        assert_eq!(
            dispatch(&api, "status", &json!({})).unwrap()["session_active"],
            false
        );
        // A change the AI decides (an appointment: even outside strict mode) reaches the
        // planner; the AI cannot review it here, so it is logged and the list does not
        // change. Malformed params are refused before that.
        let start = Utc::now() + chrono::Duration::hours(2);
        let status = dispatch(
            &api,
            "todo_change",
            &json!({ "change": { "kind": "add_appointment", "appointment": {
                "title": "치과", "start": start, "end": start + chrono::Duration::hours(1),
            } }, "via": "claude desktop" }),
        )
        .unwrap();
        assert_eq!(status["last_todo_change"]["ai_failed"], true);
        assert_eq!(status["last_todo_change"]["approved"], false);
        assert_eq!(status["planner"]["open_todos"].as_array().unwrap().len(), 1);
        assert!(dispatch(&api, "propose_todo", &json!({ "todo": 5 }))
            .unwrap_err()
            .starts_with("params.todo"));
    }
}
