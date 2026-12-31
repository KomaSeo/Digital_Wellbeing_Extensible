//! Responsibility: Show and edit the settings the app needs (the AI connection, the rules for
//! the AI, blocking, the AI checks), ask the user about scheduled updates ("is this update
//! really right?"), and turn the protection of the settings on.
//!
//! The settings are two files in the data folder (`ai_focus.json`,
//! `planner.json`) that only the agent (SYSTEM) writes. This tab reads them through the agent
//! (`settings_get`), with the scheduled settings updates already applied so the user goes on
//! from what they saved, edits typed copies, and saves a changed file whole (`settings_put`).
//! During setup a save takes effect at once. Once protected (`settings_protect`, one way) the
//! agent puts the items that only get stricter in force at once and schedules the others; the tab says
//! which is which before and after saving. Scheduled updates are asked about here
//! (`settings_answer`: the set number of "yes" answers, by default three, put one in force;
//! one "no" rejects it) and can be
//! withdrawn (`settings_withdraw`). The to-do list itself is edited in the To-do tab.
//! Rules: `machine::settings`, `machine::setting_edits`; guide: `docs/multi_account.md` 6.4.

use agent_api::user_api::call_value;
use ai_client::states::StateBook;
use ai_client::usage::{Totals, UsageLog};
use ai_window_check::{AiFocusConfig, SavedBlocks};
use chrono::{DateTime, Datelike, Local, Utc};
use machine::lockdown::Lockdown;
use machine::setting_edits::{self, Edit};
use machine::settings::{
    AnswerOutcome, PutOutcome, Reservation, ReservationOrigin, SettingsSnapshot, EDITABLE,
};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use system_care::installer::{InstallOutcome, InstallerKind};
use system_care::uninstall::UninstallOutcome;
use system_care::{CareStatus, UpdateOutcome};
use task_planner::{
    CheatMode, Confirmations, PlannerConfig, PlannerStatus, TodoReviewKind, APPOINTMENT_PROMPT,
    COMPLETION_PROMPT, EXTENSION_PROMPT, PICK_PROMPT, REVIEW_PROMPT, TODO_ADD_PROMPT,
    TODO_EDIT_PROMPT, TODO_REMOVE_PROMPT,
};

mod cheat;
mod devices;
mod programs;
mod strict_hours;
mod usage_views;

use devices::{device_label, sync_ui};
pub(crate) use usage_views::{escalation_ui, usage_ui};

const YELLOW: egui::Color32 = egui::Color32::from_rgb(200, 150, 40);
const RED: egui::Color32 = egui::Color32::from_rgb(200, 80, 80);
const GREEN: egui::Color32 = egui::Color32::from_rgb(80, 170, 90);
/// How often the settings are fetched again while this tab is shown.
const REFRESH: Duration = Duration::from_secs(3);
/// Edits are saved to the drafts file this long after the last change.
const AUTOSAVE_AFTER: Duration = Duration::from_secs(1);

/// Responsibility: Name the protection the user is choosing (see
/// `machine::settings::ProtectionChoice`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectKind {
    Administrator,
    Password,
}

/// Responsibility: Name the sections of the Settings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Connection,
    Rules,
    Blocking,
    Checks,
    /// Program updates and the time zone: what the service does as administrator.
    System,
    /// Turning the protection of the settings on (or off, the chosen way).
    Protection,
}

/// Responsibility: Name one group of settings that is saved, applied, discarded and reset on
/// its own, with the bar of buttons under it.
struct Block {
    id: &'static str,
    /// What a scheduled update of the group is called.
    title: &'static str,
    /// One of the [`EDITABLE`] names.
    file: &'static str,
    /// The settings in the group, as paths of keys from the file's root.
    paths: &'static [&'static [&'static str]],
    /// The program has a default for these settings ("기본값으로 되돌리기").
    has_default: bool,
}

const API_KEY: Block = Block {
    id: "api_key",
    title: "Anthropic API 키",
    file: "ai_focus",
    paths: &[&["api_key"]],
    has_default: false,
};
const MODEL: Block = Block {
    id: "model",
    title: "모델",
    file: "ai_focus",
    paths: &[
        &["model"],
        &["medium_model"],
        &["weak_model"],
        &["check_effort"],
        &["decision_effort"],
    ],
    has_default: true,
};
const BUDGET: Block = Block {
    id: "budget",
    title: "AI 하루 예산",
    file: "ai_focus",
    paths: &[&["daily_budget_usd"]],
    has_default: true,
};
const LIFE_RULES: Block = Block {
    id: "life_rules",
    title: "생활 규칙",
    file: "planner",
    paths: &[&["life_rules"]],
    has_default: false,
};
const PICK_INSTRUCTION: Block = Block {
    id: "instruction_pick",
    title: "AI 지시문: 지금 할 일과 시간 고르기",
    file: "planner",
    paths: &[&["instructions", "pick"]],
    has_default: true,
};
const REVIEW_INSTRUCTION: Block = Block {
    id: "instruction_change_review",
    title: "AI 지시문: 하는 일을 바꾸는 요청 심사",
    file: "planner",
    paths: &[&["instructions", "change_review"]],
    has_default: true,
};
const COMPLETION_INSTRUCTION: Block = Block {
    id: "instruction_completion_review",
    title: "AI 지시문: 완료 보고 심사",
    file: "planner",
    paths: &[&["instructions", "completion_review"]],
    has_default: true,
};
/// The older shared to-do change instruction (before rc.125); shown only while it holds the
/// owner's text.
const TODO_ADD_INSTRUCTION: Block = Block {
    id: "instruction_todo_add_review",
    title: "AI 지시문: 할 일 추가 심사",
    file: "planner",
    paths: &[&["instructions", "todo_add_review"]],
    has_default: true,
};
const TODO_EDIT_INSTRUCTION: Block = Block {
    id: "instruction_todo_edit_review",
    title: "AI 지시문: 할 일 고치기 심사",
    file: "planner",
    paths: &[&["instructions", "todo_edit_review"]],
    has_default: true,
};
const TODO_REMOVE_INSTRUCTION: Block = Block {
    id: "instruction_todo_remove_review",
    title: "AI 지시문: 할 일 지우기 심사",
    file: "planner",
    paths: &[&["instructions", "todo_remove_review"]],
    has_default: true,
};
const APPOINTMENT_RULES: Block = Block {
    id: "appointment_rules",
    title: "약속 규칙",
    file: "planner",
    paths: &[&["appointment_rules"]],
    has_default: false,
};
const TODO_ADD_REVIEW: Block = Block {
    id: "todo_add_review",
    title: "심사 범위: 할 일 추가",
    file: "planner",
    paths: &[&["todo_reviews", "add"], &["todo_add_rules"]],
    has_default: false,
};
const TODO_EDIT_REVIEW: Block = Block {
    id: "todo_edit_review",
    title: "심사 범위: 할 일 고치기",
    file: "planner",
    paths: &[&["todo_reviews", "edit"], &["todo_edit_rules"]],
    has_default: false,
};
const TODO_REMOVE_REVIEW: Block = Block {
    id: "todo_remove_review",
    title: "심사 범위: 할 일 지우기",
    file: "planner",
    paths: &[&["todo_reviews", "remove"], &["todo_remove_rules"]],
    has_default: false,
};
const APPOINTMENT_ADD_REVIEW: Block = Block {
    id: "appointment_add_review",
    title: "심사 범위: 약속 추가",
    file: "planner",
    paths: &[&["todo_reviews", "appointment_add"]],
    has_default: false,
};
const APPOINTMENT_REMOVE_REVIEW: Block = Block {
    id: "appointment_remove_review",
    title: "심사 범위: 약속 지우기",
    file: "planner",
    paths: &[&["todo_reviews", "appointment_remove"]],
    has_default: false,
};
const TODO_DONE_REVIEW: Block = Block {
    id: "todo_done_review",
    title: "심사 범위: 할 일 완료",
    file: "planner",
    paths: &[&["todo_reviews", "todo_done"]],
    has_default: false,
};
const APPOINTMENT_DONE_REVIEW: Block = Block {
    id: "appointment_done_review",
    title: "심사 범위: 약속 완료",
    file: "planner",
    paths: &[&["todo_reviews", "appointment_done"]],
    has_default: false,
};
const USAGE_RULES: Block = Block {
    id: "usage_rules",
    title: "프로그램 사용 규칙",
    file: "planner",
    paths: &[&["usage_rules"]],
    has_default: false,
};
const PRIVACY_RULES: Block = Block {
    id: "privacy_rules",
    title: "프라이버시 요청 규칙",
    file: "planner",
    paths: &[&["privacy_rules"]],
    has_default: false,
};
const REFLECTION_REMINDER: Block = Block {
    id: "reflection_reminder",
    title: "돌아보기 알림",
    file: "planner",
    paths: &[&["reflection_reminder"]],
    has_default: false,
};
const STRICT_HOURS: Block = Block {
    id: "strict_hours",
    title: "엄격 시간대",
    file: "planner",
    paths: &[&["strict_hours"]],
    has_default: false,
};
const CHEAT: Block = Block {
    id: "cheat",
    title: "비상 사용",
    file: "planner",
    paths: &[&["cheat"]],
    has_default: false,
};
const APPOINTMENT_INSTRUCTION: Block = Block {
    id: "instruction_appointment_review",
    title: "AI 지시문: 약속을 받을지 심사",
    file: "planner",
    paths: &[&["instructions", "appointment_review"]],
    has_default: true,
};
const EXTENSION_INSTRUCTION: Block = Block {
    id: "instruction_extension_review",
    title: "AI 지시문: 할 일 연장 요청 심사",
    file: "planner",
    paths: &[&["instructions", "extension_review"]],
    has_default: true,
};
const UNBLOCK: Block = Block {
    id: "unblock",
    title: "차단 풀기",
    file: "ai_focus",
    paths: &[&["unblocked"]],
    has_default: false,
};
const END_STATES: Block = Block {
    id: "end_states",
    title: "임시 상태 끝내기",
    file: "ai_focus",
    paths: &[&["ended_states"]],
    has_default: false,
};
const STATE_LIMIT: Block = Block {
    id: "state_limit",
    title: "임시 상태의 최대 시간",
    file: "ai_focus",
    paths: &[&["max_state_minutes"]],
    has_default: true,
};
const ACCESS: Block = Block {
    id: "access",
    title: "접근 요청",
    file: "ai_focus",
    paths: &[&["max_grant_minutes"]],
    has_default: true,
};
const CHECKS: Block = Block {
    id: "checks",
    title: "검사 간격과 판정",
    file: "ai_focus",
    paths: &[
        &["seconds_before_first_check"],
        &["recheck_minutes"],
        &["check_interval_secs"],
        &["strikes_to_block"],
        &["send_screenshot"],
    ],
    has_default: true,
};
const ALWAYS_ALLOW: Block = Block {
    id: "always_allow",
    title: "검사하지 않을 앱",
    file: "ai_focus",
    paths: &[&["always_allow"]],
    has_default: true,
};
const PRIVATE_APPS: Block = Block {
    id: "private_apps",
    title: "비공개 앱",
    file: "ai_focus",
    paths: &[&["private_apps"]],
    has_default: true,
};
const BROWSERS: Block = Block {
    id: "browsers",
    title: "브라우저",
    file: "ai_focus",
    paths: &[&["browsers"]],
    has_default: true,
};
const PROGRAM_UPDATES: Block = Block {
    id: "program_updates",
    title: "다른 프로그램 업데이트",
    file: "ai_focus",
    paths: &[&["updatable_programs"], &["auto_update_programs"]],
    has_default: true,
};
const UPDATE_WAIT: Block = Block {
    id: "update_wait",
    title: "프로그램 업데이트",
    file: "ai_focus",
    paths: &[&["update_wait_hours"]],
    has_default: true,
};
const CONFIRMATIONS: Block = Block {
    id: "confirmations",
    title: "확인 횟수와 간격",
    file: "planner",
    paths: &[
        &["confirmations", "settings_times"],
        &["confirmations", "settings_interval_hours"],
        &["confirmations", "todo_change_times"],
        &["confirmations", "todo_change_interval_hours"],
        &["confirmations", "appointment_change_times"],
        &["confirmations", "appointment_change_interval_hours"],
    ],
    has_default: true,
};
const TIME_ZONE: Block = Block {
    id: "time_zone",
    title: "시간대 지키기",
    file: "ai_focus",
    paths: &[&["time_zone"]],
    has_default: false,
};
/// Every group; an edit outside them (such as a timestamp) is not the user's.
const BLOCKS: [&Block; 37] = [
    &API_KEY,
    &MODEL,
    &BUDGET,
    &LIFE_RULES,
    &APPOINTMENT_RULES,
    &TODO_ADD_REVIEW,
    &TODO_EDIT_REVIEW,
    &TODO_REMOVE_REVIEW,
    &APPOINTMENT_ADD_REVIEW,
    &APPOINTMENT_REMOVE_REVIEW,
    &TODO_DONE_REVIEW,
    &APPOINTMENT_DONE_REVIEW,
    &USAGE_RULES,
    &PRIVACY_RULES,
    &APPOINTMENT_INSTRUCTION,
    &EXTENSION_INSTRUCTION,
    &PICK_INSTRUCTION,
    &REVIEW_INSTRUCTION,
    &COMPLETION_INSTRUCTION,
    &TODO_ADD_INSTRUCTION,
    &TODO_EDIT_INSTRUCTION,
    &TODO_REMOVE_INSTRUCTION,
    &UNBLOCK,
    &END_STATES,
    &STATE_LIMIT,
    &ACCESS,
    &CHECKS,
    &ALWAYS_ALLOW,
    &PRIVATE_APPS,
    &BROWSERS,
    &PROGRAM_UPDATES,
    &UPDATE_WAIT,
    &CONFIRMATIONS,
    &TIME_ZONE,
    &STRICT_HOURS,
    &REFLECTION_REMINDER,
    &CHEAT,
];

/// `"01234 09:00-18:00"` as the user reads it: "평일 09:00~18:00".
fn strict_span_text(text: &str) -> String {
    let Some((days, start, end)) = task_planner::parse_strict_span(text) else {
        return text.to_string();
    };
    let days_text = weekdays_text(&days);
    let next_day = if end <= start { "다음 날 " } else { "" };
    format!(
        "{days_text} {}~{next_day}{}",
        start.format("%H:%M"),
        end.format("%H:%M")
    )
}

/// "매일", "평일", "주말" or "월·수" for weekdays in order (0 = Monday).
fn weekdays_text(weekdays: &[u8]) -> String {
    const NAMES: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];
    match weekdays {
        [0, 1, 2, 3, 4, 5, 6] => "매일".to_string(),
        [0, 1, 2, 3, 4] => "평일".to_string(),
        [5, 6] => "주말".to_string(),
        _ => weekdays
            .iter()
            .map(|day| NAMES[usize::from(*day)])
            .collect::<Vec<_>>()
            .join("·"),
    }
}

/// The user's edits not yet applied, by file name: what the drafts file keeps.
type PendingEdits = BTreeMap<String, Vec<Edit>>;

/// Responsibility: Name what a button in a group's bar asks for.
#[derive(Clone, Copy)]
enum BarAction {
    Save,
    Apply,
    Discard,
    Default,
}

/// Responsibility: Hold the Settings tab: the settings last fetched, the copies being edited,
/// the drafts file, and the form inputs.
pub struct SettingsTab {
    session: u32,
    error: String,
    /// Why the last answer to a scheduled update (or its withdrawal) did nothing; stays until
    /// the next answer, while `error` goes with the next refresh.
    answer_error: String,
    confirm_protect: bool,
    /// The computers whose administrator may end an administrator protection being chosen.
    protect_admin_devices: BTreeSet<String>,
    /// [`Self::protect_admin_devices`] has been filled with this PC once.
    protect_admin_device_chosen: bool,
    /// The computer chosen to add to the list of a protection in force.
    admin_device_to_add: Option<String>,
    /// The protection the user is choosing, and its length or password.
    protect_kind: ProtectKind,
    /// How long a pause of strict mode lasts, in minutes ("엄격 모드 일시 정지").
    pause_minutes: i64,
    /// Start the protection later rather than now, on this day ("내일", "11/20") at this
    /// clock time ("08:00", "오전 8시").
    protect_later: bool,
    protect_start_day: String,
    protect_start_clock: String,
    protect_password: String,
    protect_password_again: String,
    /// The password typed to turn a password protection off.
    unlock_password: String,
    /// The last `settings_get` answer.
    latest: Option<SettingsSnapshot>,
    fetched_at: Option<Instant>,
    /// What the last answer to a scheduled update did.
    message: String,
    /// What the last button of a group did, by group.
    block_messages: HashMap<&'static str, String>,
    section: Section,
    /// Copies being edited; `None` until the first fetch.
    drafts: Option<Drafts>,
    /// The edits the drafts file holds now.
    persisted: PendingEdits,
    /// When the edits first differed from the drafts file.
    changed_at: Option<Instant>,
    /// When the drafts file was last written, and whether by the 저장 button.
    saved_at: Option<(DateTime<Local>, bool)>,
    show_key: bool,
    new_key: String,
    /// Result of the last "키 확인", written by a background thread.
    key_check: Arc<Mutex<String>>,
    /// Text typed into the "add" fields of the lists, by list.
    adding: HashMap<&'static str, String>,
    /// The strict hours' week grid and its window.
    strict_hours_editor: strict_hours::WeekHoursEditor,
    cheat_editor: cheat::CheatEditor,
    /// Settings whose edits take effect at once during a lockdown (the API key).
    fix_now: Vec<Vec<String>>,
    /// The last `system_care_status` answer, and when it was fetched.
    care: Option<Result<CareStatus, String>>,
    care_fetched_at: Option<Instant>,
    /// What the last "지금 업데이트" did.
    care_message: String,
    /// The text that narrows the list of installed programs.
    installed_filter: String,
    /// The installer file typed or picked for "설치 파일로 설치하기", and its kind.
    install_path: String,
    install_kind: InstallerKind,
    /// Installers in the user's Downloads folder, newest first (read with the care status).
    downloaded_installers: Vec<PathBuf>,
    /// What the last "설치 요청" did.
    install_message: String,
    /// The installed program the user pressed "지우기" for (winget id, name): asks once more.
    uninstall_confirm: Option<(String, String)>,
    /// What the last "지우기" request did.
    uninstall_message: String,
    /// What "멈추기" or "그만두기" of an install or uninstall with windows did.
    visible_message: String,
    /// The last `self_update_status` answer (this program's own update).
    self_update: Option<Result<system_care::self_update::UpdateStatus, String>>,
    /// What the last "업데이트 확인" / "지금 업데이트" request did.
    self_update_message: String,
    /// "안전 모드 끄기" was pressed once: asks before shutting the ways into safe mode.
    safe_mode_confirm: bool,
    /// A safe mode command running off the window's thread (shutting takes the agent a few
    /// seconds; opening waits for the administrator's approval).
    safe_mode_waiting: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// What the last safe mode command said.
    safe_mode_message: Option<Result<String, String>>,
    /// "비상 사용 시작" or "비상 사용 끝내기" was pressed this frame: the app sends this request.
    cheat_request: Option<&'static str>,
    /// A cheat time request was sent from here: its refusal shows under the buttons.
    cheat_sent: bool,
    /// "휴대폰 앱 설치 안내" is open.
    phone_guide_open: bool,
    /// The app's download address as a QR code, made the first time it shows.
    phone_app_qr: Option<egui::TextureHandle>,
    /// What the last phone request said when it failed.
    phone_message: String,
    /// "연결 끊기" was pressed once for this phone: asks before taking it off.
    phone_remove_confirm: Option<String>,
    /// "시뮬레이션 돌려보기" under the AI rules.
    simulation: crate::simulation::SimulationPanel,
}

/// Responsibility: Carry what the Settings tab's cheat time buttons need from the app: the
/// cheat time in force, whether a request is on its way, and what the last one said.
pub(crate) struct CheatNow<'a> {
    pub planner: &'a PlannerStatus,
    pub busy: bool,
    pub message: &'a str,
}

/// Responsibility: Hold the editable copies of the two files and what they were when loaded
/// (the files in force with the scheduled settings updates applied), in [`EDITABLE`] order.
struct Drafts {
    ai_focus: AiFocusConfig,
    planner: PlannerConfig,
    loaded: [Value; 2],
}

impl Drafts {
    fn as_values(&self) -> [Value; 2] {
        [to_value(&self.ai_focus), to_value(&self.planner)]
    }

    fn set_values(&mut self, values: [Value; 2]) {
        let [ai_focus, planner] = values;
        self.ai_focus = from_value(&ai_focus);
        self.planner = from_value(&planner);
    }
}

impl SettingsTab {
    pub fn new(session: u32) -> Self {
        Self {
            session,
            error: String::new(),
            answer_error: String::new(),
            confirm_protect: false,
            protect_admin_devices: BTreeSet::new(),
            protect_admin_device_chosen: false,
            admin_device_to_add: None,
            protect_kind: ProtectKind::Password,
            pause_minutes: 60,
            protect_later: false,
            protect_start_day: nearest_morning_day(Local::now().naive_local())
                .format("%Y-%m-%d")
                .to_string(),
            protect_start_clock: "08:00".to_string(),
            protect_password: String::new(),
            protect_password_again: String::new(),
            unlock_password: String::new(),
            latest: None,
            fetched_at: None,
            message: String::new(),
            block_messages: HashMap::new(),
            section: Section::Connection,
            drafts: None,
            persisted: PendingEdits::new(),
            changed_at: None,
            saved_at: None,
            show_key: false,
            new_key: String::new(),
            key_check: Arc::new(Mutex::new(String::new())),
            adding: HashMap::new(),
            strict_hours_editor: Default::default(),
            cheat_editor: Default::default(),
            fix_now: Vec::new(),
            care: None,
            care_fetched_at: None,
            care_message: String::new(),
            installed_filter: String::new(),
            install_path: String::new(),
            install_kind: InstallerKind::InstallShield,
            downloaded_installers: Vec::new(),
            install_message: String::new(),
            uninstall_confirm: None,
            uninstall_message: String::new(),
            visible_message: String::new(),
            self_update: None,
            self_update_message: String::new(),
            safe_mode_confirm: false,
            safe_mode_waiting: None,
            safe_mode_message: None,
            cheat_request: None,
            cheat_sent: false,
            phone_guide_open: false,
            phone_app_qr: None,
            phone_message: String::new(),
            phone_remove_confirm: None,
            simulation: crate::simulation::SimulationPanel::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        protected: bool,
        protection: Option<&agent_api::user_api::ProtectionView>,
        scheduled: Option<&agent_api::user_api::ProtectionView>,
        lockdown: Option<&Lockdown>,
        sync: Option<&agent_api::user_api::SyncStatus>,
        cheat_now: Option<CheatNow>,
    ) -> Option<&'static str> {
        self.fix_now = lockdown
            .map(|lockdown| lockdown.fix_now.clone())
            .unwrap_or_default();
        self.refresh();
        sync_ui(ui, sync);
        if let Some(sync) = sync {
            self.phones_ui(ui, sync);
        }
        if self.reservations_ui(ui) {
            // Answered or withdrawn: the drafts are rebased on what is now true.
            self.fetched_at = None;
            self.refresh();
        }
        if !self.answer_error.is_empty() {
            ui.colored_label(RED, &self.answer_error);
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
        if !self.error.is_empty() {
            ui.colored_label(RED, &self.error);
        }
        let Some(snapshot) = self.latest.clone() else {
            ui.label("agent에 연결하는 중…");
            return None;
        };
        if self.drafts.is_none() {
            let saved = read_drafts_file();
            self.drafts = Some(drafts_from(&snapshot, &saved));
            self.persisted = saved;
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for (section, label) in [
                (Section::Connection, "AI 연결"),
                (Section::Rules, "AI 규칙"),
                (Section::Blocking, "차단"),
                (Section::Checks, "AI 검사"),
                (Section::System, "시스템"),
                (Section::Protection, "엄격 모드"),
            ] {
                ui.selectable_value(&mut self.section, section, label);
            }
        });
        ui.small(
            "고친 내용은 자동으로 임시 저장됩니다. 각 항목 아래의 \"적용\"을 눌러야 설정에 \
             반영됩니다.",
        );
        match self.section {
            Section::Connection => self.connection_ui(ui, &snapshot, protected),
            Section::Rules => self.rules_ui(ui, &snapshot, protected),
            Section::Blocking => self.blocking_ui(ui, &snapshot, protected),
            Section::Checks => self.checks_ui(ui, &snapshot, protected),
            Section::System => self.system_ui(ui, &snapshot, protected),
            // Emergency use is a way out of the rules, not a rule: here, beside strict mode
            // (the owner: "비상 사용이 지금 설정>AI 규칙에 들어가 있는데 규칙과 관련된 게 아니기
            // 때문에 엄격모드에 넣어줘").
            Section::Protection => {
                self.protection_ui(ui, protected, protection, scheduled, sync);
                self.strict_hours_ui(
                    ui,
                    &snapshot,
                    protected,
                    cheat_now.as_ref().map(|cheat_now| cheat_now.planner),
                );
                // Used only in strict mode (the owner: "시스템 > 확인 횟수와 간격도 엄격
                // 모드에서만 적용 되므로 엄격 모드 탭으로 옮기도록").
                self.confirmations_ui(ui, &snapshot, protected);
                self.cheat_ui(ui, &snapshot, protected, cheat_now);
                self.safe_mode_ui(ui, &snapshot);
            }
        }
        self.autosave(ui.ctx());
        self.cheat_request.take()
    }

    /// Show the protection's part of the tab next (from a link elsewhere in the app).
    pub(crate) fn show_protection(&mut self) {
        self.section = Section::Protection;
    }

    /// The protection of the settings: how it works now and how it ends, or turning it on.
    fn protection_ui(
        &mut self,
        ui: &mut egui::Ui,
        protected: bool,
        protection: Option<&agent_api::user_api::ProtectionView>,
        scheduled: Option<&agent_api::user_api::ProtectionView>,
        sync: Option<&agent_api::user_api::SyncStatus>,
    ) {
        crate::style::section(ui, "엄격 모드");
        if protected {
            let numbers = self.numbers_in_force();
            let every = interval_text(numbers.settings_interval_seconds());
            ui.label(format!(
                "엄격 모드가 켜져 있습니다. 규칙을 더 엄격하게 만드는 변경은 바로 적용됩니다. 느슨하게 \
                 만드는 변경이 있는 항목은 통째로 예약되고, {every} 뒤부터 \"이 업데이트가 정말 맞나요?\"라는 질문이 옵니다. \
                 {every} 간격으로 {}번 연속 \"예\"라고 답하면 적용되고, 한 번이라도 \"아니요\"라고 \
                 답하면 거절됩니다. 이 횟수와 간격은 아래 \"확인 횟수와 간격\"에서 바꿉니다.",
                numbers.settings_times()
            ));
            self.unlock_ui(ui, protection, sync, false);
        } else if let Some(paused) = scheduled.filter(|scheduled| scheduled.paused_at.is_some()) {
            self.paused_ui(ui, paused, sync);
        } else if let Some(scheduled) = scheduled {
            self.scheduled_ui(ui, scheduled);
        } else {
            self.protect_ui(ui, sync);
        }
    }

    /// Safe mode: whether it is a way around this program, a button that shuts it (anyone, a
    /// stricter change) and one that opens it again (only with an administrator's approval).
    /// The owner: "설정에 안전모드 끄기버튼과 키기 버튼을 만들어주고. 키기 버튼은 관리자 권한이
    /// 있을 때만 동작하게 만들어 줄래?"
    fn safe_mode_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
        if let Some(receiver) = &self.safe_mode_waiting {
            match receiver.try_recv() {
                Ok(answer) => {
                    self.safe_mode_message = Some(answer);
                    self.safe_mode_waiting = None;
                    // Read the state again at once.
                    self.fetched_at = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.safe_mode_waiting = None;
                }
            }
        }
        let busy = self.safe_mode_waiting.is_some();
        crate::style::section(ui, "안전 모드");
        ui.label(
            "안전 모드는 Windows를 최소한의 드라이버와 서비스로만 켜는 방식입니다. 막지 않으면 이 \
             프로그램은 안전 모드에서 동작하지 않으므로, 안전 모드로 켜면(예: shutdown /r /o 뒤의 \
             문제 해결 → 고급 옵션 → 시작 설정) 모든 차단을 피할 수 있습니다.",
        );
        match snapshot.safe_mode_blocked {
            Some(true) => {
                ui.colored_label(
                    GREEN,
                    "지금: 막혀 있습니다. 안전 모드로 켜도 이 프로그램이 동작합니다.",
                );
            }
            Some(false) => {
                ui.colored_label(
                    RED,
                    "지금: 열려 있습니다. 안전 모드로 켜면 이 프로그램이 동작하지 않습니다.",
                );
            }
            None => {
                ui.colored_label(
                    YELLOW,
                    "지금: 이 PC에서는 알 수 없습니다(Windows에서만 확인).",
                );
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !busy && !self.safe_mode_confirm,
                    egui::Button::new("안전 모드 끄기(막기)"),
                )
                .on_hover_text("누구나 바로 할 수 있습니다. 규칙을 더 엄격하게 만드는 변경입니다.")
                .clicked()
            {
                self.safe_mode_confirm = true;
            }
            if ui
                .add_enabled(!busy, egui::Button::new("안전 모드 켜기(다시 열기)"))
                .on_hover_text("Windows의 관리자 승인 창에서 관리자 계정으로 승인해야 동작합니다.")
                .clicked()
            {
                let (sender, receiver) = std::sync::mpsc::channel();
                let context = ui.ctx().clone();
                thread::spawn(move || {
                    let _ = sender.send(crate::elevate::run_safe_mode_open());
                    context.request_repaint();
                });
                self.safe_mode_waiting = Some(receiver);
                self.safe_mode_message = Some(Ok(
                    "관리자 승인 창에서 관리자 계정으로 승인하면 안전 모드가 다시 열립니다.".into(),
                ));
            }
            if busy {
                ui.spinner();
            }
        });
        ui.small(
            "끄기는 누구나 바로 할 수 있습니다. 켜기는 Windows의 관리자 승인 창에서 관리자 계정의 \
             비밀번호로 승인해야 동작합니다.",
        );
        if self.safe_mode_confirm {
            ui.group(|ui| {
                ui.colored_label(
                    RED,
                    "안전 모드를 막으면 Windows 복구 환경도 꺼져서 \"이 PC 초기화\", 시스템 복원, 자동 \
                     복구를 쓸 수 없습니다. Windows가 고장 나면 관리자가 Windows 설치 USB로 \
                     복구해야 합니다. 그리고 이 프로그램이 안전 모드에서도 동작하게 됩니다. \
                     막을까요?",
                );
                ui.horizontal(|ui| {
                    if ui.button("막기").clicked() {
                        self.safe_mode_confirm = false;
                        let (sender, receiver) = std::sync::mpsc::channel();
                        let session = self.session;
                        let context = ui.ctx().clone();
                        thread::spawn(move || {
                            let answer = call_value(session, "block_safe_mode", json!({}))
                                .map_err(|error| error.to_string())
                                .and_then(|reply| safe_mode_block_message(&reply));
                            let _ = sender.send(answer);
                            context.request_repaint();
                        });
                        self.safe_mode_waiting = Some(receiver);
                        self.safe_mode_message = Some(Ok("안전 모드를 막는 중입니다…".into()));
                    }
                    if ui.button("취소").clicked() {
                        self.safe_mode_confirm = false;
                    }
                });
            });
        }
        match &self.safe_mode_message {
            Some(Ok(message)) => {
                ui.label(message);
            }
            Some(Err(message)) => {
                ui.colored_label(RED, message);
            }
            None => {}
        }
    }

    /// A protection set to start later: when, how it will end, and cancelling it.
    /// How long a pause lasts, chosen before pausing.
    fn pause_minutes_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("일시 정지할 시간(분)");
            ui.add(egui::DragValue::new(&mut self.pause_minutes).range(
                machine::settings::MIN_PAUSE_MINUTES..=machine::settings::MAX_PAUSE_MINUTES,
            ));
            ui.small(pause_length_text(self.pause_minutes));
        });
    }

    /// A paused protection: when it turns on again by itself, a button to turn it on now (a
    /// stricter change), and the way to turn it off for good.
    fn paused_ui(
        &mut self,
        ui: &mut egui::Ui,
        paused: &agent_api::user_api::ProtectionView,
        sync: Option<&agent_api::user_api::SyncStatus>,
    ) {
        let again = paused.since.map_or(String::new(), local_moment);
        crate::style::notice(
            ui,
            crate::style::Tone::Warning,
            format!(
                "엄격 모드가 일시 정지되어 있습니다. {again}에 같은 방법으로 저절로 다시 켜집니다. \
                 그때까지는 설정 단계라서 어떤 변경이든 바로 적용됩니다."
            ),
        );
        if ui.button("지금 다시 켜기").clicked() {
            match call_value(self.session, "settings_resume", json!({})) {
                Ok(_) => {
                    self.message = "엄격 모드를 다시 켰습니다.".to_string();
                    self.fetched_at = None;
                }
                Err(error) => self.error = error,
            }
        }
        self.unlock_ui(ui, Some(paused), sync, true);
    }

    fn scheduled_ui(&mut self, ui: &mut egui::Ui, scheduled: &agent_api::user_api::ProtectionView) {
        let start = scheduled
            .since
            .map(|since| {
                since
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        crate::style::notice(
            ui,
            crate::style::Tone::Warning,
            format!(
                "엄격 모드가 {start}에 켜집니다. 그때까지는 설정 단계라서 변경이 바로 적용되고, \
                 예약을 취소할 수 있습니다."
            ),
        );
        let ends = match scheduled.kind.as_str() {
            "until" => scheduled.until.map_or(String::new(), |until| {
                format!(
                    "{}까지 끌 수 없습니다",
                    until.with_timezone(&Local).format("%Y-%m-%d %H:%M")
                )
            }),
            "permanent" => "프로그램 안에서는 끌 수 없습니다".to_string(),
            "administrator" => "관리자 권한으로 끕니다".to_string(),
            "password" => "비밀번호로 끕니다".to_string(),
            _ => String::new(),
        };
        ui.label(format!("끄는 방법: {ends}"));
        if ui.button("예약 취소").clicked() {
            match call_value(self.session, "settings_protect_cancel", json!({})) {
                Ok(_) => {
                    self.message = "엄격 모드 예약을 취소했습니다.".to_string();
                    self.fetched_at = None;
                }
                Err(error) => self.error = error,
            }
        }
    }

    /// When the protection being chosen starts: `None` for a start that does not read.
    fn protect_start(&self) -> Option<DateTime<Utc>> {
        if !self.protect_later {
            return Some(Utc::now());
        }
        let day = task_planner::parse_deadline(&self.protect_start_day, Local::now().date_naive())?;
        let clock = crate::todo::parse_clock(&self.protect_start_clock)?;
        day.and_time(clock)
            .and_local_timezone(Local)
            .earliest()
            .map(|start| start.with_timezone(&Utc))
            .filter(|start| *start > Utc::now())
    }

    /// The confirmation numbers in force (the defaults until the settings are fetched).
    pub(crate) fn numbers_in_force(&self) -> Confirmations {
        self.latest
            .as_ref()
            .map(|snapshot| {
                from_value::<PlannerConfig>(snapshot.files.get("planner").unwrap_or(&Value::Null))
                    .confirmations
            })
            .unwrap_or_default()
    }

    /// The settings as last fetched (fetched again when due), for the Statistics tab.
    pub(crate) fn latest_snapshot(&mut self) -> Option<SettingsSnapshot> {
        self.refresh();
        self.latest.clone()
    }

    fn refresh(&mut self) {
        if self
            .fetched_at
            .is_some_and(|fetched_at| fetched_at.elapsed() < REFRESH)
        {
            return;
        }
        self.fetched_at = Some(Instant::now());
        match call_value(self.session, "settings_get", json!({}))
            .and_then(|reply| serde_json::from_value(reply).map_err(|error| error.to_string()))
        {
            Ok(snapshot) => {
                // The files changed (an update applied, a to-do added, another program): go on
                // from what is true now, keeping the user's own edits.
                if let Some(drafts) = &self.drafts {
                    if without_timestamps(loaded_values(&snapshot))
                        != without_timestamps(drafts.loaded.clone())
                    {
                        let edits = user_edits(drafts, true);
                        self.drafts = Some(drafts_from(&snapshot, &edits));
                    }
                }
                self.latest = Some(snapshot);
                self.error.clear();
            }
            Err(error) => self.error = error,
        }
    }

    /// Setup: changes take effect at once until the user protects the settings.
    fn protect_ui(&mut self, ui: &mut egui::Ui, sync: Option<&agent_api::user_api::SyncStatus>) {
        crate::style::notice(
            ui,
            crate::style::Tone::Warning,
            "설정 단계(엄격 모드를 켜기 전): 변경이 바로 적용되고, 이 PC를 쓰는 누구나 설정을 바꿀 수 \
             있습니다.",
        );
        let numbers = self.numbers_in_force();
        ui.label(format!(
            "모두 정했으면 엄격 모드를 켜세요. 그 뒤로는 규칙을 더 엄격하게 만드는 변경만 바로 \
             적용되고, 그 밖의 변경은 {} 간격으로 {}번 확인해야 적용됩니다(횟수와 간격은 \
             아래 \"확인 횟수와 간격\"에서 바꿉니다). 엄격 모드를 끄면 설정 단계로 돌아가고, \
             걸린 차단도 모두 풀립니다.",
            interval_text(numbers.settings_interval_seconds()),
            numbers.settings_times()
        ));
        ui.label("엄격 모드를 언제 켤지 고르세요.");
        ui.radio_value(&mut self.protect_later, false, "지금");
        ui.radio_value(
            &mut self.protect_later,
            true,
            "정한 때에(그때까지는 설정 단계이고, 예약을 취소할 수 있습니다)",
        );
        if self.protect_later {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.protect_start_day)
                        .desired_width(110.0)
                        .hint_text("오늘, 내일, 11/20"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.protect_start_clock)
                        .desired_width(110.0)
                        .hint_text("08:00, 오전 8시"),
                );
                for hours in [1, 3] {
                    if ui.small_button(format!("{hours}시간 뒤")).clicked() {
                        let start = Local::now() + chrono::Duration::hours(hours);
                        self.protect_start_day = start.format("%Y-%m-%d").to_string();
                        self.protect_start_clock = start.format("%H:%M").to_string();
                    }
                }
                // The nearest 8 o'clock: today's before it, tomorrow's after it (the owner:
                // "다음 날 8시 예약 보다는 가장 가까운 8시 예약으로 해줘 새벽에도 가까운 8시로
                // 예약할 수 있게").
                let now = Local::now().naive_local();
                let morning = nearest_morning_day(now);
                let label = if morning == now.date() {
                    "오늘 아침 8시"
                } else {
                    "내일 아침 8시"
                };
                if ui.small_button(label).clicked() {
                    self.protect_start_day = morning.format("%Y-%m-%d").to_string();
                    self.protect_start_clock = "08:00".to_string();
                }
            });
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                match self.protect_start() {
                    Some(start) => {
                        let local = start.with_timezone(&Local);
                        let weekday = ["월", "화", "수", "목", "금", "토", "일"]
                            [local.weekday().num_days_from_monday() as usize];
                        ui.small(format!(
                            "{} ({weekday}) {}에 켜집니다. 이 시각이 되면 동기화한 모든 PC에서 저절로 \
                             켜집니다.",
                            local.format("%Y-%m-%d"),
                            local.format("%H:%M")
                        ))
                    }
                    None => ui.colored_label(
                        RED,
                        "날짜나 시각을 읽지 못했거나 이미 지난 때입니다. 날짜는 내일, 11/20처럼, 시각은 \
                         08:00, 오전 8시처럼 적으세요.",
                    ),
                };
            });
        }
        ui.label(
            "엄격 모드를 어떻게 끄거나 일시 정지할 수 있게 할지 고르세요. 둘 다 같은 방법(관리자 \
             권한이나 비밀번호)이 있어야 합니다.",
        );
        ui.radio_value(
            &mut self.protect_kind,
            ProtectKind::Administrator,
            "관리자 권한: Windows가 관리자 승인을 물을 때 승인할 수 있어야 끌 수 있습니다",
        );
        // With sync: which computers' administrators. This computer by default, since the one
        // choosing is here; never "any computer", or a computer registered later could end it.
        if let (ProtectKind::Administrator, Some(sync)) = (self.protect_kind, sync) {
            if !self.protect_admin_device_chosen {
                self.protect_admin_devices.insert(sync.device_id.clone());
                self.protect_admin_device_chosen = true;
            }
            let mut ids: Vec<String> = sync.devices.iter().map(|(id, _)| id.clone()).collect();
            if !ids.contains(&sync.device_id) {
                ids.insert(0, sync.device_id.clone());
            }
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("어느 컴퓨터의 관리자가 끌 수 있나(하나 이상)");
            });
            for id in ids {
                let label = device_label(sync, &id);
                let mut chosen = self.protect_admin_devices.contains(&id);
                ui.horizontal(|ui| {
                    ui.add_space(32.0);
                    if ui.checkbox(&mut chosen, label).changed() {
                        if chosen {
                            self.protect_admin_devices.insert(id.clone());
                        } else {
                            self.protect_admin_devices.remove(&id);
                        }
                    }
                });
            }
            ui.indent("admin_devices_note", |ui| {
                ui.small(
                    "고른 컴퓨터에서만, 그 컴퓨터의 관리자 승인으로 끌 수 있습니다. 끄면 모든 \
                     컴퓨터에서 꺼집니다. 나중에 컴퓨터를 넣는 것은 예약되어 확인 질문을 거치고, \
                     빼는 것은 바로 됩니다. 고른 컴퓨터는 서버가 기기 목록에서 지우지 않습니다.",
                );
            });
        }
        ui.radio_value(
            &mut self.protect_kind,
            ProtectKind::Password,
            "비밀번호: 지금 정하는 비밀번호를 넣어야 끌 수 있습니다",
        );
        if self.protect_kind == ProtectKind::Password {
            egui::Grid::new("protect_password").show(ui, |ui| {
                ui.label("비밀번호");
                ui.add(egui::TextEdit::singleline(&mut self.protect_password).password(true));
                ui.end_row();
                ui.label("한 번 더");
                ui.add(egui::TextEdit::singleline(&mut self.protect_password_again).password(true));
                ui.end_row();
            });
            ui.small(
                "다른 사람에게 비밀번호를 정하고 갖고 있게 하면, 스스로는 끌 수 없게 됩니다. \
                 비밀번호는 되돌릴 수 없는 값(해시)으로만 저장됩니다.",
            );
        }
        let mode = match self.protect_kind {
            // Without sync: any administrator of this PC (the list fills itself once it syncs).
            ProtectKind::Administrator => match sync {
                Some(_) if self.protect_admin_devices.is_empty() => None,
                Some(_) => Some(json!({
                    "kind": "administrator",
                    "devices": self.protect_admin_devices.iter().collect::<Vec<_>>(),
                })),
                None => Some(json!({ "kind": "administrator", "devices": [] })),
            },
            ProtectKind::Password => {
                let password = self.protect_password.clone();
                (password.chars().count() >= 4 && password == self.protect_password_again)
                    .then(|| json!({ "kind": "password", "password": password }))
            }
        };
        if self.protect_kind == ProtectKind::Password && mode.is_none() {
            ui.small("비밀번호는 4글자 이상이고, 두 칸이 같아야 합니다.");
        }
        if self.protect_kind == ProtectKind::Administrator && mode.is_none() {
            ui.small("끌 수 있는 컴퓨터를 하나 이상 고르세요.");
        }
        ui.checkbox(
            &mut self.confirm_protect,
            "고른 방법이 아니면 엄격 모드를 끌 수 없다는 것을 이해했습니다.",
        );
        let start = self.protect_start();
        let ready = self.confirm_protect && mode.is_some() && start.is_some();
        let button = if self.protect_later {
            "엄격 모드 예약하기"
        } else {
            "엄격 모드 켜기"
        };
        if ui
            .add_enabled(ready, crate::style::primary(button, ready))
            .clicked()
        {
            let starts_at = start.filter(|_| self.protect_later);
            match call_value(
                self.session,
                "settings_protect",
                json!({ "mode": mode, "starts_at": starts_at }),
            ) {
                Ok(_) => {
                    self.confirm_protect = false;
                    self.protect_password.clear();
                    self.protect_password_again.clear();
                    self.fetched_at = None;
                }
                Err(error) => self.error = error,
            }
        }
    }

    /// The computers whose administrator may end the protection in force: take one off at
    /// once (not the last), or ask to add one (scheduled, like every looser change).
    fn admin_devices_ui(
        &mut self,
        ui: &mut egui::Ui,
        listed: &[String],
        sync: Option<&agent_api::user_api::SyncStatus>,
    ) {
        for id in listed {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(match sync {
                    Some(sync) => device_label(sync, id),
                    None => id.clone(),
                });
                if listed.len() > 1
                    && ui
                        .small_button("빼기")
                        .on_hover_text(
                            "이 컴퓨터의 관리자는 더는 끌 수 없게 됩니다. 바로 적용됩니다.",
                        )
                        .clicked()
                {
                    match call_value(
                        self.session,
                        "protection_admin_remove",
                        json!({ "device": id }),
                    ) {
                        Ok(_) => {
                            self.message = format!("\"{id}\"의 관리자는 이제 끌 수 없습니다.");
                            self.fetched_at = None;
                        }
                        Err(error) => self.error = error,
                    }
                }
            });
        }
        let Some(sync) = sync else {
            return;
        };
        let others: Vec<String> = sync
            .devices
            .iter()
            .map(|(id, _)| id.clone())
            .filter(|id| !listed.contains(id))
            .collect();
        if others.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let shown = self
                .admin_device_to_add
                .as_deref()
                .map_or("넣을 컴퓨터".to_string(), |id| device_label(sync, id));
            egui::ComboBox::from_id_salt("admin_device_to_add")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for id in &others {
                        ui.selectable_value(
                            &mut self.admin_device_to_add,
                            Some(id.clone()),
                            device_label(sync, id),
                        );
                    }
                });
            let chosen = self.admin_device_to_add.clone();
            if ui
                .add_enabled(chosen.is_some(), egui::Button::new("넣기(예약)"))
                .on_hover_text("끌 수 있는 컴퓨터를 늘리는 것은 느슨한 변경이라 확인 질문을 거쳐 적용됩니다.")
                .clicked()
            {
                if let Some(id) = chosen {
                    match call_value(self.session, "protection_admin_add", json!({ "device": id })) {
                        Ok(_) => {
                            self.message = format!(
                                "\"{id}\"를 넣는 것을 예약했습니다. 확인 질문에 정해진 횟수만큼 \"예\"라고 \
                                 답하면 적용됩니다."
                            );
                            self.admin_device_to_add = None;
                            self.fetched_at = None;
                        }
                        Err(error) => self.error = error,
                    }
                }
            }
        });
    }

    /// How the protection in force (or paused, `paused`) may end, the way to end it, and the
    /// way to pause it (not while paused): turned on again by itself after the minutes chosen
    /// (the owner: "엄격모드 끄기옵션과 함꼐 엄격 모드 일시 정지 옵션을 만들어").
    fn unlock_ui(
        &mut self,
        ui: &mut egui::Ui,
        protection: Option<&agent_api::user_api::ProtectionView>,
        sync: Option<&agent_api::user_api::SyncStatus>,
        paused: bool,
    ) {
        let Some(protection) = protection else {
            return;
        };
        let mut unlock: Option<Value> = None;
        let mut pause: Option<Value> = None;
        match protection.kind.as_str() {
            "until" => {
                let until = protection.until.unwrap_or_else(Utc::now);
                if Utc::now() < until {
                    ui.label(format!(
                        "기간을 정한 엄격 모드입니다. {}까지는 끌 수 없습니다.",
                        until.with_timezone(&Local).format("%Y-%m-%d %H:%M")
                    ));
                } else if ui.button("기간이 끝났습니다: 엄격 모드 끄기").clicked() {
                    unlock = Some(json!({}));
                }
            }
            "administrator" => {
                let this_device = sync.map(|sync| sync.device_id.clone());
                let listed = &protection.devices;
                let here = listed.is_empty()
                    || this_device
                        .as_ref()
                        .is_some_and(|device| listed.contains(device));
                if listed.is_empty() {
                    ui.label(
                        "관리자 권한으로 끄는 엄격 모드입니다. Windows의 관리자 승인 창에서 승인해야 \
                         꺼집니다. 이 PC가 동기화를 시작하면, 그때 등록된 컴퓨터들의 관리자만 끌 수 \
                         있게 됩니다.",
                    );
                } else {
                    ui.label(
                        "관리자 권한으로 끄는 엄격 모드입니다. 아래 컴퓨터에서, 그 컴퓨터의 관리자 \
                         승인으로만 끌 수 있습니다. 끄면 모든 컴퓨터에서 꺼집니다.",
                    );
                    self.admin_devices_ui(ui, listed, sync);
                }
                let mut elevated: Option<Option<i64>> = None;
                if here && !paused {
                    self.pause_minutes_ui(ui);
                }
                if here {
                    ui.horizontal(|ui| {
                        if ui.button("관리자 권한으로 엄격 모드 끄기").clicked() {
                            elevated = Some(None);
                        }
                        if !paused && ui.button("관리자 권한으로 일시 정지").clicked() {
                            elevated = Some(Some(self.pause_minutes));
                        }
                    });
                }
                if let Some(pause_minutes) = elevated {
                    match crate::elevate::run_settings_unlock(pause_minutes) {
                        Ok(()) => {
                            self.message = match pause_minutes {
                                Some(minutes) => format!(
                                    "관리자 승인 창에서 승인하면 몇 초 안에 엄격 모드가 일시 정지되고, \
                                     {}에 저절로 다시 켜집니다.",
                                    pause_end_text(minutes)
                                ),
                                None => "관리자 승인 창에서 승인하면 몇 초 안에 엄격 모드가 꺼집니다."
                                    .into(),
                            };
                            self.fetched_at = None;
                        }
                        Err(error) => self.error = error,
                    }
                }
                if !here {
                    ui.small("이 컴퓨터는 목록에 없어서 여기서는 끌 수 없습니다.");
                }
            }
            "password" => {
                ui.label("비밀번호로 끄는 엄격 모드입니다. 엄격 모드를 켤 때 정한 비밀번호를 넣으면 꺼집니다.");
                if !paused {
                    self.pause_minutes_ui(ui);
                }
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.unlock_password).password(true));
                    if ui.button("엄격 모드 끄기").clicked() {
                        unlock = Some(json!({ "password": self.unlock_password }));
                    }
                    if !paused && ui.button("일시 정지").clicked() {
                        pause = Some(json!({
                            "password": self.unlock_password,
                            "minutes": self.pause_minutes,
                        }));
                    }
                });
            }
            _ => {
                ui.label("영구 엄격 모드입니다. 프로그램 안에서는 끌 수 없습니다.");
            }
        }
        if protection.kind != "permanent" {
            ui.small(if paused {
                "엄격 모드를 끄면 다시 켜지지 않습니다."
            } else {
                "엄격 모드를 끄거나 일시 정지하면 설정 단계로 돌아가고, 걸린 차단도 모두 풀리고, \
                 예약된 업데이트도 바로 적용됩니다. 일시 정지는 정한 시간이 지나면 같은 방법으로 \
                 저절로 다시 켜집니다."
            });
        }
        if let Some(params) = pause {
            let minutes = self.pause_minutes;
            match call_value(self.session, "settings_pause", params) {
                Ok(_) => {
                    self.unlock_password.clear();
                    self.message = format!(
                        "엄격 모드를 일시 정지했습니다. {}에 저절로 다시 켜집니다. 걸린 차단도 모두 \
                         풀었습니다.",
                        pause_end_text(minutes)
                    );
                    self.fetched_at = None;
                }
                Err(error) => self.error = error,
            }
        }
        if let Some(params) = unlock {
            match call_value(self.session, "settings_unprotect", params) {
                Ok(_) => {
                    self.unlock_password.clear();
                    self.message = "엄격 모드를 껐습니다. 걸린 차단도 모두 풀었습니다.".into();
                    self.fetched_at = None;
                }
                Err(error) => self.error = error,
            }
        }
    }

    // --- AI connection ------------------------------------------------------------------

    fn connection_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        crate::style::section(ui, "Anthropic API 키");
        if let Some(drafts) = &mut self.drafts {
            let config = &mut drafts.ai_focus;
            let saved = config.api_key.trim();
            if saved.is_empty() {
                crate::style::notice(
                    ui,
                    crate::style::Tone::Error,
                    "키가 없습니다. AI가 아무것도 판정하거나 고르지 못합니다.",
                );
            } else {
                let tail: String = saved
                    .chars()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                ui.label(format!("키가 있습니다(…{tail})."));
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_key)
                        .password(!self.show_key)
                        .hint_text("새 키를 붙여 넣으세요")
                        .desired_width(300.0),
                );
                ui.checkbox(&mut self.show_key, "보이기");
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.new_key.trim().is_empty(),
                        egui::Button::new("이 키 쓰기"),
                    )
                    .clicked()
                {
                    config.api_key = self.new_key.trim().to_string();
                    self.new_key.clear();
                }
                if ui
                    .add_enabled(!config.api_key.is_empty(), egui::Button::new("키 지우기"))
                    .clicked()
                {
                    config.api_key.clear();
                }
                if ui
                    .add_enabled(!config.api_key.is_empty(), egui::Button::new("키 확인"))
                    .clicked()
                {
                    let (key, model, result) = (
                        config.api_key.clone(),
                        config.model.clone(),
                        Arc::clone(&self.key_check),
                    );
                    *result.lock() = "확인하는 중…".into();
                    thread::spawn(move || {
                        let answer = match ai_client::claude::ClaudeClient::new(key, model).check()
                        {
                            Ok(()) => "✔ 키가 동작합니다(모델 목록만 읽었으므로 비용이 들지 \
                                           않았습니다)."
                                .into(),
                            Err(error) => format!("키가 받아들여지지 않았습니다: {error}"),
                        };
                        *result.lock() = answer;
                    });
                }
            });
            let check = self.key_check.lock().clone();
            if !check.is_empty() {
                ui.small(check);
            }
            ui.small("키는 자동 임시 저장에 남기지 않습니다. \"이 키 쓰기\" 뒤에 바로 \"적용\"을 누르세요.");
        }
        self.block_bar(ui, &API_KEY, snapshot, protected);

        crate::style::section(ui, "모델");
        if let Some(drafts) = &mut self.drafts {
            // A choice, not a typed name: no typos, no made-up model. The agent refreshes the
            // list from the Models API once a week, and checks a new model before applying.
            let catalog = &snapshot.models;
            let label_of = |model_id: &str| {
                catalog
                    .models
                    .iter()
                    .find(|model| model.id == model_id)
                    .filter(|model| !model.display_name.is_empty())
                    .map_or(model_id.to_string(), |model| {
                        format!("{} ({})", model.display_name, model.id)
                    })
            };
            egui::Grid::new("model_levels")
                .num_columns(3)
                .show(ui, |ui| {
                    for (label, use_for, value, salt) in [
                        (
                            "강한 모델",
                            "할 일 고르기, 모든 심사, 창 검사의 마지막 확인",
                            &mut drafts.ai_focus.model,
                            "strong_model_choice",
                        ),
                        (
                            "중간 모델",
                            "약한 모델이 딴짓으로 본 창을 다시 검사",
                            &mut drafts.ai_focus.medium_model,
                            "medium_model_choice",
                        ),
                        (
                            "약한 모델",
                            "모든 창의 첫 검사, 프로그램 사용 규칙 고르기",
                            &mut drafts.ai_focus.weak_model,
                            "weak_model_choice",
                        ),
                    ] {
                        ui.label(label);
                        egui::ComboBox::from_id_salt(salt)
                            .width(320.0)
                            .selected_text(label_of(value))
                            .show_ui(ui, |ui| {
                                for model_id in catalog.choices(value) {
                                    let label = label_of(&model_id);
                                    ui.selectable_value(value, model_id, label);
                                }
                            });
                        ui.small(use_for);
                        ui.end_row();
                    }
                });
            // How much the AI thinks: more thinking judges better, costs more and takes longer.
            let effort_label = |level: &str| match level {
                "low" => "low(가장 적게, 빠르고 쌈)".to_string(),
                "medium" => "medium(보통)".to_string(),
                "high" => "high(많이)".to_string(),
                "xhigh" => "xhigh(아주 많이)".to_string(),
                "max" => "max(최대, 가장 느리고 비쌈)".to_string(),
                other => other.to_string(),
            };
            for (label, value, salt) in [
                (
                    "창 검사의 노력",
                    &mut drafts.ai_focus.check_effort,
                    "check_effort_choice",
                ),
                (
                    "그 밖의 판단의 노력(할 일 고르기와 심사, 접근 요청)",
                    &mut drafts.ai_focus.decision_effort,
                    "decision_effort_choice",
                ),
            ] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(salt)
                        .selected_text(effort_label(value))
                        .show_ui(ui, |ui| {
                            for level in ai_window_check::EFFORT_LEVELS {
                                ui.selectable_value(value, level.to_string(), effort_label(level));
                            }
                        });
                });
            }
            ui.small(
                "노력은 AI가 답하기 전에 얼마나 생각할지입니다. 높을수록 판단이 꼼꼼해지지만, 생각한 \
                 만큼 출력 토큰 비용이 들고 답이 늦어집니다. 창 검사는 자주 일어나므로 낮게 두는 편이 \
                 비용에 좋습니다.",
            );
            ui.small(
                "창 검사는 약한 모델, 중간 모델, 강한 모델 순서로 묻습니다. 앞 모델이 딴짓으로 본 창만 다음 \
                 모델이 다시 보므로, 세 모델이 모두 딴짓으로 봐야 막힙니다. 약한 모델은 창을 검사할 때마다 \
                 쓰이므로 비싼 모델을 고르면 비용이 크게 늘어납니다. 이어지는 두 단계에 같은 모델을 고르면 \
                 한 번만 묻습니다. 창 검사는 할 일 문장과 지금 할 일의 남은 단계를 보고 판단하므로, 단계를 \
                 고치면 몇 초 뒤부터 새 단계로 판단합니다.",
            );
            match (catalog.fetched_at, catalog.error.is_empty()) {
                (Some(fetched_at), _) => {
                    ui.small(format!(
                        "모델 목록은 Anthropic의 모델 API에서 {}에 받았습니다. 일주일마다 다시 받습니다. \
                         적용하면 그 모델이 있는지 먼저 확인합니다.",
                        fetched_at.with_timezone(&chrono::Local).format("%Y-%m-%d")
                    ));
                }
                (None, true) => {
                    ui.small(
                        "아직 모델 목록을 받지 못해서 기본 목록을 보여 줍니다. API 키가 동작하면 몇 분 안에 \
                         목록을 받습니다.",
                    );
                }
                (None, false) => {
                    ui.small(format!(
                        "모델 목록을 받지 못해서 기본 목록을 보여 줍니다({}).",
                        catalog.error
                    ));
                }
            }
        }
        self.block_bar(ui, &MODEL, snapshot, protected);

        crate::style::section(ui, "AI 하루 예산");
        if let Some(drafts) = &mut self.drafts {
            ui.horizontal(|ui| {
                ui.label("AI 검사의 하루 예산(USD, 0 = 제한 없음)");
                ui.add(
                    egui::DragValue::new(&mut drafts.ai_focus.daily_budget_usd)
                        .speed(0.05)
                        .range(0.0..=1000.0),
                );
            });
        }
        self.block_bar(ui, &BUDGET, snapshot, protected);
        ui.small("지금까지 쓴 AI 사용량은 통계 탭에 있습니다.");
    }

    // --- rules for the AI ---------------------------------------------------------------

    fn rules_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        crate::style::section(ui, "생활 규칙");
        ui.label(
            "AI의 모든 결정(지금 할 일 고르기, 변경 요청 심사, 완료 보고 심사, 할 일 변경 심사)이 따르는 규칙입니다. \
             약속 심사는 이 규칙을 보지 않고 아래의 약속 규칙만 따릅니다. 할 일 목록을 바꾸는 심사에서는 시간에 관한 규칙(잠자는 시간 등)을 거절의 이유로 쓰지 \
             않습니다. 할 일을 적는 것은 그 일을 지금 하는 것이 아니기 때문입니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            ui.add(
                egui::TextEdit::multiline(&mut drafts.planner.life_rules)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "예: 평일 18시 전에는 게임과 영상을 할당하지 않는다. 2시간 일하면 20분 쉰다.",
                    ),
            );
        }
        self.block_bar(ui, &LIFE_RULES, snapshot, protected);

        crate::style::section(ui, "약속 규칙");
        ui.label(
            "약속은 정해진 시간에 하던 일을 밀어내고, 그동안 다른 일을 받지 않습니다. 그래서 일을 피하는 데 \
             쓰일 수 있습니다. 사용자가 약속을 추가하면 AI가 이 규칙에 따라 받을지 정합니다. 약속은 다른 사람과 \
             맞추는 것이므로 생활 규칙은 보지 않습니다. 약속에도 지킬 것이 있으면 여기에 적으세요.",
        );
        if let Some(drafts) = &mut self.drafts {
            ui.add(
                egui::TextEdit::multiline(&mut drafts.planner.appointment_rules)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "예: 게임이나 영상 보기는 약속으로 받지 않는다. 평일 18시 전의 약속은 수업, 병원, \
                         일 관련만 받는다. 약속 하나는 3시간을 넘지 않는다.",
                    ),
            );
        }
        self.block_bar(ui, &APPOINTMENT_RULES, snapshot, protected);

        // The owner: "할일 추가, 고치기, 지우기 심사 설정 제목을 \"심사 범위 설정\"으로 고쳐줘".
        crate::style::section(ui, "심사 범위 설정");
        ui.label(
            "엄격 모드에서 할 일을 추가하거나 고치거나 지울 때, 약속을 추가하거나 지울 때, 그리고 \
             할 일이나 약속을 끝냈다고 할 때 AI가 받을지 심사하게 할 수 있습니다. 종류마다 따로 \
             정합니다. 심사하지 않는 종류의 변경과 완료 보고는 엄격 모드에서도 바로 적용됩니다. 할 일의 심사를 켜면 그 종류의 규칙을 적는 칸이 \
             나옵니다. 규칙은 그 종류의 심사에서만 쓰이고, 생활 규칙과 함께 AI가 반드시 따릅니다. \
             약속 추가와 지우기의 심사는 위의 약속 규칙을 따릅니다. 엄격 모드에서 심사를 켜는 것은 바로 적용되고, \
             끄는 것은 예약됩니다.",
        );
        let kinds: [(TodoReviewKind, &str, &Block, &str); 3] = [
            (
                TodoReviewKind::Add,
                "할 일 추가를 AI가 심사하기",
                &TODO_ADD_REVIEW,
                "예: 게임과 영상 보기는 할 일로 받지 않는다. 마감이 없는 할 일은 중요도를 3보다 높게 받지 않는다.",
            ),
            (
                TodoReviewKind::Edit,
                "할 일 고치기를 AI가 심사하기",
                &TODO_EDIT_REVIEW,
                "예: 마감을 늦추는 변경은 이유가 분명할 때만 받는다. 예상 시간을 줄이는 변경은 받지 않는다.",
            ),
            (
                TodoReviewKind::Remove,
                "할 일 지우기를 AI가 심사하기",
                &TODO_REMOVE_REVIEW,
                "예: 마감이 있는 할 일은 끝냈거나 취소된 경우에만 지운다.",
            ),
        ];
        for (kind, title, block, hint) in kinds {
            ui.add_space(6.0);
            if let Some(drafts) = &mut self.drafts {
                let planner = &mut drafts.planner;
                let (switch, rules) = match kind {
                    TodoReviewKind::Add => {
                        (&mut planner.todo_reviews.add, &mut planner.todo_add_rules)
                    }
                    TodoReviewKind::Edit => {
                        (&mut planner.todo_reviews.edit, &mut planner.todo_edit_rules)
                    }
                    TodoReviewKind::Remove => (
                        &mut planner.todo_reviews.remove,
                        &mut planner.todo_remove_rules,
                    ),
                };
                ui.checkbox(switch, title);
                if *switch {
                    ui.indent(block.id, |ui| {
                        ui.label("규칙(비워 두면 생활 규칙과 지시문만 따릅니다)");
                        ui.add(
                            egui::TextEdit::multiline(rules)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .hint_text(hint),
                        );
                    });
                } else {
                    ui.small("꺼져 있습니다: 엄격 모드에서도 AI 심사 없이 바로 적용됩니다.");
                }
            }
            self.block_bar(ui, block, snapshot, protected);
        }
        // Appointments (the owner: "약속 추가, 제거 시에 AI가 판정할지도 … 설정할 수 있도록")
        // and what is reported done ("약속 혹은 할일의 완료 판정을 할 것인지 역시 …").
        type Switch = fn(&mut task_planner::TodoReviews) -> &mut bool;
        let switches: [(&Block, Switch, &str, &str, &str); 4] = [
            (
                &APPOINTMENT_ADD_REVIEW,
                |reviews| &mut reviews.appointment_add,
                "약속 추가와 고치기를 AI가 심사하기",
                "켜져 있습니다: 약속을 추가하면 AI가 약속 규칙에 따라 받을지 정합니다(엄격 모드가 \
                 아니어도). 고치기는 엄격 모드에서 심사합니다.",
                "꺼져 있습니다: 약속을 추가하거나 고치면 AI 심사 없이 바로 적용됩니다.",
            ),
            (
                &APPOINTMENT_REMOVE_REVIEW,
                |reviews| &mut reviews.appointment_remove,
                "약속 지우기를 AI가 심사하기",
                "켜져 있습니다: 엄격 모드에서 약속을 지우거나 반복하는 약속을 이번만 빼면 AI가 약속 \
                 규칙에 따라 받을지 정합니다.",
                "꺼져 있습니다: 엄격 모드에서도 AI 심사 없이 바로 지워집니다.",
            ),
            (
                &TODO_DONE_REVIEW,
                |reviews| &mut reviews.todo_done,
                "할 일을 끝냈다는 보고를 AI가 심사하기",
                "켜져 있습니다: 엄격 모드에서 \"끝냈다\"나 \"이미 처리했어요\"를 보내면 AI가 적은 글을 \
                 보고 받을지 정합니다. 글에 이어서 할 일이 있으면 AI가 할 일 목록에 넣습니다.",
                "꺼져 있습니다: 엄격 모드에서도 AI 심사 없이 바로 끝낸 것으로 기록됩니다. 적은 글을 보고 \
                 AI가 할 일 목록을 고치는 일도 없습니다.",
            ),
            (
                &APPOINTMENT_DONE_REVIEW,
                |reviews| &mut reviews.appointment_done,
                "약속을 끝냈다는 보고를 AI가 심사하기",
                "켜져 있습니다: 엄격 모드에서 약속을 하는 동안 \"끝냈다\"를 보내면 AI가 적은 글을 보고 \
                 받을지 정합니다.",
                "꺼져 있습니다: 엄격 모드에서도 AI 심사 없이 약속이 바로 끝납니다.",
            ),
        ];
        for (block, switch_of, title, on_text, off_text) in switches {
            ui.add_space(6.0);
            if let Some(drafts) = &mut self.drafts {
                let switch = switch_of(&mut drafts.planner.todo_reviews);
                ui.checkbox(switch, title);
                ui.small(if *switch { on_text } else { off_text });
            }
            self.block_bar(ui, block, snapshot, protected);
        }

        crate::style::section(ui, "프로그램 사용 규칙");
        ui.label(
            "할 일이나 약속의 종류에 따라 창 검사가 따를 규칙입니다. 규칙마다 적용할 때(어떤 \
             일이나 약속에)와 적용할 내용을 적습니다. 일이나 약속이 시작할 때마다 AI가 이 목록에서 \
             맞는 규칙을 고르고, 그동안 창 검사와 접근 요청 심사가 그 규칙을 따릅니다. 사용자가 \
             규칙을 직접 고를 수는 없습니다. 목록을 바꾸면 다음에 시작하는 일부터 새 목록으로 \
             고릅니다(지운 규칙은 바로 효력이 없어집니다).",
        );
        if let Some(drafts) = &mut self.drafts {
            usage_rules_ui(
                ui,
                &mut drafts.planner.usage_rules,
                "예: 취미 생활일 경우",
                "예: 노래 듣는 걸 허용",
            );
        }
        self.block_bar(ui, &USAGE_RULES, snapshot, protected);

        crate::style::section(ui, "프라이버시 요청 규칙");
        ui.label(
            "차단 탭의 프라이버시 요청(이 할 일을 하는 동안 AI가 어떤 앱이나 웹사이트를 보지 않게 \
             해 달라는 요청)을 AI가 심사할 때 따를 규칙입니다. AI는 요청마다 이 글을 모두 읽고, 그 \
             요청에 맞는 규칙을 따릅니다. 비어 있으면 AI가 두 가지를 보고 \
             정합니다. 그 앱이나 웹사이트가 지금 할 일과 분명히 관련 있는지와, 그 안에서 딴짓을 할 수 \
             있는지입니다. 그래서 할 일이 어떤 게임이면 그 게임은 허용되고, Google이나 Instagram처럼 \
             무엇이든 할 수 있는 곳은 거의 거절됩니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            ui.add(
                egui::TextEdit::multiline(&mut drafts.planner.privacy_rules)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "예: 병원이나 상담 일을 할 때는 예약 웹사이트와 메신저를 허용한다. 은행 \
                         웹사이트는 허용하지 않는다.",
                    ),
            );
        }
        self.block_bar(ui, &PRIVACY_RULES, snapshot, protected);

        crate::style::section(ui, "AI 지시문");
        ui.label(
            "플래너의 AI에게 무엇을 어떤 기준으로 판단하라고 알려 주는 글입니다. 정확도를 위해 \
             영어로 씁니다. 비어 있으면 프로그램에 들어 있는 기본 지시문을 씁니다.",
        );
        type Accessor = fn(&mut PlannerConfig) -> &mut String;
        let instructions: Vec<(&str, Accessor, &str, &'static Block)> = vec![
            (
                "지금 할 일과 시간 고르기",
                |planner| &mut planner.instructions.pick,
                PICK_PROMPT,
                &PICK_INSTRUCTION,
            ),
            (
                "완료 보고 심사(끝냈다, 이미 처리했어요, 일이 변경되었어요)",
                |planner| &mut planner.instructions.completion_review,
                COMPLETION_PROMPT,
                &COMPLETION_INSTRUCTION,
            ),
            (
                "하는 일을 바꾸는 요청 심사(급한 일로 바꾸기, 약속 연장)",
                |planner| &mut planner.instructions.change_review,
                REVIEW_PROMPT,
                &REVIEW_INSTRUCTION,
            ),
            (
                "할 일 추가 심사",
                |planner| &mut planner.instructions.todo_add_review,
                TODO_ADD_PROMPT,
                &TODO_ADD_INSTRUCTION,
            ),
            (
                "할 일 고치기 심사",
                |planner| &mut planner.instructions.todo_edit_review,
                TODO_EDIT_PROMPT,
                &TODO_EDIT_INSTRUCTION,
            ),
            (
                "할 일 지우기 심사",
                |planner| &mut planner.instructions.todo_remove_review,
                TODO_REMOVE_PROMPT,
                &TODO_REMOVE_INSTRUCTION,
            ),
            (
                "약속을 받을지 심사",
                |planner| &mut planner.instructions.appointment_review,
                APPOINTMENT_PROMPT,
                &APPOINTMENT_INSTRUCTION,
            ),
            (
                "할 일 연장 요청 심사",
                |planner| &mut planner.instructions.extension_review,
                EXTENSION_PROMPT,
                &EXTENSION_INSTRUCTION,
            ),
        ];
        for (label, accessor, built_in, block) in instructions {
            egui::CollapsingHeader::new(label)
                .id_salt(("instruction", block.id))
                .show(ui, |ui| {
                    if let Some(drafts) = &mut self.drafts {
                        // Before the two were apart, the change review instruction judged the
                        // reports too; an owner's version of it still does while this is empty.
                        let older_own = if block.id == COMPLETION_INSTRUCTION.id {
                            Some(drafts.planner.instructions.change_review.clone())
                        } else {
                            None
                        }
                        .filter(|text| !text.trim().is_empty());
                        let own = accessor(&mut drafts.planner);
                        if let (true, Some(older_own)) = (own.trim().is_empty(), &older_own) {
                            ui.horizontal(|ui| {
                                ui.small(
                                    "비어 있어서, \"하는 일을 바꾸는 요청 심사\"에 고쳐 둔 지시문을 \
                                     씁니다(예전에는 그 지시문이 완료 보고도 심사했습니다).",
                                );
                                if ui.small_button("기본 지시문을 복사해서 고치기").clicked()
                                {
                                    *own = built_in.to_string();
                                }
                            });
                            ui.add(
                                egui::Label::new(egui::RichText::new(older_own).small().weak())
                                    .wrap(),
                            );
                        } else if own.trim().is_empty() {
                            ui.horizontal(|ui| {
                                ui.small("기본 지시문을 씁니다.");
                                if ui.small_button("기본 지시문을 복사해서 고치기").clicked()
                                {
                                    *own = built_in.to_string();
                                }
                            });
                            ui.add(
                                egui::Label::new(egui::RichText::new(built_in).small().weak())
                                    .wrap(),
                            );
                        } else {
                            ui.add(
                                egui::TextEdit::multiline(own)
                                    .desired_rows(10)
                                    .desired_width(f32::INFINITY),
                            );
                        }
                    }
                    self.block_bar(ui, block, snapshot, protected);
                });
        }

        self.reflection_reminder_ui(ui, snapshot, protected);

        // Try the rules on a virtual day (the owner: "AI규칙창 아래에 시뮬레이션 돌려보기를
        // 하나 만들어줄래?").
        let in_force: Option<PlannerConfig> = snapshot
            .files
            .get("planner")
            .and_then(|file| serde_json::from_value(file.clone()).ok());
        let draft = self.drafts.as_ref().map(|drafts| drafts.planner.clone());
        self.simulation
            .ui(ui, self.session, draft.as_ref(), in_force.as_ref());
    }

    /// When the reflection reminder comes (the owner: "돌아보기 알림이 오는 시간과 간격도
    /// 설정할 수 있도록"): every day, week, second week or month, on a weekday or day of the
    /// month, at a time. Only a reminder: it applies at once in strict mode too.
    fn reflection_reminder_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
    ) {
        use task_planner::reflection::ReminderInterval;
        crate::style::section(ui, "돌아보기 알림");
        ui.label(
            "돌아보기 함에 담긴 것이 있으면, 정한 때에 일하기 탭에 \"돌아보기 할 때입니다\"가 나옵니다. \
             함이 비어 있으면 알리지 않습니다. 알림은 규칙이 아니라서 엄격 모드에서도 바로 바뀝니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            let reminder = &mut drafts.planner.reflection_reminder;
            const WEEKDAYS: [&str; 7] = [
                "월요일",
                "화요일",
                "수요일",
                "목요일",
                "금요일",
                "토요일",
                "일요일",
            ];
            ui.horizontal_wrapped(|ui| {
                ui.label("간격");
                for (interval, label) in [
                    (ReminderInterval::Off, "끄기"),
                    (ReminderInterval::Daily, "매일"),
                    (ReminderInterval::Weekly, "매주"),
                    (ReminderInterval::Biweekly, "2주마다"),
                    (ReminderInterval::Monthly, "매달"),
                ] {
                    if ui
                        .radio_value(&mut reminder.interval, interval, label)
                        .clicked()
                        && interval == ReminderInterval::Biweekly
                        && reminder.anchor.is_none()
                    {
                        // Every second week counts from this week.
                        reminder.anchor = Some(Local::now().date_naive());
                    }
                }
            });
            if reminder.interval != ReminderInterval::Off {
                ui.horizontal_wrapped(|ui| {
                    match reminder.interval {
                        ReminderInterval::Weekly | ReminderInterval::Biweekly => {
                            let index = usize::from(reminder.weekday.min(6));
                            egui::ComboBox::from_id_salt("reflection_weekday")
                                .selected_text(WEEKDAYS[index])
                                .show_ui(ui, |ui| {
                                    for (day, name) in WEEKDAYS.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut reminder.weekday,
                                            day as u8,
                                            *name,
                                        );
                                    }
                                });
                        }
                        ReminderInterval::Monthly => {
                            ui.label("매달");
                            ui.add(
                                egui::DragValue::new(&mut reminder.day_of_month)
                                    .range(1..=31)
                                    .suffix("일"),
                            );
                        }
                        _ => {}
                    }
                    ui.label("시각");
                    ui.add(egui::TextEdit::singleline(&mut reminder.time).desired_width(60.0));
                    if chrono::NaiveTime::parse_from_str(reminder.time.trim(), "%H:%M").is_err() {
                        ui.colored_label(RED, "시각은 21:00처럼 적으세요");
                    }
                });
                if reminder.interval == ReminderInterval::Monthly && reminder.day_of_month > 28 {
                    ui.small("그 날이 없는 달에는 그 달의 마지막 날에 알립니다.");
                }
            }
        }
        self.block_bar(ui, &REFLECTION_REMINDER, snapshot, protected);
    }

    /// The strict hours (the owner: "엄격 모드 적용 옵션으로 시간표를 둘 수 있나? 이 시간부터 이
    /// 시간까지는 엄격하게 행동"): all day, or only in the hours listed. Outside them the window
    /// check and the AI's blocks rest; the settings stay protected all day.
    fn strict_hours_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
        planner: Option<&PlannerStatus>,
    ) {
        crate::style::section(ui, "엄격 시간대");
        ui.label(
            "엄격 시간대는 AI의 창 검사와 AI가 건 차단이 지키는 시간입니다. 처음에는 하루 종일입니다. \
             시간대를 정하면, 그 밖의 시간에는 비상 사용처럼 창 검사와 AI가 건 차단이 쉬고, 하던 \
             일은 일시 정지했다가 다음 엄격 시간대에 다시 시작합니다. 설정은 하루 종일 엄격 모드로 \
             보호되므로, 엄격 시간대 밖에서도 규칙을 느슨하게 바꾸면 예약됩니다. 엄격 모드에서 시간대를 \
             늘리는 것은 바로 적용되고, 줄이거나 지우는 것은 예약됩니다.",
        );
        if let Some(view) = planner.map(|planner| &planner.strict_hours) {
            let next = view.next_change.map(crate::timetable::moment_text);
            ui.label(match (view.limited, view.strict_now, next) {
                (false, _, _) => "지금은 하루 종일 엄격 시간대입니다.".to_string(),
                (true, true, Some(next)) => format!("지금은 엄격 시간대입니다. {next}에 끝납니다."),
                (true, true, None) => "지금은 엄격 시간대입니다.".to_string(),
                (true, false, Some(next)) => format!(
                    "지금은 엄격 시간대 밖이라서 창 검사와 AI가 건 차단이 쉽니다. {next}에 다시 \
                     시작합니다."
                ),
                (true, false, None) => {
                    "지금은 엄격 시간대 밖이라서 창 검사와 AI가 건 차단이 쉽니다. 앞으로 일주일 안에 \
                     엄격 시간대가 없습니다."
                        .to_string()
                }
            });
        }
        if let Some(drafts) = &mut self.drafts {
            let hours = &mut drafts.planner.strict_hours;
            ui.radio_value(&mut hours.limited, false, "하루 종일 엄격하게");
            ui.radio_value(&mut hours.limited, true, "아래 시간대에만 엄격하게");
            if hours.limited {
                ui.small(
                    "요일 칸에서 끌면 그 시간이 엄격 시간대가 됩니다. 칸의 위나 아래 가장자리를 끌면 \
                     시작이나 끝이 바뀌고, 가운데를 끌면 다른 시각이나 요일로 옮겨집니다. 칸을 누르면 \
                     시각을 적어서 고치거나, 같은 시간을 다른 요일에도 넣거나, 지울 수 있습니다. 시각은 \
                     15분 단위로 맞춰집니다.",
                );
                self.strict_hours_editor.ui(
                    ui,
                    &mut hours.times,
                    &strict_hours::HoursWords {
                        id: "strict_hours_grid",
                        block: "엄격",
                        window_title: "엄격 시간대 고치기",
                        window_note:
                            "고른 요일마다 이 시간이 엄격 시간대가 됩니다. 시각은 24시간제로 \
                                      적습니다(자정은 24:00).",
                    },
                );
                if hours.times.is_empty() {
                    ui.colored_label(
                        RED,
                        "정한 시간대가 없어서, 지금 적용하면 엄격 시간대가 전혀 없습니다.",
                    );
                } else {
                    let entries: Vec<String> = hours
                        .times
                        .iter()
                        .map(|time| strict_span_text(time))
                        .collect();
                    ui.small(format!("정한 시간대: {}", entries.join(", ")));
                }
            }
        }
        self.block_bar(ui, &STRICT_HOURS, snapshot, protected);
    }

    // --- blocking -----------------------------------------------------------------------

    fn blocking_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        crate::style::section(ui, "걸린 차단");
        ui.small(
            "AI가 만든 차단은 지금 할 일에만 붙어 있습니다. 새 할 일을 받거나 지금 할 일의 단계를 \
             고치면 모두 풀리고, 창 검사가 새 할 일과 단계를 보고 다시 판단합니다. 차단 풀기는 \
             예약됩니다. 바로 필요하면 단계를 고치거나 차단 탭에서 접근을 요청하세요. 다른 기기가 \
             만든 차단은 그 기기의 할 일과 함께 보입니다.",
        );
        // A to-do's title from its id, for the blocks of each to-do.
        let titles: HashMap<String, String> = snapshot
            .files
            .get("planner")
            .and_then(|planner| planner["todos"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|todo| {
                Some((
                    todo["id"].as_str()?.to_string(),
                    todo["title"].as_str()?.to_string(),
                ))
            })
            .collect();
        // Blocks belong to the task as the window check read it (its text; older files: a
        // to-do's id).
        let scope_label = |scope: &str| match scope {
            "" => "할 일 없이".to_string(),
            "free" => "목록 밖의 일".to_string(),
            todo_id if titles.contains_key(todo_id) => format!("할 일 \"{}\"", titles[todo_id]),
            task => {
                let first_line = task.lines().next().unwrap_or_default();
                let mut shown: String = first_line.chars().take(40).collect();
                if shown.chars().count() < task.chars().count() {
                    shown.push('…');
                }
                format!("할 일 \"{shown}\"")
            }
        };
        if let Some(drafts) = &mut self.drafts {
            let mut any = false;
            for (user, value) in &snapshot.blocks {
                let blocks: SavedBlocks = from_value(value);
                let current = blocks
                    .processes
                    .iter()
                    .chain(blocks.tabs.iter())
                    .map(|(key, entry)| (blocks.scope.clone(), key, entry));
                let others = blocks.other_scopes.iter().flat_map(|(scope, set)| {
                    set.processes
                        .iter()
                        .chain(set.tabs.iter())
                        .map(move |(key, entry)| (scope.clone(), key, entry))
                });
                // Parsed anew every frame into hash maps, whose order changes each time:
                // sort, so the list stays still (the current to-do's blocks first).
                let mut rows: Vec<_> = current.chain(others).collect();
                rows.sort_by(|left, right| {
                    (left.0 != blocks.scope, &left.0, left.1).cmp(&(
                        right.0 != blocks.scope,
                        &right.0,
                        right.1,
                    ))
                });
                for (scope, key, entry) in rows {
                    any = true;
                    let unblocking = drafts.ai_focus.unblocked.contains(&entry.id);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{user} · {}: {key} — {}",
                            scope_label(&scope),
                            entry.reason
                        ));
                        if unblocking {
                            ui.colored_label(YELLOW, "풀기 대기 중");
                            if ui.small_button("계속 막기").clicked() {
                                drafts.ai_focus.unblocked.remove(&entry.id);
                            }
                        } else if !entry.id.is_empty() && ui.small_button("차단 풀기").clicked()
                        {
                            drafts.ai_focus.unblocked.insert(entry.id.clone());
                        }
                    });
                }
            }
            if !any {
                ui.label("없습니다.");
            }
        }
        self.block_bar(ui, &UNBLOCK, snapshot, protected);

        crate::style::section(ui, "AI가 정한 임시 상태");
        ui.small(
            "잠시만 이어지는 상황입니다(길어야 아래의 최대 길이). 승인된 접근 요청의 목적도 여기에 들어갑니다. \
             끝내기는 바로 적용됩니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            let now = Utc::now();
            let mut any = false;
            for (user, value) in &snapshot.states {
                let book: StateBook = from_value(value);
                for state in book.active(now) {
                    any = true;
                    let ended = drafts.ai_focus.ended_states.contains(&state.id);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{user}: {} ({}, {}가 정함)",
                            state.description,
                            crate::state_end_text(state),
                            state.created_by.label()
                        ));
                        if ended {
                            ui.colored_label(RED, "끝냄");
                        } else if ui.small_button("끝내기").clicked() {
                            drafts.ai_focus.ended_states.insert(state.id.clone());
                        }
                    });
                }
            }
            if !any {
                ui.label("없습니다.");
            }
        }
        self.block_bar(ui, &END_STATES, snapshot, protected);
        if let Some(drafts) = &mut self.drafts {
            let config = &mut drafts.ai_focus;
            ui.horizontal(|ui| {
                ui.label("임시 상태가 이어질 수 있는 최대 길이(분)");
                ui.add(
                    egui::DragValue::new(&mut config.max_state_minutes)
                        .range(5..=ai_client::states::LONGEST_STATE_MINUTES),
                );
                ui.small(minutes_as_words(config.max_state_minutes));
            });
            ui.small(
                "AI가 만드는 모든 임시 상태가 이 길이를 넘지 못합니다(기본 1440분 = 하루, 길게는 \
                 일주일). 줄이면 지금 이어지는 임시 상태도 만들어진 때부터 이 길이로 줄어듭니다.",
            );
        }
        self.block_bar(ui, &STATE_LIMIT, snapshot, protected);

        crate::style::section(ui, "접근 요청");
        if let Some(drafts) = &mut self.drafts {
            let config = &mut drafts.ai_focus;
            ui.horizontal(|ui| {
                ui.label("승인된 요청이 이어지는 최대 길이(분, 임시 상태의 최대 길이까지)");
                ui.add(
                    egui::DragValue::new(&mut config.max_grant_minutes)
                        .range(5..=ai_client::states::LONGEST_STATE_MINUTES),
                );
            });
        }
        self.block_bar(ui, &ACCESS, snapshot, protected);
    }

    // --- AI checks ----------------------------------------------------------------------

    fn checks_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        crate::style::section(ui, "검사 간격과 판정");
        ui.small("더 엄격한 값은 바로 적용되고, 더 느슨한 값은 예약됩니다.");
        if let Some(drafts) = &mut self.drafts {
            let config = &mut drafts.ai_focus;
            egui::Grid::new("checks").num_columns(2).show(ui, |ui| {
                ui.label(
                    "새 앱이나 웹사이트를 처음 검사하기까지 켜져 있어야 하는 시간(초, 0 = 바로)",
                );
                ui.add(
                    egui::DragValue::new(&mut config.seconds_before_first_check)
                        .range(0..=ai_window_check::MAX_SECONDS_BEFORE_FIRST_CHECK),
                );
                ui.end_row();
                ui.label("할 일에 맞는 창을 다시 판정하기까지(분, 0 = 애매한 창과 같은 간격)");
                ui.add(egui::DragValue::new(&mut config.recheck_minutes).range(0..=240));
                ui.end_row();
                ui.label("애매한 창을 다시 판정하기까지(초)");
                ui.add(egui::DragValue::new(&mut config.check_interval_secs).range(15..=3600));
                ui.end_row();
                ui.label("앱을 끄기까지의 딴짓 판정 수(탭은 첫 판정에서 닫음)");
                ui.add(egui::DragValue::new(&mut config.strikes_to_block).range(1..=10));
                ui.end_row();
                ui.label("검사할 때 화면 캡처를 함께 보내기");
                ui.checkbox(&mut config.send_screenshot, "");
                ui.end_row();
            });
            ui.small(
                "새 앱이나 웹사이트가 이 시간보다 먼저 닫히면 검사하지 않습니다. 새 페이지를 계속 \
                 옮겨 다니면 이 시간의 세 배가 지났을 때 검사합니다. 이미 차단한 앱과 웹사이트는 \
                 기다리지 않고 닫습니다.",
            );
        }
        self.block_bar(ui, &CHECKS, snapshot, protected);

        type ListAccessor = fn(&mut AiFocusConfig) -> &mut BTreeSet<String>;
        let lists: [(&str, &'static str, ListAccessor, &str, &'static Block); 3] = [
            (
                "검사하지 않는 앱(언제나 허용)",
                "always_allow",
                |config| &mut config.always_allow,
                "예: zoom.exe",
                &ALWAYS_ALLOW,
            ),
            (
                "화면 캡처 없이 검사하는 앱(비공개 앱)",
                "private_apps",
                |config| &mut config.private_apps,
                "예: bank.exe",
                &PRIVATE_APPS,
            ),
            (
                "브라우저(프로그램 대신 탭을 닫음)",
                "browsers",
                |config| &mut config.browsers,
                "예: chrome.exe",
                &BROWSERS,
            ),
        ];
        for (heading, list, accessor, hint, block) in lists {
            crate::style::section(ui, heading);
            if list == "always_allow" {
                ui.weak(format!(
                    "작업 관리자({})는 이 목록과 상관없이 언제나 허용됩니다.",
                    ai_window_check::BUILT_IN_ALWAYS_ALLOW.join(", ")
                ));
            }
            if let Some(drafts) = &mut self.drafts {
                set_ui(
                    ui,
                    list,
                    accessor(&mut drafts.ai_focus),
                    &mut self.adding,
                    hint,
                );
            }
            self.block_bar(ui, block, snapshot, protected);
        }
    }

    // --- what the service does as administrator ----------------------------------------

    /// This program's own update: check, then install through the update guard (in strict
    /// mode the screens are covered while it installs). Open whether the settings are protected
    /// or not.
    fn self_update_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        use system_care::self_update::RequestKind;
        crate::style::section(ui, "프로그램 업데이트");
        let status = match &self.self_update {
            Some(Ok(status)) => status.clone(),
            Some(Err(error)) => {
                ui.colored_label(RED, error);
                return;
            }
            None => return,
        };
        let state = &status.state;
        ui.label(format!("지금 버전: {}", status.version));
        ui.small(
            "새 버전은 GitHub의 릴리스 페이지에서 받습니다. 서비스가 PC를 켠 뒤 1분 30초쯤 지나서, \
             그리고 하루 한 번(새벽 4시 이후 PC가 켜져 있는 첫 때) 새 버전을 확인하고, 있으면 저절로 \
             설치합니다. 아래 버튼으로 언제든 직접 할 수도 있습니다. 설치하는 동안(보통 1분 안) \
             Focus 앱이 닫히고, 끝나면 저절로 다시 열립니다. 할 일, 설정, 로그인은 그대로 \
             남습니다.",
        );
        ui.small(if protected {
            "지금은 엄격 모드이므로, 설치하는 동안 이 PC의 화면을 덮습니다. 그래서 업데이트로 규칙을 \
             피할 수는 없습니다. 열려 있는 프로그램은 끄지 않으므로, 끝나면 하던 일을 그대로 이어서 할 \
             수 있습니다."
        } else {
            "지금은 엄격 모드가 아니므로, 화면을 덮지 않고 설치합니다. 엄격 모드에서는 설치하는 동안 \
             화면을 덮습니다."
        });
        let busy = status.pending.is_some() || state.busy.is_some();
        if let Some(since) = state.installing_since {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{}부터 업데이트를 설치하고 있습니다.{}",
                    local(since),
                    if protected {
                        " 화면을 잠시 덮습니다."
                    } else {
                        ""
                    }
                ));
            });
        } else if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(match status.pending.or(state.busy) {
                    Some(RequestKind::Install) => "새 버전을 받는 중입니다…",
                    Some(RequestKind::Automatic) => {
                        "새 버전이 있는지 확인하고, 있으면 받는 중입니다(자동)…"
                    }
                    _ => "새 버전이 있는지 확인하는 중입니다…",
                });
            });
        } else {
            match (&state.available, state.last_check) {
                (Some(release), _) => {
                    ui.colored_label(YELLOW, format!("새 버전 {}이 있습니다.", release.version));
                    if ui.button("지금 업데이트").clicked() {
                        self.request_self_update("install");
                    }
                }
                (None, Some(_)) if state.waiting.is_some() => {}
                (None, Some(checked)) => {
                    ui.colored_label(GREEN, format!("최신 버전입니다({} 확인).", local(checked)));
                }
                (None, None) => {}
            }
            if let Some(waiting) = &state.waiting {
                let hours = serde_json::from_value::<ai_window_check::AiFocusConfig>(
                    snapshot.files.get("ai_focus").cloned().unwrap_or_default(),
                )
                .unwrap_or_default()
                .update_wait_hours;
                ui.colored_label(
                    YELLOW,
                    match waiting.ready_at(hours) {
                        Some(ready) if ready <= Utc::now() => format!(
                            "새 버전 {}을 이제 설치할 수 있습니다. 업데이트 확인을 누르세요.",
                            waiting.version
                        ),
                        Some(ready) => format!(
                            "새 버전 {}이 있습니다. 올라온 지 {hours}시간이 지나는 {}부터 설치할 수 \
                             있습니다.",
                            waiting.version,
                            local(ready)
                        ),
                        None => format!(
                            "새 버전 {}이 언제 올라왔는지 GitHub가 알려 주지 않아 설치하지 않습니다.",
                            waiting.version
                        ),
                    },
                );
            }
            if ui.button("업데이트 확인").clicked() {
                self.request_self_update("check");
            }
        }
        if !state.error.is_empty() {
            ui.colored_label(RED, format!("마지막 확인이 실패했습니다: {}", state.error));
        }
        if let Some(run) = &state.last_install {
            ui.colored_label(
                if run.succeeded { GREEN } else { RED },
                format!(
                    "마지막 업데이트({}): {}",
                    local(run.finished_at),
                    run.message
                ),
            );
        }
        if !self.self_update_message.is_empty() {
            ui.small(&self.self_update_message);
        }
        ui.add_space(6.0);
        if let Some(drafts) = &mut self.drafts {
            ui.horizontal(|ui| {
                ui.label("GitHub에 올라온 지");
                ui.add(
                    egui::DragValue::new(&mut drafts.ai_focus.update_wait_hours)
                        .range(0..=system_care::self_update::LONGEST_WAIT_HOURS)
                        .suffix("시간"),
                );
                ui.label("이 지난 버전만 설치하기");
            });
            ui.small(
                "0시간이면 기다리지 않습니다. 저절로 하는 업데이트와 버튼으로 하는 업데이트 모두 이 \
                 시간을 지킵니다. 시간을 늘리는 변경은 바로 적용되고, 엄격 모드에서 줄이는 변경은 \
                 예약됩니다.",
            );
        }
        self.block_bar(ui, &UPDATE_WAIT, snapshot, protected);
    }

    fn request_self_update(&mut self, action: &str) {
        self.self_update_message =
            match call_value(self.session, "self_update", json!({ "action": action })) {
                Ok(_) => String::new(),
                Err(error) => error,
            };
        self.care_fetched_at = None;
    }

    /// How many "yes" answers a scheduled update needs, and how far apart the questions are.
    fn confirmations_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
    ) {
        crate::style::section(ui, "확인 횟수와 간격");
        ui.small(
            "엄격 모드를 켠 뒤에 규칙을 느슨하게 만드는 변경은 예약되고, 아래 간격마다 \"이 \
             업데이트가 정말 맞나요?\"라고 묻습니다. 아래 횟수만큼 연속으로 \"예\"라고 답해야 \
             적용됩니다. 횟수를 늘리거나 간격을 늘리는 변경은 바로 적용되고, 줄이는 변경은 지금의 \
             횟수와 간격으로 확인해야 적용됩니다. 이미 예약된 업데이트는 예약할 때의 횟수와 \
             간격을 그대로 씁니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            let numbers = &mut drafts.planner.confirmations;
            egui::Grid::new("confirmations")
                .num_columns(3)
                .show(ui, |ui| {
                    ui.label("");
                    ui.strong("확인 횟수");
                    ui.strong("질문 간격(시간)");
                    ui.end_row();
                    ui.label("설정 업데이트");
                    ui.add(
                        egui::DragValue::new(&mut numbers.settings_times)
                            .range(Confirmations::TIMES_RANGE)
                            .suffix("번"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut numbers.settings_interval_hours)
                            .range(Confirmations::HOURS_RANGE)
                            .suffix("시간"),
                    );
                    ui.end_row();
                    ui.label("AI 없이 하는 할 일 변경");
                    ui.add(
                        egui::DragValue::new(&mut numbers.todo_change_times)
                            .range(Confirmations::TIMES_RANGE)
                            .suffix("번"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut numbers.todo_change_interval_hours)
                            .range(Confirmations::HOURS_RANGE)
                            .suffix("시간"),
                    );
                    ui.end_row();
                    ui.label("AI 없이 하는 약속 변경");
                    ui.add(
                        egui::DragValue::new(&mut numbers.appointment_change_times)
                            .range(Confirmations::TIMES_RANGE)
                            .suffix("번"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut numbers.appointment_change_interval_hours)
                            .range(Confirmations::HOURS_RANGE)
                            .suffix("시간"),
                    );
                    ui.end_row();
                });
            ui.small(format!(
                "지금 고른 값: 설정 업데이트는 {}, 할 일 변경은 {}, 약속 변경은 {} 묻습니다. \
                 기본값은 설정 업데이트와 할 일 변경이 2시간 간격으로 3번, 약속 변경이 1시간 뒤 \
                 1번입니다.",
                questions_text(
                    numbers.settings_interval_seconds(),
                    numbers.settings_times()
                ),
                questions_text(
                    numbers.todo_change_interval_seconds(),
                    numbers.todo_change_times()
                ),
                questions_text(
                    numbers.appointment_change_interval_seconds(),
                    numbers.appointment_change_times()
                ),
            ));
        }
        self.block_bar(ui, &CONFIRMATIONS, snapshot, protected);
    }

    fn system_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        // While the service lists the installed programs, keep looking without input.
        if matches!(&self.care, Some(Ok(care)) if care.installed_waiting) {
            ui.ctx().request_repaint_after(REFRESH);
        }
        // A relayed install asks questions: look every second.
        let relaying = matches!(&self.care, Some(Ok(care)) if care.relay.is_some()
        || care.pending_visible.iter().any(|request| {
            request.mode == system_care::visible::VisibleMode::Relayed
        }));
        let refresh = if relaying {
            Duration::from_secs(1)
        } else {
            REFRESH
        };
        if relaying {
            ui.ctx().request_repaint_after(refresh);
        }
        if self
            .care_fetched_at
            .is_none_or(|fetched_at| fetched_at.elapsed() >= refresh)
        {
            self.care_fetched_at = Some(Instant::now());
            self.self_update = Some(
                call_value(self.session, "self_update_status", json!({})).and_then(|reply| {
                    serde_json::from_value(reply).map_err(|error| error.to_string())
                }),
            );
            self.care = Some(
                call_value(self.session, "system_care_status", json!({})).and_then(|reply| {
                    serde_json::from_value(reply).map_err(|error| error.to_string())
                }),
            );
            self.downloaded_installers = programs::downloaded_installers();
        }
        let care = match &self.care {
            Some(Ok(care)) => Some(care.clone()),
            Some(Err(error)) => {
                ui.colored_label(RED, error);
                None
            }
            None => None,
        };

        if let Some(relay) = care.as_ref().and_then(|care| care.relay.as_ref()) {
            crate::style::notice(
                ui,
                crate::style::Tone::Information,
                format!(
                    "대신 눌러 주기가 진행 중입니다({}). 프로그램이 묻는 것은 따로 뜨는 \
                     \"대신 눌러 주기\" 창에 나옵니다.",
                    relay.action.describe()
                ),
            );
            if ui.button("대신 눌러 주기 창 다시 열기").clicked() {
                crate::relay_window::ask_to_reopen(ui.ctx());
            }
        }
        self.self_update_ui(ui, snapshot, protected);

        crate::style::section(ui, "다른 프로그램 업데이트");
        ui.small(
            "카카오톡처럼 업데이트에 관리자 권한이 필요한 프로그램을 여기에 넣습니다. 사용자에게 \
             관리자 권한을 주지 않고, 이 PC의 서비스(SYSTEM)가 화면 없이 winget으로 그 프로그램만 \
             업데이트합니다. 설치되어 있지 않으면 모든 사용자에게 설치합니다. 지우기는 아래 \"설치된 \
             프로그램에서 고르기\"의 지우기 단추로만 합니다. 이름은 winget의 이름(id)으로 적습니다. \
             아래 \"설치된 프로그램에서 고르기\"에서 고르거나, 명령 프롬프트에서 winget search 카카오톡 처럼 찾으면 \"ID\" 칸에 \
             나옵니다. 예: Kakao.KakaoTalk. 넣기와 빼기는 엄격 모드에서도 바로 적용됩니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            names_ui(
                ui,
                "updatable_programs",
                &mut drafts.ai_focus.updatable_programs,
                &mut self.adding,
                "예: Kakao.KakaoTalk",
                false,
            );
            ui.checkbox(
                &mut drafts.ai_focus.auto_update_programs,
                format!(
                    "하루 한 번 저절로 업데이트하기({}시 이후, PC가 켜져 있는 첫 때)",
                    system_care::AUTO_UPDATE_FROM_HOUR
                ),
            );
        }
        if let Some(care) = &care {
            programs::interrupted_ui(ui, care);
            self.visible_now_ui(ui, care, snapshot);
            self.installed_picker_ui(ui, care, protected);
        }
        self.block_bar(ui, &PROGRAM_UPDATES, snapshot, protected);
        if let Some(care) = &care {
            ui.add_space(4.0);
            ui.strong("지금 업데이트하기");
            if care.programs.is_empty() {
                ui.small("적용된 목록이 비어 있습니다.");
            }
            for program in &care.programs {
                ui.horizontal(|ui| {
                    ui.label(program);
                    let waiting = care
                        .pending
                        .iter()
                        .any(|request| &request.program == program)
                        || care.state.running.as_deref() == Some(program.as_str());
                    if waiting {
                        ui.spinner();
                        ui.small("업데이트 중이거나 기다리는 중");
                    } else if ui.button("지금 업데이트").clicked() {
                        self.care_message = match call_value(
                            self.session,
                            "program_update",
                            json!({ "program": program }),
                        ) {
                            Ok(_) => format!(
                                "{program}의 업데이트를 서비스에 맡겼습니다. 몇 초 뒤에 시작됩니다."
                            ),
                            Err(error) => error,
                        };
                        self.care_fetched_at = None;
                    }
                });
            }
            if !self.care_message.is_empty() {
                ui.small(&self.care_message);
            }
            if !care.state.runs.is_empty() {
                ui.small("최근 업데이트:");
            }
            for run in care.state.runs.iter().rev().take(8) {
                let (color, outcome) = match run.outcome {
                    UpdateOutcome::Updated => (GREEN, "업데이트함"),
                    UpdateOutcome::Installed => (GREEN, "새로 설치함"),
                    UpdateOutcome::AlreadyUpToDate => (GREEN, "이미 최신"),
                    UpdateOutcome::NotInstalled => (YELLOW, "설치되어 있지 않음"),
                    UpdateOutcome::Failed => (RED, "실패"),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.small(local(run.finished_at));
                    ui.small(if run.automatic {
                        "(저절로)"
                    } else {
                        "(요청)"
                    });
                    ui.label(&run.program);
                    ui.colored_label(color, outcome);
                    if !run.message.is_empty() {
                        ui.small(&run.message);
                    }
                });
            }
        }

        if let Some(care) = &care {
            self.installer_ui(ui, care, protected);
        }

        crate::style::section(ui, "시간대 지키기");
        ui.small(
            "표준 사용자도 Windows의 시간대는 바꿀 수 있습니다. 시간대를 바꾸면 생활 규칙의 시각(예: \
             \"18시 전에는\")을 피할 수 있으므로, 서비스가 몇 초 안에 아래 시간대로 되돌립니다. 이 \
             칸이 비어 있으면 서비스가 처음 돌 때 그때의 시간대를 적습니다. 여행 등으로 시간대를 \
             바꿔야 하면 여기서 고칩니다. 바꾸기는 예약됩니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            ui.horizontal(|ui| {
                ui.label("지킬 시간대:");
                ui.add(
                    egui::TextEdit::singleline(&mut drafts.ai_focus.time_zone)
                        .hint_text("예: Korea Standard Time")
                        .desired_width(240.0),
                );
                if let Some(care) = &care {
                    if !care.time_zone_now.is_empty()
                        && ui.button("지금 PC의 시간대로 채우기").clicked()
                    {
                        drafts.ai_focus.time_zone = care.time_zone_now.clone();
                    }
                }
            });
        }
        if let Some(care) = &care {
            if !care.time_zone_now.is_empty() {
                ui.small(format!("지금 PC의 시간대: {}", care.time_zone_now));
            }
            if !care.state.time_zone_error.is_empty() {
                ui.colored_label(RED, &care.state.time_zone_error);
            }
        }
        self.block_bar(ui, &TIME_ZONE, snapshot, protected);
        if let Some(care) = &care {
            for reset in care.state.time_zone_resets.iter().rev().take(5) {
                ui.small(format!(
                    "{} 시간대가 {}(으)로 바뀌어 {}(으)로 되돌렸습니다.",
                    local(reset.at),
                    reset.from,
                    reset.to
                ));
            }
        }
    }

    // --- saving and applying ------------------------------------------------------------

    /// Under a group: what applying would do (in force now or scheduled), when the edits were
    /// saved, and the 저장 / 적용 / 고친 것 버리기 / 기본값으로 되돌리기 buttons.
    fn block_bar(
        &mut self,
        ui: &mut egui::Ui,
        block: &'static Block,
        snapshot: &SettingsSnapshot,
        protected: bool,
    ) {
        let Some(drafts) = &self.drafts else {
            return;
        };
        let index = file_index(block.file);
        let edits = block_edits(drafts, block);
        let current = drafts.as_values();
        let defaults = default_values();
        let differs_from_default = block.has_default
            && block
                .paths
                .iter()
                .any(|path| value_at(&current[index], path) != value_at(&defaults[index], path));
        if !edits.is_empty() {
            // As the agent compares: defaults filled in.
            let in_force = snapshot
                .files
                .get(block.file)
                .cloned()
                .unwrap_or(Value::Null);
            let in_force = machine::settings::normalize(block.file, &in_force).unwrap_or(in_force);
            let waiting = if protected {
                waiting_edits(block, &edits, &current[index], Some(snapshot))
            } else {
                Vec::new()
            };
            for edit in &edits {
                let fixes_the_lockdown = block.file == "ai_focus"
                    && self
                        .fix_now
                        .iter()
                        .any(|path| edit.path().starts_with(path.as_slice()));
                let (color, when) = if fixes_the_lockdown && protected {
                    (GREEN, "적용하면 바로(잠금을 풀기 위한 변경)")
                } else if waiting.contains(edit) {
                    (YELLOW, "적용하면 예약")
                } else {
                    (GREEN, "적용하면 바로")
                };
                let described = if block.id == USAGE_RULES.id {
                    usage_rule_edit_text(edit, &current[index], &in_force)
                } else if block.id == CHEAT.id {
                    cheat::edit_text(edit)
                } else {
                    redact(&edit.describe())
                };
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, when);
                    ui.small(described);
                });
            }
            let held_back = waiting.iter().any(|edit| {
                machine::settings::direction(block.file, edit, &in_force)
                    != setting_edits::Direction::Looser
            });
            if held_back {
                ui.small(
                    "한 항목의 변경은 모두 같은 때에 적용됩니다. 느슨해지는 변경이 하나라도 있으면 \
                     엄격해지는 변경도 함께 예약되고, 그때까지는 지금 설정이 그대로 이어집니다. \
                     엄격해지는 변경을 바로 적용하려면 그것만 고쳐서 먼저 적용하세요.",
                );
            }
            let secret = block.id == API_KEY.id;
            let saved_line = if secret {
                "키는 임시 저장하지 않습니다.".to_string()
            } else if self.changed_at.is_some() {
                "임시 저장하는 중…".to_string()
            } else {
                match self.saved_at {
                    Some((saved_at, by_button)) => format!(
                        "{} {} · 아직 적용 전입니다.",
                        if by_button {
                            "저장됨"
                        } else {
                            "자동으로 임시 저장됨"
                        },
                        saved_at.format("%H:%M:%S")
                    ),
                    // Loaded from the drafts file when the app started.
                    None => "임시 저장되어 있습니다 · 아직 적용 전입니다.".to_string(),
                }
            };
            ui.small(saved_line);
        }
        let mut action = None;
        ui.horizontal(|ui| {
            let has_edits = !edits.is_empty();
            if ui
                .add_enabled(has_edits, egui::Button::new("저장"))
                .clicked()
            {
                action = Some(BarAction::Save);
            }
            if ui
                .add_enabled(has_edits, crate::style::primary("적용", has_edits))
                .clicked()
            {
                action = Some(BarAction::Apply);
            }
            if ui
                .add_enabled(has_edits, egui::Button::new("고친 것 버리기"))
                .clicked()
            {
                action = Some(BarAction::Discard);
            }
            if differs_from_default && ui.button("기본값으로 되돌리기").clicked() {
                action = Some(BarAction::Default);
            }
        });
        if let Some(message) = self.block_messages.get(block.id) {
            ui.small(message);
        }
        match action {
            Some(BarAction::Save) => {
                self.write_drafts(true);
                let saved = self
                    .saved_at
                    .map(|(saved_at, _)| saved_at.format("%H:%M:%S").to_string())
                    .unwrap_or_default();
                self.block_messages.insert(
                    block.id,
                    format!("{saved}에 저장했습니다. \"적용\"을 눌러야 설정에 반영됩니다."),
                );
            }
            Some(BarAction::Apply) => {
                let message = self.apply_block(block, &edits);
                self.block_messages.insert(block.id, message);
            }
            Some(BarAction::Discard) => {
                self.reset_block(block, false);
                self.block_messages
                    .insert(block.id, "고친 내용을 버렸습니다.".to_string());
            }
            Some(BarAction::Default) => {
                self.reset_block(block, true);
                self.block_messages.insert(
                    block.id,
                    "기본값으로 바꿨습니다. \"적용\"을 눌러야 설정에 반영됩니다.".to_string(),
                );
            }
            None => {}
        }
    }

    /// Send the group's edits to the agent, on top of the file as it is now (another tab or
    /// program may have changed it since this tab loaded its copy). Returns what happened.
    fn apply_block(&mut self, block: &'static Block, edits: &[Edit]) -> String {
        let fresh: Option<SettingsSnapshot> = call_value(self.session, "settings_get", json!({}))
            .and_then(|reply| serde_json::from_value(reply).map_err(|error| error.to_string()))
            .ok();
        let index = file_index(block.file);
        let Some(drafts) = &mut self.drafts else {
            return String::new();
        };
        let mut content = match &fresh {
            Some(fresh) => file_view(fresh, block.file),
            None => drafts.loaded[index].clone(),
        };
        setting_edits::apply(&mut content, edits);
        let reply = call_value(
            self.session,
            "settings_put",
            json!({ "name": block.file, "content": &content, "via": "settings tab" }),
        )
        .and_then(|reply| {
            serde_json::from_value::<PutOutcome>(reply).map_err(|error| error.to_string())
        });
        match reply {
            Ok(outcome) => {
                // Applied: these edits are no longer the user's pending ones.
                setting_edits::apply(&mut drafts.loaded[index], edits);
                self.fetched_at = None;
                // The other groups' updates that go on are in the outcome too: only this
                // group's is told about here.
                let waits = outcome
                    .scheduled
                    .iter()
                    .find(|update| in_block(&update.path, block))
                    .filter(|_| !waiting_edits(block, edits, &content, fresh.as_ref()).is_empty());
                match waits {
                    None => "적용했습니다. 지금부터 효력이 있습니다.".to_string(),
                    Some(scheduled) => format!(
                        "예약했습니다. 확인 질문에 모두 \"예\"라고 답하면 이 항목의 변경이 한꺼번에 \
                         적용되고, 그때까지는 지금 설정이 그대로 이어집니다. 첫 질문은 {}에 옵니다.",
                        local(scheduled.first_question_at)
                    ),
                }
            }
            Err(error) => format!("적용하지 못했습니다: {error}"),
        }
    }

    /// Put the group's settings back as loaded (`to_default` false) or to the program's
    /// defaults.
    fn reset_block(&mut self, block: &'static Block, to_default: bool) {
        let Some(drafts) = &mut self.drafts else {
            return;
        };
        let index = file_index(block.file);
        let source = if to_default {
            default_values()[index].clone()
        } else {
            drafts.loaded[index].clone()
        };
        let mut values = drafts.as_values();
        for path in block.paths {
            set_value_at(&mut values[index], path, value_at(&source, path));
        }
        drafts.set_values(values);
    }

    /// Write the pending edits to the drafts file a moment after they change.
    fn autosave(&mut self, context: &egui::Context) {
        let Some(drafts) = &self.drafts else {
            return;
        };
        if user_edits(drafts, false) == self.persisted {
            self.changed_at = None;
            return;
        }
        let changed_at = *self.changed_at.get_or_insert_with(Instant::now);
        if changed_at.elapsed() >= AUTOSAVE_AFTER {
            self.write_drafts(false);
        } else {
            context.request_repaint_after(AUTOSAVE_AFTER);
        }
    }

    fn write_drafts(&mut self, by_button: bool) {
        let Some(drafts) = &self.drafts else {
            return;
        };
        let pending = user_edits(drafts, false);
        match write_drafts_file(&pending) {
            Ok(()) => {
                self.persisted = pending;
                self.saved_at = Some((Local::now(), by_button));
                self.changed_at = None;
            }
            Err(error) => self.error = format!("임시 저장하지 못했습니다: {error}"),
        }
    }

    /// The scheduled updates, with the question for each one that is due, and a withdraw
    /// button. Returns whether one was answered or withdrawn.
    fn reservations_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(snapshot) = self.latest.clone() else {
            return false;
        };
        let now = Utc::now();
        let mut changed = false;
        if !snapshot.reservations.scheduled.is_empty() {
            crate::style::section(ui, "예약된 업데이트");
        }
        for reservation in &snapshot.reservations.scheduled {
            let what = match reservation.origin {
                ReservationOrigin::TodoChange
                    if reservation
                        .edits
                        .iter()
                        .any(|edit| edit.path() == ["appointments"]) =>
                {
                    "약속 변경"
                }
                ReservationOrigin::TodoChange => "할 일 변경",
                ReservationOrigin::Settings | ReservationOrigin::Separate => {
                    item_title(reservation)
                }
            };
            let every = interval_text(reservation.interval_seconds);
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.strong(what);
                    ui.label(format!(
                        "{} 예약 · 예약한 곳: {} · {}/{}번 확인 · {every}마다 질문",
                        local(reservation.scheduled_at),
                        via_label(&reservation.via),
                        reservation.approvals.len(),
                        reservation.approvals_needed
                    ));
                });
                if !reservation.note.is_empty() {
                    ui.small(&reservation.note);
                }
                egui::CollapsingHeader::new("바뀌는 것")
                    // Read before answering.
                    .default_open(reservation.question_due(now))
                    .id_salt(("changes", &reservation.id))
                    .show(ui, |ui| {
                        for edit in &reservation.edits {
                            let of_cheat_time =
                                reservation.name == CHEAT.file && in_block(edit.path(), &CHEAT);
                            ui.label(if of_cheat_time {
                                cheat::edit_text(edit)
                            } else {
                                appointment_edit_text(
                                    edit,
                                    snapshot.files.get("planner").unwrap_or(&Value::Null),
                                )
                                .or_else(|| {
                                    always_allowed_edit_text(
                                        edit,
                                        snapshot.files.get("planner").unwrap_or(&Value::Null),
                                    )
                                })
                                .unwrap_or_else(|| redact(&edit.describe()))
                            });
                        }
                    });
                if reservation.question_due(now) {
                    changed |= self.question_ui(ui, reservation, what);
                } else {
                    ui.label(format!(
                        "다음 질문: {}",
                        local(reservation.next_question_at())
                    ));
                }
                if ui.small_button("이 업데이트 거두기").clicked() {
                    match call_value(
                        self.session,
                        "settings_withdraw",
                        json!({ "id": reservation.id }),
                    ) {
                        Ok(_) => {
                            self.answer_error.clear();
                            self.message = format!("{what}의 업데이트를 거두었습니다.");
                            changed = true;
                        }
                        Err(error) => self.answer_error = error,
                    }
                }
            });
        }
        changed
    }

    /// "이 업데이트가 정말 맞나요?" with yes and no. Returns whether it was answered.
    fn question_ui(&mut self, ui: &mut egui::Ui, reservation: &Reservation, what: &str) -> bool {
        let needed = reservation.approvals_needed;
        ui.colored_label(
            RED,
            format!(
                "{what}의 이 업데이트가 정말 맞나요? ({}/{needed}번째 질문)",
                reservation.approvals.len() + 1
            ),
        );
        ui.small("위의 \"바뀌는 것\"을 읽고, 차분한 날의 나라면 어떻게 답할지 생각해서 답하세요.");
        let mut answer = None;
        ui.horizontal(|ui| {
            if ui.button("예, 여전히 원합니다").clicked() {
                answer = Some(true);
            }
            if ui.button("아니요, 거절합니다").clicked() {
                answer = Some(false);
            }
        });
        let Some(approve) = answer else {
            return false;
        };
        // What the last answer did is no longer the news.
        self.message.clear();
        self.answer_error.clear();
        let reply = call_value(
            self.session,
            "settings_answer",
            json!({ "id": reservation.id, "approve": approve }),
        )
        .and_then(|reply| {
            serde_json::from_value::<AnswerOutcome>(reply).map_err(|error| error.to_string())
        });
        match reply {
            Ok(AnswerOutcome::Approved {
                approvals,
                next_question_at,
            }) => {
                self.message = format!(
                    "{what}: {approvals}/{needed}번 확인했습니다. 다음 질문: {}.",
                    local(next_question_at)
                )
            }
            Ok(AnswerOutcome::Applied) => {
                self.message = format!("{what}: {needed}번 확인되어 지금 적용되었습니다.")
            }
            Ok(AnswerOutcome::Rejected) => {
                self.message = format!("{what}: 업데이트를 거절했습니다.")
            }
            Err(error) => self.answer_error = error,
        }
        true
    }
}

/// What `edit` does to an appointment, in the user's words and time; `None` for other edits.
fn appointment_edit_text(edit: &Edit, planner: &Value) -> Option<String> {
    let Edit::PutListItem { path, id, item } = edit else {
        return None;
    };
    if path != &["appointments"] {
        return None;
    }
    let listed = planner["appointments"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|appointment| appointment["id"] == json!(id))
        .and_then(|appointment| {
            serde_json::from_value::<task_planner::Appointment>(appointment.clone()).ok()
        });
    let text = |appointment: &task_planner::Appointment| {
        let mut text = format!(
            "\"{}\" {}",
            appointment.title,
            crate::todo::appointment_time_text(appointment.start, appointment.end)
        );
        if appointment.repeats() {
            text.push_str(&format!(
                ", {} 반복",
                weekdays_text(&appointment.repeat_weekdays)
            ));
        }
        if !appointment.notes.is_empty() {
            text.push_str(&format!(" (메모: {})", appointment.notes));
        }
        text
    };
    let Some(item) = item else {
        return Some(match &listed {
            Some(removed) => format!("약속 지우기: {}", text(removed)),
            None => "약속 지우기(이미 목록에 없는 약속)".to_string(),
        });
    };
    let changed = serde_json::from_value::<task_planner::Appointment>(item.clone()).ok()?;
    Some(match &listed {
        Some(before) => format!("약속 고치기: {} → {}", text(before), text(&changed)),
        None => format!("약속 추가: {}", text(&changed)),
    })
}

/// What `edit` does to the to-dos that start without the AI, with their titles; `None` for
/// other edits.
fn always_allowed_edit_text(edit: &Edit, planner: &Value) -> Option<String> {
    let (Edit::AddItems { path, items } | Edit::RemoveItems { path, items }) = edit else {
        return None;
    };
    if path != &["always_allowed"] {
        return None;
    }
    let titles: Vec<String> = items
        .iter()
        .map(|todo_id| {
            planner["todos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|todo| &todo["id"] == todo_id)
                .and_then(|todo| todo["title"].as_str())
                .map_or("(이미 목록에 없는 할 일)".to_string(), |title| {
                    format!("\"{title}\"")
                })
        })
        .collect();
    let titles = titles.join(", ");
    Some(match edit {
        Edit::AddItems { .. } => format!("AI 심사 없이 시작할 수 있게 하기: {titles}"),
        _ => format!("다시 AI 심사를 받고 시작하게 하기: {titles}"),
    })
}

/// How often and when the confirmation questions come: "2시간 간격으로 3번", "1시간 뒤 1번".
pub(crate) fn questions_text(interval_seconds: i64, times: usize) -> String {
    let interval = interval_text(interval_seconds);
    if times == 1 {
        format!("{interval} 뒤 1번")
    } else {
        format!("{interval} 간격으로 {times}번")
    }
}

/// `48 * 3600` → "이틀", `72 * 3600` → "3일", `5 * 3600` → "5시간".
pub(crate) fn interval_text(seconds: i64) -> String {
    let hours = (seconds / 3600).max(1);
    match hours {
        24 => "하루".to_string(),
        48 => "이틀".to_string(),
        _ if hours % 24 == 0 => format!("{}일", hours / 24),
        _ => format!("{hours}시간"),
    }
}

/// The file `name` in force with its scheduled settings updates applied (what the user
/// applied last), with defaults filled in.
fn file_view(snapshot: &SettingsSnapshot, name: &str) -> Value {
    let mut file = snapshot.files.get(name).cloned().unwrap_or(Value::Null);
    for reservation in snapshot
        .reservations
        .scheduled
        .iter()
        .filter(|reservation| {
            reservation.name == name && reservation.origin == ReservationOrigin::Settings
        })
    {
        setting_edits::apply(&mut file, &reservation.edits);
    }
    machine::settings::normalize(name, &file).unwrap_or(file)
}

/// The two files as [`file_view`] shows them, through the typed settings (as the drafts are
/// compared).
fn loaded_values(snapshot: &SettingsSnapshot) -> [Value; 2] {
    let ai_focus: AiFocusConfig = from_value(&file_view(snapshot, "ai_focus"));
    let planner: PlannerConfig = from_value(&file_view(snapshot, "planner"));
    [to_value(&ai_focus), to_value(&planner)]
}

/// `values` without `updated_at`, which a file that lacks it gets anew on every read.
fn without_timestamps(mut values: [Value; 2]) -> [Value; 2] {
    for value in &mut values {
        if let Some(fields) = value.as_object_mut() {
            fields.remove("updated_at");
        }
    }
    values
}

/// Editable copies of the two files as [`file_view`] shows them, with `pending` (the user's
/// edits not yet applied) on top.
fn drafts_from(snapshot: &SettingsSnapshot, pending: &PendingEdits) -> Drafts {
    let loaded = loaded_values(snapshot);
    let mut current = loaded.clone();
    for (index, (name, _)) in EDITABLE.iter().enumerate() {
        if let Some(edits) = pending.get(*name) {
            setting_edits::apply(&mut current[index], edits);
        }
    }
    let mut drafts = Drafts {
        ai_focus: AiFocusConfig::default(),
        planner: PlannerConfig::default(),
        loaded,
    };
    drafts.set_values(current);
    drafts
}

/// The user's edits not yet applied, by file; the API key only when `with_key`.
fn user_edits(drafts: &Drafts, with_key: bool) -> PendingEdits {
    let current = drafts.as_values();
    let mut pending = PendingEdits::new();
    for (index, (name, _)) in EDITABLE.iter().enumerate() {
        let edits: Vec<Edit> = setting_edits::diff(&drafts.loaded[index], &current[index])
            .into_iter()
            .filter(|edit| {
                BLOCKS
                    .iter()
                    .any(|block| block.file == *name && in_block(edit.path(), block))
            })
            .filter(|edit| with_key || !in_block(edit.path(), &API_KEY))
            .collect();
        if !edits.is_empty() {
            pending.insert(name.to_string(), edits);
        }
    }
    pending
}

/// The user's edits of one group.
fn block_edits(drafts: &Drafts, block: &Block) -> Vec<Edit> {
    let index = file_index(block.file);
    let current = drafts.as_values();
    setting_edits::diff(&drafts.loaded[index], &current[index])
        .into_iter()
        .filter(|edit| in_block(edit.path(), block))
        .collect()
}

/// Which of the group's `edits` wait for the confirmations in strict mode when the file is
/// saved as `content`: all of an item's together, with what was scheduled of it before.
fn waiting_edits(
    block: &Block,
    edits: &[Edit],
    content: &Value,
    snapshot: Option<&SettingsSnapshot>,
) -> Vec<Edit> {
    let in_force = snapshot
        .and_then(|snapshot| snapshot.files.get(block.file).cloned())
        .unwrap_or(Value::Null);
    // As the agent compares: defaults filled in.
    let normalized =
        |file: &Value| machine::settings::normalize(block.file, file).unwrap_or(file.clone());
    let in_force = normalized(&in_force);
    let whole = setting_edits::diff(&in_force, &normalized(content))
        .into_iter()
        .filter(|edit| in_block(edit.path(), block))
        .collect();
    machine::settings::waiting(block.file, edits, whole, &in_force)
}

fn in_block(path: &[String], block: &Block) -> bool {
    block.paths.iter().any(|block_path| {
        path.len() >= block_path.len()
            && path
                .iter()
                .zip(block_path.iter())
                .all(|(edit_key, block_key)| edit_key == block_key)
    })
}

fn file_index(name: &str) -> usize {
    EDITABLE
        .iter()
        .position(|(editable_name, _)| *editable_name == name)
        .expect("a block names an editable file")
}

/// The program's defaults of the two files, in [`EDITABLE`] order.
fn default_values() -> [Value; 2] {
    [
        to_value(&AiFocusConfig::default()),
        to_value(&PlannerConfig::default()),
    ]
}

fn value_at(file: &Value, path: &[&str]) -> Value {
    let mut current = file;
    for key in path {
        match current.get(key) {
            Some(child) => current = child,
            None => return Value::Null,
        }
    }
    current.clone()
}

fn set_value_at(file: &mut Value, path: &[&str], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut current = file;
    for key in parents {
        if !current.get(key).is_some_and(Value::is_object) {
            current[*key] = json!({});
        }
        current = &mut current[*key];
    }
    current[*last] = value;
}

/// The drafts file: the user's edits not yet applied, kept in the user's own app data folder
/// so they survive closing the app. The API key is never written there.
fn drafts_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "DigitalWellbeing", "DigitalWellbeing").map(
        |project_directories| {
            project_directories
                .data_local_dir()
                .join("settings_drafts.json")
        },
    )
}

fn read_drafts_file() -> PendingEdits {
    drafts_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_drafts_file(pending: &PendingEdits) -> std::io::Result<()> {
    let path =
        drafts_path().ok_or_else(|| std::io::Error::other("앱 데이터 폴더를 찾지 못했습니다"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(pending).map_err(std::io::Error::other)?;
    let temporary_path = path.with_extension("json.tmp");
    std::fs::write(&temporary_path, bytes)?;
    std::fs::rename(&temporary_path, &path)
}

/// A list of names used as a set, each with a remove button, and a field to add one.
fn set_ui(
    ui: &mut egui::Ui,
    list: &'static str,
    names: &mut BTreeSet<String>,
    adding: &mut HashMap<&'static str, String>,
    hint: &str,
) {
    names_ui(ui, list, names, adding, hint, true);
}

/// [`set_ui`]; `lowercase` false keeps the case as typed (winget ids).
fn names_ui(
    ui: &mut egui::Ui,
    list: &'static str,
    names: &mut BTreeSet<String>,
    adding: &mut HashMap<&'static str, String>,
    hint: &str,
    lowercase: bool,
) {
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        for name in names.iter() {
            if ui.small_button(format!("{name}  x")).clicked() {
                remove = Some(name.clone());
            }
        }
        if names.is_empty() {
            ui.small("(없음)");
        }
    });
    if let Some(name) = remove {
        names.remove(&name);
    }
    let text = adding.entry(list).or_default();
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(text)
                .hint_text(hint)
                .desired_width(200.0),
        );
        if ui
            .add_enabled(!text.trim().is_empty(), egui::Button::new("추가"))
            .clicked()
        {
            let name = text.trim();
            names.insert(if lowercase {
                name.to_lowercase()
            } else {
                name.to_string()
            });
            text.clear();
        }
    });
}

/// What the agent's `block_safe_mode` answer means for the user: whether safe mode is now shut,
/// with a line for each command.
fn safe_mode_block_message(reply: &Value) -> Result<String, String> {
    let outcomes: Vec<machine::safe_mode::CommandOutcome> =
        serde_json::from_value(reply["outcomes"].clone()).unwrap_or_default();
    let lines = machine::safe_mode::outcome_lines(&outcomes).join("\n");
    match reply["blocked"].as_bool() {
        Some(true) => Ok(format!(
            "안전 모드를 막았습니다. 이제 안전 모드로 켜도 이 프로그램이 동작합니다.\n{lines}"
        )),
        Some(false) => Err(format!(
            "안전 모드를 막지 못했습니다. 아래 명령의 결과를 보세요.\n{lines}"
        )),
        None => Err("Windows에서만 됩니다.".to_string()),
    }
}

/// Where a scheduled update came from, in Korean.
fn via_label(via: &str) -> String {
    match via {
        "settings tab" => "설정 탭".to_string(),
        "to-do tab" => "할 일 탭".to_string(),
        "claude desktop" => "Claude Desktop".to_string(),
        "phone" => "휴대폰".to_string(),
        other => other.to_string(),
    }
}

/// Hide an API key in an edit's description.
fn redact(line: &str) -> String {
    if line.starts_with("api_key") {
        "api_key = (새 키)".into()
    } else {
        line.to_string()
    }
}

fn from_value<T: DeserializeOwned + Default>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// What a scheduled update of one item is called: its group's title, or the file's name for a
/// setting that no group shows.
fn item_title(reservation: &Reservation) -> &str {
    let path = reservation
        .edits
        .first()
        .map(Edit::path)
        .unwrap_or_default();
    match path.first().map(String::as_str) {
        Some(system_care::visible::FIELD) => return "창을 보여 주는 설치·지우기",
        Some("todos" | "dismissed") => return "할 일 목록",
        Some("appointments") => return "약속 목록",
        Some("always_allowed") => return "언제나 허용하는 할 일",
        _ => {}
    }
    BLOCKS
        .iter()
        .find(|block| block.file == reservation.name && in_block(path, block))
        .map_or_else(|| file_name(&reservation.name), |block| block.title)
}

fn file_name(name: &str) -> &str {
    if name == "protection" {
        return "엄격 모드를 끌 수 있는 컴퓨터";
    }
    EDITABLE
        .iter()
        .find(|(editable_name, _)| *editable_name == name)
        .map_or(name, |(_, file)| file)
}

fn local(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// The day of the nearest 8 o'clock in the morning from `now`: today before 08:00 (also in the
/// small hours), tomorrow from 08:00 on.
fn nearest_morning_day(now: chrono::NaiveDateTime) -> chrono::NaiveDate {
    let eight = chrono::NaiveTime::from_hms_opt(8, 0, 0).expect("08:00 is a time");
    if now.time() < eight {
        now.date()
    } else {
        now.date() + chrono::Duration::days(1)
    }
}

/// The list of program usage rules: when each applies and what it says, a button to take it
/// off, and one to add a rule (the owner: "프로그램 사용 규칙은 리스트 형식").
/// One change to the program usage rules in words, e.g. "규칙 추가·바꿈: 취미 생활일 경우 → 노래 듣는 걸 허용"
/// (the generic line would show the rule's JSON).
/// Also for the privacy rules, which have the same form.
fn usage_rule_edit_text(edit: &Edit, draft: &Value, in_force: &Value) -> String {
    let list = edit.path().first().map_or("", String::as_str);
    let rule_text = |item: &Value| {
        format!(
            "{} → {}",
            item.get("when")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim(),
            item.get("rule")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
        )
    };
    let find = |file: &Value, wanted: &str| {
        file.get(list)
            .and_then(Value::as_array)
            .and_then(|rules| {
                rules
                    .iter()
                    .find(|rule| rule.get("id").and_then(Value::as_str) == Some(wanted))
            })
            .map(rule_text)
            .unwrap_or_else(|| wanted.to_string())
    };
    match edit {
        Edit::PutListItem {
            item: Some(item), ..
        } => format!("규칙 추가·바꿈: {}", rule_text(item)),
        Edit::PutListItem { id, item: None, .. } => format!("규칙 지움: {}", find(in_force, id)),
        Edit::MergeListItem { id, .. } => format!("규칙 바꿈: {}", find(draft, id)),
        _ => edit.describe(),
    }
}

fn usage_rules_ui(
    ui: &mut egui::Ui,
    rules: &mut Vec<task_planner::UsageRule>,
    when_hint: &str,
    rule_hint: &str,
) {
    let mut removed = None;
    // Fixed widths per row (a Grid squeezes text boxes to its columns' first-frame width).
    let when_width = 200.0;
    let rule_width = (ui.available_width() - when_width - 80.0).clamp(240.0, 640.0);
    let row_height = ui.spacing().interact_size.y;
    let left = egui::Layout::left_to_right(egui::Align::Center);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(when_width, row_height), left, |ui| {
            ui.set_min_width(when_width);
            ui.strong("적용할 때");
        });
        ui.allocate_ui_with_layout(egui::vec2(rule_width, row_height), left, |ui| {
            ui.set_min_width(rule_width);
            ui.strong("적용할 내용");
        });
    });
    for (index, rule) in rules.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add_sized(
                [when_width, row_height],
                egui::TextEdit::singleline(&mut rule.when).hint_text(when_hint),
            );
            ui.add_sized(
                [rule_width, row_height],
                egui::TextEdit::singleline(&mut rule.rule).hint_text(rule_hint),
            );
            if ui.small_button("지우기").clicked() {
                removed = Some(index);
            }
        });
    }
    if let Some(index) = removed {
        rules.remove(index);
    }
    if rules.is_empty() {
        ui.weak("아직 규칙이 없습니다.");
    }
    if ui.button("+ 규칙 추가").clicked() {
        // A new id that no other rule has, even when two are added in the same millisecond.
        let mut stamp = Utc::now().timestamp_millis();
        while rules.iter().any(|rule| rule.id == format!("u{stamp}")) {
            stamp += 1;
        }
        rules.push(task_planner::UsageRule {
            id: format!("u{stamp}"),
            ..Default::default()
        });
    }
}

/// `minutes` in days, hours and minutes, for a length setting ("1일", "2시간 30분").
fn minutes_as_words(minutes: u32) -> String {
    let (days, hours, rest) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}일"));
    }
    if hours > 0 {
        parts.push(format!("{hours}시간"));
    }
    if rest > 0 || parts.is_empty() {
        parts.push(format!("{rest}분"));
    }
    format!("= {}", parts.join(" "))
}

/// A pause length in words ("= 1시간 30분"), beside the minutes.
fn pause_length_text(minutes: i64) -> String {
    minutes_as_words(u32::try_from(minutes.max(0)).unwrap_or(u32::MAX))
}

/// When a pause of `minutes` from now ends, for the user ("오늘 15:30", "12월 24일 15:30").
fn pause_end_text(minutes: i64) -> String {
    local_moment(Utc::now() + chrono::Duration::minutes(minutes))
}

/// A moment for the user: the time today, else the date and time.
fn local_moment(moment: DateTime<Utc>) -> String {
    let local = moment.with_timezone(&Local);
    if local.date_naive() == Local::now().date_naive() {
        local.format("오늘 %H:%M").to_string()
    } else {
        local.format("%-m월 %-d일 %H:%M").to_string()
    }
}

#[cfg(test)]
mod nearest_morning_tests {
    use super::nearest_morning_day;

    #[test]
    fn the_nearest_eight_o_clock_is_today_before_it_and_tomorrow_after_it() {
        let at = |day: u32, hour: u32, minute: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, day)
                .unwrap()
                .and_hms_opt(hour, minute, 0)
                .unwrap()
        };
        let day = |day: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        // In the small hours: this morning's 8 o'clock, not tomorrow's.
        assert_eq!(nearest_morning_day(at(5, 2, 30)), day(5));
        assert_eq!(nearest_morning_day(at(5, 7, 59)), day(5));
        assert_eq!(nearest_morning_day(at(5, 8, 0)), day(6));
        assert_eq!(nearest_morning_day(at(5, 23, 10)), day(6));
        // The last day of a month.
        assert_eq!(
            nearest_morning_day(at(31, 21, 0)),
            chrono::NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_always_allowed_to_do_is_shown_by_its_title() {
        let edit = |path: &str| Edit::AddItems {
            path: vec![path.into()],
            items: vec![json!("t1")],
        };
        let planner = json!({ "todos": [{ "id": "t1", "title": "씻기" }] });
        assert_eq!(
            always_allowed_edit_text(&edit("always_allowed"), &planner).unwrap(),
            "AI 심사 없이 시작할 수 있게 하기: \"씻기\""
        );
        assert!(always_allowed_edit_text(&edit("dismissed"), &planner).is_none());
    }

    #[test]
    fn a_scheduled_appointment_is_shown_in_words() {
        let start = Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .and_then(|noon| noon.and_local_timezone(Local).earliest())
            .unwrap()
            .with_timezone(&Utc);
        let appointment = |title: &str, minutes: i64, repeat_weekdays: Vec<u8>| {
            json!({
                "id": "a1", "title": title, "start": start,
                "end": start + chrono::Duration::minutes(minutes),
                "repeat_weekdays": repeat_weekdays,
            })
        };
        let edit = |item: Option<Value>| Edit::PutListItem {
            path: vec!["appointments".into()],
            id: "a1".into(),
            item,
        };
        let text = |edit: &Edit, planner: &Value| appointment_edit_text(edit, planner).unwrap();
        let added = text(
            &edit(Some(appointment("수업", 60, vec![0, 2]))),
            &Value::Null,
        );
        assert!(added.starts_with("약속 추가: \"수업\" "), "{added}");
        assert!(added.ends_with(" 12:00–13:00, 월·수 반복"), "{added}");
        let planner = json!({ "appointments": [appointment("수업", 60, Vec::new())] });
        let changed = text(&edit(Some(appointment("수업", 90, Vec::new()))), &planner);
        assert!(changed.starts_with("약속 고치기: "), "{changed}");
        assert!(changed.contains("13:00 → "), "{changed}");
        assert!(changed.ends_with("12:00–13:30"), "{changed}");
        assert!(text(&edit(None), &planner).starts_with("약속 지우기: \"수업\""));
        // A to-do is not an appointment.
        let todo = Edit::PutListItem {
            path: vec!["todos".into()],
            id: "t1".into(),
            item: None,
        };
        assert!(appointment_edit_text(&todo, &planner).is_none());
    }

    /// A group has one 적용 button, so its settings must be one item (`SettingsFile::items`):
    /// they take effect together. Only the update list and its switch are apart: the owner
    /// wanted programs added to the list at once in strict mode.
    #[test]
    fn every_group_is_one_item_of_the_settings() {
        for block in BLOCKS {
            if block.id == PROGRAM_UPDATES.id {
                continue;
            }
            let file = machine::settings::SETTINGS_FILES
                .iter()
                .find(|file| file.name == block.file)
                .unwrap();
            let items: BTreeSet<Vec<Vec<String>>> = block
                .paths
                .iter()
                .map(|path| {
                    let path: Vec<String> = path.iter().map(|key| key.to_string()).collect();
                    setting_edits::item_of(file, &path)
                })
                .collect();
            assert_eq!(items.len(), 1, "{}", block.id);
        }
    }
}
