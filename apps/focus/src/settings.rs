//! Responsibility: Show and edit the settings the app needs (the AI connection, the rules for
//! the AI, blocking, the AI checks), ask the user about scheduled updates ("is this update
//! really right?"), and turn the protection of the settings on.
//!
//! The settings are three files in the data folder (`ai_focus.json`, `policy.json`,
//! `planner.json`) that only the agent (SYSTEM) writes. This tab reads them through the agent
//! (`settings_get`), with the scheduled settings updates already applied so the user goes on
//! from what they saved, edits typed copies, and saves a changed file whole (`settings_put`).
//! During setup a save takes effect at once. Once protected (`settings_protect`, one way) the
//! agent puts the stricter edits in force at once and schedules the looser ones; the tab says
//! which is which before and after saving. Scheduled updates are asked about here
//! (`settings_answer`: the set number of "yes" answers, by default three, put one in force;
//! one "no" rejects it) and can be
//! withdrawn (`settings_withdraw`). The to-do list itself is edited in the To-do tab.
//! Rules: `machine::settings`, `machine::setting_edits`; guide: `docs/multi_account.md` 6.4.

use agent_api::user_api::call_value;
use ai_client::usage::{Totals, UsageLog};
use ai_window_check::grants::GrantState;
use ai_window_check::{AiFocusConfig, SavedBlocks};
use chrono::{DateTime, Datelike, Local, Utc};
use list_based_rule::ListConfig;
use machine::lockdown::Lockdown;
use machine::setting_edits::{self, Direction, Edit};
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
    CheatMode, Confirmations, PlannerConfig, PlannerStatus, APPOINTMENT_PROMPT, COMPLETION_PROMPT,
    EXTENSION_PROMPT, PICK_PROMPT, PROPOSAL_PROMPT, REVIEW_PROMPT, WEEK_PLAN_PROMPT,
};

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
    Until,
    Permanent,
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
    /// One of the [`EDITABLE`] names.
    file: &'static str,
    /// The settings in the group, as paths of keys from the file's root.
    paths: &'static [&'static [&'static str]],
    /// The program has a default for these settings ("기본값으로 되돌리기").
    has_default: bool,
}

const API_KEY: Block = Block {
    id: "api_key",
    file: "ai_focus",
    paths: &[&["api_key"]],
    has_default: false,
};
const MODEL: Block = Block {
    id: "model",
    file: "ai_focus",
    paths: &[
        &["model"],
        &["recheck_model"],
        &["check_effort"],
        &["decision_effort"],
    ],
    has_default: true,
};
const BUDGET: Block = Block {
    id: "budget",
    file: "ai_focus",
    paths: &[&["daily_budget_usd"], &["comparison_percent"]],
    has_default: true,
};
const LIFE_RULES: Block = Block {
    id: "life_rules",
    file: "planner",
    paths: &[&["life_rules"]],
    has_default: false,
};
const PICK_INSTRUCTION: Block = Block {
    id: "instruction_pick",
    file: "planner",
    paths: &[&["instructions", "pick"]],
    has_default: true,
};
const REVIEW_INSTRUCTION: Block = Block {
    id: "instruction_change_review",
    file: "planner",
    paths: &[&["instructions", "change_review"]],
    has_default: true,
};
const COMPLETION_INSTRUCTION: Block = Block {
    id: "instruction_completion_review",
    file: "planner",
    paths: &[&["instructions", "completion_review"]],
    has_default: true,
};
const PROPOSAL_INSTRUCTION: Block = Block {
    id: "instruction_proposal_review",
    file: "planner",
    paths: &[&["instructions", "proposal_review"]],
    has_default: true,
};
const APPOINTMENT_RULES: Block = Block {
    id: "appointment_rules",
    file: "planner",
    paths: &[&["appointment_rules"]],
    has_default: false,
};
const USAGE_RULES: Block = Block {
    id: "usage_rules",
    file: "planner",
    paths: &[&["usage_rules"]],
    has_default: false,
};
const CHEAT: Block = Block {
    id: "cheat",
    file: "planner",
    paths: &[&["cheat"]],
    has_default: false,
};
const APPOINTMENT_INSTRUCTION: Block = Block {
    id: "instruction_appointment_review",
    file: "planner",
    paths: &[&["instructions", "appointment_review"]],
    has_default: true,
};
const EXTENSION_INSTRUCTION: Block = Block {
    id: "instruction_extension_review",
    file: "planner",
    paths: &[&["instructions", "extension_review"]],
    has_default: true,
};
const WEEK_PLAN_INSTRUCTION: Block = Block {
    id: "instruction_week_plan",
    file: "planner",
    paths: &[&["instructions", "week_plan"]],
    has_default: true,
};
const BLACKLIST: Block = Block {
    id: "blacklist",
    file: "policy",
    paths: &[&["blacklist"]],
    has_default: false,
};
const BLOCKED_SITES: Block = Block {
    id: "blocked_sites",
    file: "ai_focus",
    paths: &[&["always_blocked_sites"]],
    has_default: false,
};
const UNBLOCK: Block = Block {
    id: "unblock",
    file: "ai_focus",
    paths: &[&["unblocked"]],
    has_default: false,
};
const REVOKE: Block = Block {
    id: "revoke",
    file: "ai_focus",
    paths: &[&["revoked_grants"]],
    has_default: false,
};
const ACCESS: Block = Block {
    id: "access",
    file: "ai_focus",
    paths: &[&["max_grant_minutes"], &["allow_permanent_grants"]],
    has_default: true,
};
const CHECKS: Block = Block {
    id: "checks",
    file: "ai_focus",
    paths: &[
        &["recheck_minutes"],
        &["check_interval_secs"],
        &["strikes_to_block"],
        &["send_screenshot"],
    ],
    has_default: true,
};
const ALWAYS_ALLOW: Block = Block {
    id: "always_allow",
    file: "ai_focus",
    paths: &[&["always_allow"]],
    has_default: true,
};
const PRIVATE_APPS: Block = Block {
    id: "private_apps",
    file: "ai_focus",
    paths: &[&["private_apps"]],
    has_default: true,
};
const BROWSERS: Block = Block {
    id: "browsers",
    file: "ai_focus",
    paths: &[&["browsers"]],
    has_default: true,
};
const PROGRAM_UPDATES: Block = Block {
    id: "program_updates",
    file: "ai_focus",
    paths: &[&["updatable_programs"], &["auto_update_programs"]],
    has_default: true,
};
const CONFIRMATIONS: Block = Block {
    id: "confirmations",
    file: "planner",
    paths: &[
        &["confirmations", "settings_times"],
        &["confirmations", "settings_interval_hours"],
        &["confirmations", "todo_change_times"],
        &["confirmations", "todo_change_interval_hours"],
    ],
    has_default: true,
};
const TIME_ZONE: Block = Block {
    id: "time_zone",
    file: "ai_focus",
    paths: &[&["time_zone"]],
    has_default: false,
};
/// Every group; an edit outside them (such as a timestamp) is not the user's.
const BLOCKS: [&Block; 25] = [
    &API_KEY,
    &MODEL,
    &BUDGET,
    &LIFE_RULES,
    &APPOINTMENT_RULES,
    &USAGE_RULES,
    &APPOINTMENT_INSTRUCTION,
    &EXTENSION_INSTRUCTION,
    &PICK_INSTRUCTION,
    &REVIEW_INSTRUCTION,
    &COMPLETION_INSTRUCTION,
    &PROPOSAL_INSTRUCTION,
    &WEEK_PLAN_INSTRUCTION,
    &BLACKLIST,
    &BLOCKED_SITES,
    &UNBLOCK,
    &REVOKE,
    &ACCESS,
    &CHECKS,
    &ALWAYS_ALLOW,
    &PRIVATE_APPS,
    &BROWSERS,
    &PROGRAM_UPDATES,
    &CONFIRMATIONS,
    &TIME_ZONE,
];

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
    confirm_protect: bool,
    /// The computers whose administrator may end an administrator protection being chosen.
    protect_admin_devices: BTreeSet<String>,
    /// [`Self::protect_admin_devices`] has been filled with this PC once.
    protect_admin_device_chosen: bool,
    /// The computer chosen to add to the list of a protection in force.
    admin_device_to_add: Option<String>,
    /// The protection the user is choosing, and its length or password.
    protect_kind: ProtectKind,
    protect_days: u32,
    protect_hours: u32,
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
    /// The answer being made to the window a relayed run shows (`system_care::relay`), for
    /// its request id and question number.
    relay_draft: Option<system_care::relay::RelayAnswer>,
    /// What the last relay answer did.
    relay_message: String,
    /// The last `self_update_status` answer (this program's own update).
    self_update: Option<Result<system_care::self_update::UpdateStatus, String>>,
    /// What the last "업데이트 확인" / "지금 업데이트" request did.
    self_update_message: String,
    /// "지금 업데이트" was pressed once: the next press installs.
    confirming_install: bool,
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
    /// The code made for a phone, with what the phone app needs next to it.
    phone_code: Option<PhoneCode>,
    /// What the last phone request said when it failed.
    phone_message: String,
    /// "연결 끊기" was pressed once for this phone: asks before taking it off.
    phone_remove_confirm: Option<String>,
    /// The phone that joined with the last code made here.
    phone_joined: Option<String>,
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

/// Responsibility: Hold the editable copies of the three files and what they were when loaded
/// (the files in force with the scheduled settings updates applied), in [`EDITABLE`] order.
struct Drafts {
    policy: ListConfig,
    ai_focus: AiFocusConfig,
    planner: PlannerConfig,
    loaded: [Value; 3],
}

impl Drafts {
    fn as_values(&self) -> [Value; 3] {
        [
            to_value(&self.policy),
            to_value(&self.ai_focus),
            to_value(&self.planner),
        ]
    }

    fn set_values(&mut self, values: [Value; 3]) {
        let [policy, ai_focus, planner] = values;
        self.policy = from_value(&policy);
        self.ai_focus = from_value(&ai_focus);
        self.planner = from_value(&planner);
    }
}

impl SettingsTab {
    pub fn new(session: u32) -> Self {
        Self {
            session,
            error: String::new(),
            confirm_protect: false,
            protect_admin_devices: BTreeSet::new(),
            protect_admin_device_chosen: false,
            admin_device_to_add: None,
            protect_kind: ProtectKind::Until,
            protect_days: 7,
            protect_hours: 0,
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
            relay_draft: None,
            relay_message: String::new(),
            self_update: None,
            self_update_message: String::new(),
            confirming_install: false,
            safe_mode_confirm: false,
            safe_mode_waiting: None,
            safe_mode_message: None,
            cheat_request: None,
            cheat_sent: false,
            phone_code: None,
            phone_message: String::new(),
            phone_remove_confirm: None,
            phone_joined: None,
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
            Section::Rules => self.rules_ui(ui, &snapshot, protected, cheat_now),
            Section::Blocking => self.blocking_ui(ui, &snapshot, protected),
            Section::Checks => self.checks_ui(ui, &snapshot, protected),
            Section::System => self.system_ui(ui, &snapshot, protected),
            Section::Protection => {
                self.protection_ui(ui, protected, protection, scheduled, sync);
                self.safe_mode_ui(ui, &snapshot);
            }
        }
        self.autosave(ui.ctx());
        self.cheat_request.take()
    }

    /// The phones that see the to-do list through the sync server: connecting one with a
    /// one-time code, and taking one off (the owner: "핸드폰에서 할 일 만 관리할 수 있게 만들 수
    /// 있나.").
    fn phones_ui(&mut self, ui: &mut egui::Ui, sync: &agent_api::user_api::SyncStatus) {
        egui::CollapsingHeader::new(format!("휴대폰({}대)", sync.phones.len()))
            .id_salt("sync_phones")
            .default_open(self.phone_code.is_some())
            .show(ui, |ui| {
                ui.label(
                    "연결한 휴대폰은 휴대폰 앱(\"DW 할 일\", 안드로이드)에서 할 일 목록을 보고, 할 일을 \
                     추가하거나 고치거나 지우고, 약속을 추가할 수 있습니다. 설정은 바꿀 수 없습니다. \
                     휴대폰이 보낸 변경은 켜져 있는 PC가 할 일 탭에서와 똑같이 처리합니다. 엄격 \
                     모드에서는 AI가 승인해야 적용됩니다.",
                );
                ui.small(
                    "휴대폰과 서버 사이는 암호화하지 않습니다(HTTP). 공용 와이파이에서는 같은 \
                     와이파이의 다른 사람이 할 일 목록을 엿볼 수 있습니다.",
                );
                if ui.button("휴대폰 연결하기").clicked() {
                    match call_value(self.session, "phone_code", json!({})) {
                        Ok(answer) => {
                            let expires_at = serde_json::from_value(answer["expires_at"].clone())
                                .unwrap_or_else(|_| Utc::now());
                            let text = |name: &str| {
                                answer[name].as_str().unwrap_or_default().to_string()
                            };
                            self.phone_code = Some(PhoneCode {
                                code: text("code"),
                                expires_at,
                                server: text("server"),
                                app: text("app"),
                                app_qr: None,
                            });
                            self.phone_message.clear();
                            self.phone_joined = None;
                        }
                        Err(error) => self.phone_message = error,
                    }
                }
                // A phone that joined after the code was made used it: the code is done.
                if let Some(PhoneCode { expires_at, .. }) = &self.phone_code {
                    let made_at = *expires_at
                        - chrono::Duration::minutes(agent_api::user_api::PHONE_CODE_MINUTES);
                    if let Some(phone) = sync
                        .phones
                        .iter()
                        .filter(|phone| phone.paired_at >= made_at)
                        .max_by_key(|phone| phone.paired_at)
                    {
                        self.phone_joined = Some(phone.name.clone());
                        self.phone_code = None;
                    }
                }
                if let Some(name) = &self.phone_joined {
                    ui.colored_label(GREEN, format!("\"{name}\"이(가) 연결되었습니다."));
                }
                if let Some(made) = &mut self.phone_code {
                    if made.expires_at > Utc::now() {
                        ui.group(|ui| {
                            ui.label(
                                "1. 처음 한 번은 휴대폰의 카메라로 이 QR 코드를 찍거나 아래 주소를 \
                                 열어 앱을 내려받아 설치합니다. 설치할 때 \"출처를 알 수 없는 \
                                 앱\"을 허용해야 합니다.",
                            );
                            qr_code(ui, &made.app, &mut made.app_qr);
                            copyable(ui, &made.app);
                            ui.label("2. 휴대폰의 \"DW 할 일\" 앱에 서버 주소와 코드를 넣습니다.");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("서버 주소:");
                                copyable(ui, &made.server);
                            });
                            ui.label(
                                egui::RichText::new(&made.code)
                                    .size(28.0)
                                    .strong()
                                    .monospace(),
                            );
                            ui.small(format!(
                                "코드는 {}까지 한 번만 쓸 수 있습니다. 서버에는 다음 동기화(20초쯤 뒤)에 \
                                 닿으므로, 그 전에 넣으면 \"맞지 않는다\"고 나올 수 있습니다.",
                                local(made.expires_at)
                            ));
                        });
                    } else {
                        ui.small("만든 코드의 시간이 지났습니다. 다시 \"휴대폰 연결하기\"를 누르세요.");
                    }
                }
                if !self.phone_message.is_empty() {
                    ui.colored_label(RED, &self.phone_message);
                }
                for phone in &sync.phones {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} — {}에 연결", phone.name, local(phone.paired_at)));
                        let confirming = self.phone_remove_confirm.as_deref() == Some(&phone.id);
                        let label = if confirming {
                            "정말 연결 끊기"
                        } else {
                            "연결 끊기"
                        };
                        if ui.small_button(label).clicked() {
                            if confirming {
                                match call_value(
                                    self.session,
                                    "phone_remove",
                                    json!({ "id": phone.id }),
                                ) {
                                    Ok(_) => self.phone_message.clear(),
                                    Err(error) => self.phone_message = error,
                                }
                                self.phone_remove_confirm = None;
                            } else {
                                self.phone_remove_confirm = Some(phone.id.clone());
                            }
                        }
                    });
                }
            });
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
                "엄격 모드가 켜져 있습니다. 규칙을 더 엄격하게 만드는 변경은 바로 적용됩니다. 그 밖의 \
                 변경은 예약되고, {every} 뒤부터 \"이 업데이트가 정말 맞나요?\"라는 질문이 옵니다. \
                 {every} 간격으로 {}번 연속 \"예\"라고 답하면 적용되고, 한 번이라도 \"아니요\"라고 \
                 답하면 거절됩니다. 이 횟수와 간격은 \"시스템\"의 \"확인 횟수와 간격\"에서 바꿉니다.",
                numbers.settings_times()
            ));
            self.unlock_ui(ui, protection, sync);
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
             \"시스템\"의 \"확인 횟수와 간격\"에서 바꿉니다). 엄격 모드를 끄면 설정 단계로 돌아가고, \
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
        ui.label("엄격 모드를 어떻게 끌 수 있게 할지 고르세요.");
        ui.radio_value(
            &mut self.protect_kind,
            ProtectKind::Until,
            "기간: 정한 시간이 지나기 전에는 끌 수 없습니다",
        );
        if self.protect_kind == ProtectKind::Until {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.add(egui::DragValue::new(&mut self.protect_days).range(0..=365));
                ui.label("일");
                ui.add(egui::DragValue::new(&mut self.protect_hours).range(0..=23));
                ui.label(if self.protect_later {
                    "시간 동안(켜진 때부터)"
                } else {
                    "시간 동안"
                });
            });
            let until = self.protect_until();
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.small(format!(
                    "{}까지 끌 수 없습니다.",
                    until.with_timezone(&Local).format("%Y-%m-%d %H:%M")
                ));
            });
        }
        ui.radio_value(
            &mut self.protect_kind,
            ProtectKind::Permanent,
            "영구: 프로그램 안에서는 끌 수 없습니다",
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
            ProtectKind::Until => Some(json!({ "kind": "until", "until": self.protect_until() })),
            ProtectKind::Permanent => Some(json!({ "kind": "permanent" })),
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

    /// The end of a time protection chosen now: its length after its start.
    fn protect_until(&self) -> DateTime<Utc> {
        let hours = i64::from(self.protect_days) * 24 + i64::from(self.protect_hours);
        self.protect_start().unwrap_or_else(Utc::now) + chrono::Duration::hours(hours.max(1))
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

    /// How the protection in force may end, and the way to end it.
    fn unlock_ui(
        &mut self,
        ui: &mut egui::Ui,
        protection: Option<&agent_api::user_api::ProtectionView>,
        sync: Option<&agent_api::user_api::SyncStatus>,
    ) {
        let Some(protection) = protection else {
            return;
        };
        let mut unlock: Option<Value> = None;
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
                if here && ui.button("관리자 권한으로 엄격 모드 끄기").clicked() {
                    match crate::elevate::run_settings_unlock() {
                        Ok(()) => {
                            self.message =
                                "관리자 승인 창에서 승인하면 몇 초 안에 엄격 모드가 꺼집니다."
                                    .into();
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
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.unlock_password).password(true));
                    if ui.button("엄격 모드 끄기").clicked() {
                        unlock = Some(json!({ "password": self.unlock_password }));
                    }
                });
            }
            _ => {
                ui.label("영구 엄격 모드입니다. 프로그램 안에서는 끌 수 없습니다.");
            }
        }
        if protection.kind != "permanent" {
            ui.small("엄격 모드를 끄면 설정 단계로 돌아가고, 걸린 차단도 모두 풀립니다.");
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
            let current = drafts.ai_focus.model.clone();
            ui.horizontal(|ui| {
                ui.label("기본 모델");
                egui::ComboBox::from_id_salt("model_choice")
                    .width(320.0)
                    .selected_text(label_of(&current))
                    .show_ui(ui, |ui| {
                        for model_id in catalog.choices(&current) {
                            let label = label_of(&model_id);
                            ui.selectable_value(&mut drafts.ai_focus.model, model_id, label);
                        }
                    });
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
                "기본 모델은 할 일 고르기, 심사, 접근 요청이 씁니다. 창 검사는 이 선택과 \
                 상관없이 Haiku, Sonnet, Opus 순서로 묻습니다. 앞 모델이 딴짓으로 본 창만 다음 모델이 \
                 다시 보므로, 세 모델이 모두 딴짓으로 봐야 막힙니다. 창 검사는 할 일 문장과 지금 할 일의 \
                 남은 단계를 보고 판단하므로, 단계를 고치면 몇 초 뒤부터 새 단계로 판단합니다.",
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
            ui.horizontal(|ui| {
                ui.label("모델 비교: 세 모델에게 따로 물어볼 질문의 비율(%, 0 = 끔)");
                ui.add(
                    egui::DragValue::new(&mut drafts.ai_focus.comparison_percent)
                        .range(0..=100)
                        .suffix("%"),
                );
            });
            ui.small(
                "모델 비교는 창 검사, 변경 요청 심사, 할 일 고르기, 할 일 변경 심사의 질문 중 \
                 이 비율만큼을 Opus, Sonnet, Haiku에게 한 번씩 똑같이 물어 답을 비교합니다. 비교하는 답은 \
                 아무것도 바꾸지 않고, 결과는 통계 탭의 \"모델 비교\"에 나옵니다. 그 비용도 AI 사용량에 \
                 들어갑니다.",
            );
        }
        self.block_bar(ui, &BUDGET, snapshot, protected);
        ui.small("지금까지 쓴 AI 사용량은 통계 탭에 있습니다.");
    }

    // --- rules for the AI ---------------------------------------------------------------

    fn rules_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
        cheat_now: Option<CheatNow>,
    ) {
        crate::style::section(ui, "생활 규칙");
        ui.label(
            "AI의 모든 결정(지금 할 일 고르기, 변경 요청 심사, 완료 보고 심사, 할 일 변경 심사, 앞으로 7일 계획)이 따르는 \
             규칙입니다.",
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
             쓰일 수 있습니다. 사용자가 약속을 추가하면 AI가 이 규칙과 생활 규칙에 따라 받을지 정합니다.",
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

        crate::style::section(ui, "프로그램 사용 규칙");
        ui.label(
            "할 일의 종류에 따라 창 검사가 따를 규칙입니다. 규칙마다 적용할 때(어떤 할 일에)와 \
             적용할 내용을 적습니다. 할 일을 만들거나 고칠 때 AI가 이 목록에서 그 할 일에 맞는 \
             규칙을 고르고(할 일 탭에서 직접 고를 수도 있습니다), 그 할 일을 하는 동안 창 검사와 \
             접근 요청 심사가 그 규칙을 따릅니다. 목록을 바꿔도 이미 있는 할 일의 규칙은 그 할 일을 \
             고칠 때 다시 정해집니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            usage_rules_ui(ui, &mut drafts.planner.usage_rules);
        }
        self.block_bar(ui, &USAGE_RULES, snapshot, protected);

        self.cheat_ui(ui, snapshot, protected, cheat_now);

        crate::style::section(ui, "AI 지시문");
        ui.label(
            "플래너의 AI에게 무엇을 어떤 기준으로 판단하라고 알려 주는 글입니다. 정확도를 위해 \
             영어로 씁니다. 비어 있으면 프로그램에 들어 있는 기본 지시문을 씁니다.",
        );
        type Accessor = fn(&mut PlannerConfig) -> &mut String;
        let instructions: [(&str, Accessor, &str, &'static Block); 7] = [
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
                "하는 일을 바꾸는 요청 심사(다른 일 받기, AI 검사 멈추기)",
                |planner| &mut planner.instructions.change_review,
                REVIEW_PROMPT,
                &REVIEW_INSTRUCTION,
            ),
            (
                "할 일 변경 심사(새 할 일의 빈 칸 채우기 포함)",
                |planner| &mut planner.instructions.proposal_review,
                PROPOSAL_PROMPT,
                &PROPOSAL_INSTRUCTION,
            ),
            (
                "앞으로 7일 계획(날마다 일에 써야 할 시간과 여유)",
                |planner| &mut planner.instructions.week_plan,
                WEEK_PLAN_PROMPT,
                &WEEK_PLAN_INSTRUCTION,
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
                        let older_own = (block.id == COMPLETION_INSTRUCTION.id)
                            .then(|| drafts.planner.instructions.change_review.clone())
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

    /// Cheat time (the owner: "엄격모드에서 치팅시간을 설정할 수 있도록 해줄래?"): how it is
    /// given, a daily or weekly budget the user starts with a button, or times of the day that
    /// start by themselves. More of it is scheduled in strict mode; less applies at once.
    fn cheat_ui(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &SettingsSnapshot,
        protected: bool,
        cheat_now: Option<CheatNow>,
    ) {
        crate::style::section(ui, "비상 사용");
        ui.label(
            "비상 사용은 AI의 창 검사와 AI가 건 차단이 쉬는 시간입니다. 그동안 하던 일은 일시 정지했다가 \
             비상 사용이 끝나면 다시 시작하고, 엄격 모드에서도 화면을 덮지 않습니다. 항상 막을 \
             프로그램과 웹사이트는 그대로 막힙니다. AI에게 묻지 않고, 여기서 정한 시간이 한도입니다.",
        );
        if let Some(cheat_now) = cheat_now {
            self.cheat_now_ui(ui, &cheat_now);
        }
        if let Some(drafts) = &mut self.drafts {
            let cheat = &mut drafts.planner.cheat;
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut cheat.mode, CheatMode::Off, "끄기");
                ui.radio_value(&mut cheat.mode, CheatMode::Daily, "하루 예산");
                ui.radio_value(&mut cheat.mode, CheatMode::Weekly, "주 예산");
                ui.radio_value(&mut cheat.mode, CheatMode::Times, "정해진 시간대");
            });
            match cheat.mode {
                CheatMode::Off => {
                    ui.small("비상 사용이 없습니다.");
                }
                CheatMode::Daily => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("하루에");
                        ui.add(
                            egui::DragValue::new(&mut cheat.daily_minutes)
                                .range(0..=720)
                                .suffix("분"),
                        );
                        ui.small(
                            "이 영역의 \"비상 사용 시작\"으로 시작하고, 나누어 쓸 수 있습니다. 자정에 다시 \
                             채워집니다.",
                        );
                    });
                }
                CheatMode::Weekly => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("한 주(월요일부터 일요일까지)에");
                        ui.add(
                            egui::DragValue::new(&mut cheat.weekly_minutes)
                                .range(0..=5040)
                                .suffix("분"),
                        );
                        ui.small(
                            "이 영역의 \"비상 사용 시작\"으로 시작하고, 나누어 쓸 수 있습니다. 월요일 \
                             자정에 다시 채워집니다.",
                        );
                    });
                }
                CheatMode::Times => {
                    ui.small(
                        "날마다 이 시간대에 비상 사용이 저절로 시작하고 끝납니다. 약속 중에는 시작하지 \
                         않습니다. 일찍 끝내면 그 시간대에는 다시 시작하지 않습니다.",
                    );
                    let mut remove = None;
                    ui.horizontal_wrapped(|ui| {
                        for (index, time) in cheat.times.iter().enumerate() {
                            if ui.small_button(format!("{time}  x")).clicked() {
                                remove = Some(index);
                            }
                        }
                        if cheat.times.is_empty() {
                            ui.small("(없음)");
                        }
                    });
                    if let Some(index) = remove {
                        cheat.times.remove(index);
                    }
                    let text = self.adding.entry("cheat_times").or_default();
                    let parsed = task_planner::parse_time_of_day(text);
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(text)
                                .hint_text("예: 21:00-22:00")
                                .desired_width(140.0),
                        );
                        if ui
                            .add_enabled(parsed.is_some(), egui::Button::new("추가"))
                            .clicked()
                        {
                            if let Some((start, end)) = parsed {
                                let time =
                                    format!("{}-{}", start.format("%H:%M"), end.format("%H:%M"));
                                if !cheat.times.contains(&time) {
                                    cheat.times.push(time);
                                }
                                text.clear();
                            }
                        }
                        if !text.trim().is_empty() && parsed.is_none() {
                            ui.colored_label(
                                RED,
                                "\"시작-끝\"을 24시간제로 적으세요(끝이 같은 날 시작보다 늦게). 자정을 \
                                 넘기려면 두 개로 나누세요(23:00-23:59, 00:00-01:00).",
                            );
                        }
                    });
                }
            }
        }
        if protected {
            ui.small(
                "엄격 모드에서는 비상 사용 시간을 줄이거나 끄면 바로 적용되고, 늘리거나 방식을 바꾸면 예약됩니다.",
            );
        }
        self.block_bar(ui, &CHEAT, snapshot, protected);
    }

    /// The cheat time in force: what is left and "비상 사용 시작" (a budget), when it starts by
    /// itself (times of day), or, while it runs, when it ends and "비상 사용 끝내기". The buttons
    /// are here and not in the Work tab (the owner: "치팅 버튼을 일하기가 아니라 설정 창에
    /// 추가해줄래? 뭔가 치팅을 권장하는 느낌이 드네").
    fn cheat_now_ui(&mut self, ui: &mut egui::Ui, cheat_now: &CheatNow) {
        let cheat = &cheat_now.planner.cheat;
        let ready = !cheat_now.busy;
        if cheat_now.message.is_empty() {
            // The last request went through.
            self.cheat_sent = false;
        }
        if let Some(running) = &cheat.running {
            let minutes_left = (running.until - Utc::now()).num_minutes().max(0) + 1;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    GREEN,
                    format!(
                        "지금 비상 사용 중입니다. {}에 끝납니다({} 남음).",
                        crate::todo::local_time(running.until),
                        crate::todo::minutes_text(minutes_left)
                    ),
                );
                if ui
                    .add_enabled(ready, egui::Button::new("비상 사용 끝내기"))
                    .clicked()
                {
                    self.cheat_request = Some("cheat_end");
                    self.cheat_sent = true;
                }
            });
        } else {
            match cheat.mode {
                CheatMode::Off => {}
                CheatMode::Daily | CheatMode::Weekly => {
                    let left = cheat.minutes_left.unwrap_or_default();
                    let appointment = cheat_now
                        .planner
                        .assignment
                        .as_ref()
                        .is_some_and(|assignment| assignment.appointment_id.is_some());
                    ui.horizontal_wrapped(|ui| {
                        let start = ui
                            .add_enabled(ready && left > 0 && !appointment, egui::Button::new("비상 사용 시작"))
                            .on_hover_text(
                                "남은 비상 사용 시간만큼 AI의 창 검사와 AI가 건 차단을 쉽니다. 하던 일은 \
                                 일시 정지하고, 비상 사용이 끝나면 다시 시작합니다.",
                            )
                            .on_disabled_hover_text(if appointment {
                                "약속 중에는 비상 사용을 시작할 수 없습니다."
                            } else {
                                "남은 비상 사용 시간이 없습니다."
                            });
                        if start.clicked() {
                            self.cheat_request = Some("cheat_start");
                            self.cheat_sent = true;
                        }
                        ui.label(format!(
                            "{} 남은 비상 사용 시간 {} (모두 {})",
                            if cheat.mode == CheatMode::Daily {
                                "오늘"
                            } else {
                                "이번 주"
                            },
                            crate::todo::minutes_text(left),
                            crate::todo::minutes_text(i64::from(cheat.budget_minutes))
                        ));
                    });
                }
                CheatMode::Times => {
                    ui.label(format!(
                        "지금은 날마다 {}에 비상 사용이 저절로 시작합니다.",
                        if cheat.times.is_empty() {
                            "(정한 시간대 없음)".to_string()
                        } else {
                            cheat.times.join(", ")
                        }
                    ));
                }
            }
        }
        if self.cheat_sent && !cheat_now.message.is_empty() {
            ui.colored_label(RED, cheat_now.message);
        }
        if cheat.mode != CheatMode::Off || cheat.running.is_some() {
            ui.add_space(6.0);
            ui.small("아래에서 비상 사용 시간을 주는 방식을 바꿉니다.");
        }
    }

    // --- blocking -----------------------------------------------------------------------

    fn blocking_ui(&mut self, ui: &mut egui::Ui, snapshot: &SettingsSnapshot, protected: bool) {
        crate::style::section(ui, "항상 막을 프로그램");
        ui.small(
            "목록의 프로그램은 켜질 때마다 꺼집니다. 이름은 정규식으로도 적을 수 있습니다(대소문자 \
             무시, 이름 전체가 맞아야 함). 예: steam.exe, .*game.*\\.exe. 넣기는 바로 적용되고, \
             빼기는 예약됩니다. Windows가 돌아가는 데 꼭 필요한 프로그램은 정규식에 걸려도 끄지 \
             않습니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            set_ui(
                ui,
                "blacklist",
                &mut drafts.policy.blacklist,
                &mut self.adding,
                "예: steam.exe",
            );
        }
        self.block_bar(ui, &BLACKLIST, snapshot, protected);

        crate::style::section(ui, "항상 막을 웹사이트");
        ui.small(
            "브라우저 탭의 제목에 이 말이 들어 있으면, 데일리 웰빙이 꺼져 있어도 AI에게 묻지 않고 \
             그 탭을 닫습니다. 정규식으로도 적을 수 있습니다(대소문자 무시, 제목의 일부와 맞으면 \
             됨). 예: youtube, reddit|twitter. 넣기는 바로 적용되고, 빼기는 예약됩니다.",
        );
        if let Some(drafts) = &mut self.drafts {
            set_ui(
                ui,
                "always_blocked_sites",
                &mut drafts.ai_focus.always_blocked_sites,
                &mut self.adding,
                "예: youtube",
            );
        }
        self.block_bar(ui, &BLOCKED_SITES, snapshot, protected);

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

        crate::style::section(ui, "AI가 준 접근 허용");
        ui.small("허용 취소는 바로 적용됩니다.");
        if let Some(drafts) = &mut self.drafts {
            let now = Utc::now();
            let mut any = false;
            for (user, value) in &snapshot.grants {
                let grants: GrantState = from_value(value);
                for grant in grants
                    .grants
                    .iter()
                    .filter(|grant| grant.until.is_none_or(|until| now < until))
                {
                    any = true;
                    let revoked = drafts.ai_focus.revoked_grants.contains(&grant.id);
                    ui.horizontal_wrapped(|ui| {
                        let until = grant.until.map_or("취소할 때까지".to_string(), |until| {
                            format!("{}까지", local(until))
                        });
                        ui.label(format!(
                            "{user}: {} ({until}) — {}",
                            grant.target.label(),
                            grant.purpose
                        ));
                        if revoked {
                            ui.colored_label(RED, "취소됨");
                        } else if ui.small_button("허용 취소").clicked() {
                            drafts.ai_focus.revoked_grants.insert(grant.id.clone());
                        }
                    });
                }
            }
            if !any {
                ui.label("없습니다.");
            }
        }
        self.block_bar(ui, &REVOKE, snapshot, protected);

        crate::style::section(ui, "접근 요청");
        if let Some(drafts) = &mut self.drafts {
            let config = &mut drafts.ai_focus;
            ui.horizontal(|ui| {
                ui.label("시간을 정한 허용의 최대 길이(분)");
                ui.add(egui::DragValue::new(&mut config.max_grant_minutes).range(5..=1440));
            });
            ui.checkbox(
                &mut config.allow_permanent_grants,
                "AI가 취소할 때까지 가는 허용을 줄 수 있다",
            );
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
    /// mode every app stays closed while it installs). Open whether the settings are protected
    /// or not.
    fn self_update_ui(&mut self, ui: &mut egui::Ui, protected: bool) {
        use system_care::self_update::RequestKind;
        crate::style::section(ui, "이 프로그램 업데이트");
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
             Focus 앱이 닫히고, 끝나면 시작 메뉴에서 다시 엽니다. 할 일, 설정, 로그인은 그대로 \
             남습니다.",
        );
        ui.small(if protected {
            "지금은 엄격 모드이므로, 설치하는 동안 이 PC의 모든 앱과 브라우저도 닫힙니다. 그래서 \
             업데이트로 규칙을 피할 수는 없습니다."
        } else {
            "지금은 엄격 모드가 아니므로, 다른 앱과 브라우저는 닫지 않고 설치합니다. 엄격 모드에서는 \
             설치하는 동안 모든 앱과 브라우저가 닫힙니다."
        });
        let busy = status.pending.is_some() || state.busy.is_some();
        if let Some(since) = state.installing_since {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{}부터 업데이트를 설치하고 있습니다.{}",
                    local(since),
                    if protected {
                        " 모든 앱이 잠시 닫힙니다."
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
                    ui.horizontal_wrapped(|ui| {
                        if !self.confirming_install {
                            if ui.button("지금 업데이트").clicked() {
                                // Only strict mode closes every app: ask first there.
                                if protected {
                                    self.confirming_install = true;
                                } else {
                                    self.request_self_update("install");
                                }
                            }
                        } else {
                            ui.label("모든 앱과 브라우저가 닫힙니다. 저장하지 않은 것을 먼저 저장하세요.");
                            if ui.button("닫고 업데이트하기").clicked() {
                                self.confirming_install = false;
                                self.request_self_update("install");
                            }
                            if ui.button("취소").clicked() {
                                self.confirming_install = false;
                            }
                        }
                    });
                }
                (None, Some(checked)) => {
                    ui.colored_label(GREEN, format!("최신 버전입니다({} 확인).", local(checked)));
                }
                (None, None) => {}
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
                });
            ui.small(format!(
                "지금 고른 값: 설정 업데이트는 {} 간격으로 {}번, 할 일 변경은 {} 간격으로 {}번 \
                 묻습니다. 기본값은 둘 다 2시간 간격으로 3번입니다.",
                interval_text(numbers.settings_interval_seconds()),
                numbers.settings_times(),
                interval_text(numbers.todo_change_interval_seconds()),
                numbers.todo_change_times()
            ));
        }
        self.block_bar(ui, &CONFIRMATIONS, snapshot, protected);
    }

    /// "설치된 프로그램에서 고르기": the programs the service sees through winget, each with a
    /// button that puts its winget id on the update list (saved with the section's 적용) and one
    /// that asks the service to uninstall it (`system_care::uninstall`).
    fn installed_picker_ui(&mut self, ui: &mut egui::Ui, care: &CareStatus, protected: bool) {
        egui::CollapsingHeader::new("설치된 프로그램에서 고르기")
            .id_salt("installed_programs")
            .show(ui, |ui| {
                ui.small(
                    "서비스가 winget으로 이 PC에 설치된 프로그램 중 winget이 업데이트할 수 있는 것을 \
                     읽어 옵니다. \"넣기\"를 누르면 위 목록에 들어가고, 아래의 \"적용\"을 눌러야 \
                     저장됩니다. \"지우기\"를 누르면 한 번 더 묻고, 서비스가 관리자 권한으로 그 \
                     프로그램을 모든 계정에서 지웁니다. 창 없이 지우기는 엄격 모드에서도 바로 되고, \
                     창을 보여 주고 지우기는 엄격 모드에서 확인을 받아야 합니다. 이 프로그램과 \
                     winget은 지울 수 없습니다. 한 사용자 계정에만 설치된 프로그램과 Microsoft Store에서 받은 앱은 \
                     서비스에게 보이지 않아 여기에 나오지 않습니다. Store 앱은 Store가 저절로 \
                     업데이트합니다.",
                );
                let listed = care.installed.as_ref();
                ui.horizontal(|ui| {
                    let label = if listed.is_some() {
                        "다시 읽기"
                    } else {
                        "목록 읽기"
                    };
                    if ui
                        .add_enabled(!care.installed_waiting, egui::Button::new(label))
                        .clicked()
                    {
                        if let Err(error) =
                            call_value(self.session, "installed_programs_refresh", json!({}))
                        {
                            self.care_message = error;
                        }
                        self.care_fetched_at = None;
                    }
                    if care.installed_waiting {
                        ui.spinner();
                        ui.small("서비스가 목록을 읽는 중입니다. 1분쯤 걸릴 수 있습니다.");
                    } else if let Some(listed_at) = listed.and_then(|list| list.listed_at) {
                        ui.small(format!("읽은 때: {}", local(listed_at)));
                    }
                });
                let Some(list) = listed else {
                    return;
                };
                if !list.error.is_empty() {
                    ui.colored_label(RED, format!("목록을 읽지 못했습니다: {}", list.error));
                }
                if list.programs.is_empty() {
                    if list.error.is_empty() {
                        ui.small("winget이 업데이트할 수 있는 프로그램이 없습니다.");
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label("찾기:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.installed_filter)
                            .hint_text("이름이나 ID의 일부")
                            .desired_width(200.0),
                    );
                });
                let filter = self.installed_filter.trim().to_lowercase();
                let Some(drafts) = &mut self.drafts else {
                    return;
                };
                let chosen = &mut drafts.ai_focus.updatable_programs;
                let waiting: Vec<String> = care
                    .pending_uninstalls
                    .iter()
                    .map(|request| request.program.to_lowercase())
                    .collect();
                let uninstall_confirm = &mut self.uninstall_confirm;
                egui::ScrollArea::vertical()
                    .id_salt("installed_programs_scroll")
                    // Inside the tab's own scroll area the list would shrink to a few rows.
                    .min_scrolled_height(280.0)
                    .max_height(280.0)
                    .show(ui, |ui| {
                        egui::Grid::new("installed_programs_grid")
                            .striped(true)
                            .num_columns(3)
                            .show(ui, |ui| {
                                ui.strong("이름과 ID");
                                ui.strong("버전");
                                ui.label("");
                                ui.end_row();
                                for program in list.programs.iter().filter(|program| {
                                    filter.is_empty()
                                        || program.name.to_lowercase().contains(&filter)
                                        || program.id.to_lowercase().contains(&filter)
                                }) {
                                    ui.vertical(|ui| {
                                        ui.set_min_width(240.0);
                                        ui.add(egui::Label::new(&program.name).truncate());
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&program.id)
                                                    .monospace()
                                                    .small(),
                                            )
                                            .truncate(),
                                        );
                                    });
                                    if program.available.is_empty() {
                                        ui.label(&program.version);
                                    } else {
                                        ui.colored_label(
                                            YELLOW,
                                            format!("{} → {}", program.version, program.available),
                                        )
                                        .on_hover_text("winget에 새 버전이 있습니다");
                                    }
                                    ui.horizontal(|ui| {
                                        let already = chosen
                                            .iter()
                                            .any(|listed| listed.eq_ignore_ascii_case(&program.id));
                                        if already {
                                            ui.add_enabled(
                                                false,
                                                egui::Button::new("목록에 있음").small(),
                                            );
                                        } else if ui.small_button("넣기").clicked() {
                                            chosen.insert(program.id.clone());
                                        }
                                        let protected =
                                            system_care::uninstall::is_protected(&program.id);
                                        let pending = waiting.contains(&program.id.to_lowercase());
                                        let remove = ui
                                            .add_enabled(
                                                !protected && !pending,
                                                egui::Button::new(if pending {
                                                    "지우는 중"
                                                } else {
                                                    "지우기"
                                                })
                                                .small(),
                                            )
                                            .on_disabled_hover_text(if protected {
                                                "이 프로그램과 winget은 지울 수 없습니다"
                                            } else {
                                                "삭제를 기다리고 있습니다"
                                            });
                                        if remove.clicked() {
                                            *uninstall_confirm =
                                                Some((program.id.clone(), program.name.clone()));
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    });
                self.uninstall_ui(ui, care, protected);
            });
    }

    /// The question before an uninstall ("지우기" on the list of installed programs), and the
    /// uninstalls waiting, running and done.
    fn uninstall_ui(&mut self, ui: &mut egui::Ui, care: &CareStatus, protected: bool) {
        if let Some((program, name)) = self.uninstall_confirm.clone() {
            ui.group(|ui| {
                ui.colored_label(
                    RED,
                    format!("\"{name}\"({program})을(를) 이 PC에서 지울까요?"),
                );
                ui.small(
                    "모든 계정에서 지워지고 되돌릴 수 없습니다. 업데이트 목록에 있으면 목록에서도 \
                     빼서, 하루 한 번 업데이트가 다시 설치하지 않게 합니다.",
                );
                ui.small(
                    "창 없이 지우기: 서비스가 관리자 권한으로, 화면 없이 지웁니다. 지우는 프로그램이 \
                     무언가를 물으면 답할 수 없어서 끝나지 않고 30분 뒤에 멈춥니다. 끝난 뒤에 \
                     정말 지워졌는지 다시 확인합니다.",
                );
                ui.small(
                    "대신 눌러 주며 지우기: 서비스가 지우는 프로그램을 보이지 않는 화면에서 띄우고, \
                     그 창의 글자와 단추를 이 탭 맨 위에 옮겨 보여 줍니다. 고른 단추는 서비스가 대신 \
                     누릅니다. 엄격 모드에서도 바로 됩니다.",
                );
                ui.small(if protected {
                    "창을 보여 주고 지우기: 지우는 프로그램의 창이 이 화면에 뜨고 직접 누릅니다. \
                     그 창은 관리자 권한을 가지므로, 엄격 모드에서는 예약된 업데이트가 되어 확인 \
                     질문에 정해진 횟수만큼 \"예\"라고 답해야 실행됩니다."
                } else {
                    "창을 보여 주고 지우기: 지우는 프로그램의 창이 이 화면에 뜨고 직접 누릅니다. \
                     지금은 엄격 모드가 아니므로 몇 초 뒤에 뜹니다."
                });
                ui.horizontal(|ui| {
                    if ui.button("창 없이 지우기").clicked() {
                        self.uninstall_message = match call_value(
                            self.session,
                            "uninstall_program",
                            json!({ "program": program }),
                        ) {
                            Ok(_) => format!(
                                "서비스에 \"{name}\" 지우기를 맡겼습니다. 몇 초 뒤에 시작됩니다."
                            ),
                            Err(error) => error,
                        };
                        // The list shown here follows: no "넣기" left for it.
                        if let Some(drafts) = &mut self.drafts {
                            drafts
                                .ai_focus
                                .updatable_programs
                                .retain(|listed| !listed.eq_ignore_ascii_case(&program));
                        }
                        self.uninstall_confirm = None;
                        self.care_fetched_at = None;
                    }
                    if ui.button("대신 눌러 주며 지우기").clicked() {
                        self.uninstall_message = self.request_visible(
                            json!({ "action": "uninstall", "program": program, "mode": "relayed" }),
                            &format!("\"{name}\" 지우기"),
                        );
                        self.uninstall_confirm = None;
                    }
                    if ui.button("창을 보여 주고 지우기").clicked() {
                        self.uninstall_message = self.request_visible(
                            json!({ "action": "uninstall", "program": program }),
                            &format!("\"{name}\" 지우기"),
                        );
                        self.uninstall_confirm = None;
                    }
                    if ui.button("취소").clicked() {
                        self.uninstall_confirm = None;
                    }
                });
            });
        }
        if let Some(name) = &care.state.uninstalling {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small(format!("{name} 지우는 중"));
            });
        } else if !care.pending_uninstalls.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small("지우기를 기다리는 중");
            });
        }
        if !self.uninstall_message.is_empty() {
            ui.small(&self.uninstall_message);
        }
        if !care.state.uninstalls.is_empty() {
            ui.small("최근 지우기:");
        }
        for run in care.state.uninstalls.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                UninstallOutcome::Removed => (GREEN, "지움"),
                UninstallOutcome::NotInstalled => (YELLOW, "설치되어 있지 않음"),
                UninstallOutcome::Failed => (RED, "실패"),
                UninstallOutcome::Refused => (RED, "거절"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(&run.name);
                ui.colored_label(color, outcome);
                if run.left_update_list {
                    ui.small("(업데이트 목록에서도 뺌)");
                }
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
    }

    /// "설치 파일로 설치하기": a signed installer the service runs with administrator rights
    /// (`system_care::installer`), for programs winget cannot install as wanted.
    fn installer_ui(
        &mut self,
        ui: &mut egui::Ui,
        care: &CareStatus,
        snapshot: &SettingsSnapshot,
        protected: bool,
    ) {
        crate::style::section(ui, "설치 파일로 설치하기");
        ui.small(
            "winget으로 설치할 수 없는 프로그램(예: 라이선스가 있는 예전 버전)을 설치 파일로 \
             설치합니다. 서명된 설치 파일(.exe, .msi)만 받고, 서명이 없거나 Windows의 구성 \
             요소인 파일은 거절합니다. 설치 방법은 두 가지입니다.",
        );
        ui.small(
            "설치 요청(창 없이): 이 PC의 서비스(SYSTEM)가 관리자 권한으로, 화면 없이 설치합니다. \
             설치 옵션은 직접 적지 않고, 설치 프로그램의 종류를 고르면 그 종류의 조용한 설치 \
             옵션만 씁니다. 클릭해야 넘어가는 설치 파일은 끝나지 않아 30분 뒤에 멈춥니다. 엄격 \
             모드에서도 바로 됩니다.",
        );
        ui.small(
            "대신 눌러 주며 설치: 서비스가 설치 프로그램을 조용한 옵션 없이, 보이지 않는 \
             화면에서 띄웁니다. 설치 프로그램이 묻는 창의 글자, 단추, 체크 상자, 글자 칸을 이 탭 \
             맨 위에 옮겨 보여 주고, 고른 단추는 서비스가 대신 누릅니다. 다른 창을 여는 단추 \
             (\"찾아보기…\", \"변경…\")는 누를 수 없고, 폴더를 고르라고 하면 경로만 적어 넘깁니다. \
             그래서 엄격 모드에서도 바로 됩니다. 창 모양을 읽을 수 없는 설치 프로그램은 멈추고 \
             알려 줍니다.",
        );
        ui.small(
            "창을 보여 주고 설치: 설치 프로그램이 조용한 옵션 없이 이 화면에 창을 띄우고, \
             \"다음\"이나 \"설치\"를 직접 누릅니다. 그 창은 관리자 권한을 가지므로 \
             \"찾아보기\" 같은 곳에서 다른 프로그램도 관리자 권한으로 열 수 있습니다. 그래서 \
             엄격 모드에서는 예약된 업데이트가 되어, 확인 질문에 정해진 횟수만큼 \"예\"라고 \
             답해야 실행됩니다. 엄격 모드에서 실행하는 동안에는 명령 프롬프트, PowerShell, \
             탐색기, 레지스트리 편집기, 작업 관리자, 메모장이 그 안에서 열리면 바로 끄고, 30분이 \
             지나면 모두 끕니다.",
        );
        ui.small(if protected {
            "지금은 엄격 모드이므로 \"창을 보여 주고 설치\"는 예약된 업데이트가 됩니다."
        } else {
            "지금은 엄격 모드가 아니므로 \"창을 보여 주고 설치\"를 누르면 몇 초 뒤에 창이 뜹니다."
        });
        if !self.downloaded_installers.is_empty() {
            ui.small("다운로드 폴더의 설치 파일(누르면 아래 칸에 넣습니다):");
            ui.horizontal_wrapped(|ui| {
                for installer in &self.downloaded_installers {
                    let name = installer
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ui.small_button(&name).clicked() {
                        self.install_path = installer.to_string_lossy().to_string();
                        if name.to_lowercase().ends_with(".msi") {
                            self.install_kind = InstallerKind::Msi;
                        } else if self.install_kind == InstallerKind::Msi {
                            self.install_kind = InstallerKind::InstallShield;
                        }
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("설치 파일:");
            ui.add(
                egui::TextEdit::singleline(&mut self.install_path)
                    .hint_text(r"예: C:\Users\나\Downloads\CSP_504w_setup.exe")
                    .desired_width(360.0),
            );
        });
        ui.horizontal(|ui| {
            ui.label("설치 프로그램 종류:");
            egui::ComboBox::from_id_salt("installer_kind")
                .selected_text(self.install_kind.label())
                .show_ui(ui, |ui| {
                    for kind in InstallerKind::ALL {
                        ui.selectable_value(&mut self.install_kind, kind, kind.label());
                    }
                });
        });
        ui.small(
            "종류를 모르면 설치 파일을 만든 회사의 안내를 보세요. Clip Studio Paint는 \
             InstallShield(/s)입니다. 종류를 잘못 고르면 설치 파일이 창을 띄우고 기다리다가 30분 \
             뒤에 멈춥니다.",
        );
        let waiting = !care.pending_installs.is_empty() || care.state.installing.is_some();
        ui.horizontal(|ui| {
            let ready = !self.install_path.trim().is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("설치 요청"))
                .clicked()
            {
                self.install_message = match call_value(
                    self.session,
                    "install_program",
                    json!({ "path": self.install_path.trim(), "kind": self.install_kind }),
                ) {
                    Ok(_) => "서명을 확인했고, 서비스에 설치를 맡겼습니다. 몇 초 뒤에 시작됩니다."
                        .to_string(),
                    Err(error) => error,
                };
                self.care_fetched_at = None;
            }
            if ui
                .add_enabled(ready, egui::Button::new("대신 눌러 주며 설치"))
                .clicked()
            {
                let file_name = std::path::Path::new(self.install_path.trim())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.install_message = self.request_visible(
                    json!({
                        "action": "install",
                        "path": self.install_path.trim(),
                        "kind": self.install_kind,
                        "mode": "relayed",
                    }),
                    &format!("{file_name} 설치"),
                );
            }
            if ui
                .add_enabled(ready, egui::Button::new("창을 보여 주고 설치"))
                .clicked()
            {
                let file_name = std::path::Path::new(self.install_path.trim())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.install_message = self.request_visible(
                    json!({
                        "action": "install",
                        "path": self.install_path.trim(),
                        "kind": self.install_kind,
                    }),
                    &format!("{file_name} 설치"),
                );
            }
            if waiting {
                ui.spinner();
                ui.small(match &care.state.installing {
                    Some(name) => format!("{name} 설치 중"),
                    None => "설치를 기다리는 중".to_string(),
                });
            }
        });
        if !self.install_message.is_empty() {
            ui.small(&self.install_message);
        }
        if !care.state.installs.is_empty() {
            ui.small("최근 설치:");
        }
        for run in care.state.installs.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                InstallOutcome::Installed => (GREEN, "설치함"),
                InstallOutcome::RestartNeeded => (YELLOW, "설치함(다시 시작 필요)"),
                InstallOutcome::Failed => (RED, "실패"),
                InstallOutcome::Refused => (RED, "거절"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(&run.file_name);
                ui.small(format!("서명: {}", run.publisher));
                ui.colored_label(color, outcome);
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
        self.visible_runs_ui(ui, care, snapshot);
    }

    /// "대신 눌러 주기": the window a relayed install or uninstall shows, copied, with the
    /// user's answer sent to the service (`system_care::relay`).
    fn relay_ui(&mut self, ui: &mut egui::Ui, relay: &system_care::relay::RelayState) {
        use system_care::relay::{RelayAnswer, RelayItem, RelayPhase};
        crate::style::section(ui, "대신 눌러 주기");
        ui.group(|ui| {
            ui.strong(relay.action.describe());
            let (number, screen, answer_by) = match &relay.phase {
                RelayPhase::Starting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.small("서비스가 보이지 않는 화면에서 프로그램을 띄우는 중입니다.");
                    });
                    return;
                }
                RelayPhase::Working => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.small(
                            "프로그램이 일하는 중입니다. 무언가를 물으면 여기에 나옵니다.",
                        );
                    });
                    if !relay.answered.is_empty() {
                        ui.small(format!("답한 창: {}", relay.answered.join(", ")));
                    }
                    return;
                }
                RelayPhase::Asking {
                    number,
                    screen,
                    answer_by,
                } => (*number, screen, *answer_by),
            };
            // A new question starts from what the window shows.
            let fresh = self.relay_draft.as_ref().is_none_or(|draft| {
                draft.request_id != relay.request_id || draft.number != number
            });
            if fresh {
                self.relay_draft = Some(RelayAnswer {
                    request_id: relay.request_id.clone(),
                    number,
                    ..RelayAnswer::default()
                });
                self.relay_message.clear();
            }
            let Some(draft) = &mut self.relay_draft else {
                return;
            };
            ui.label(format!("창 {number}: {}", screen.title));
            ui.small(format!(
                "프로그램이 묻고 있습니다. {}까지 답하지 않으면 취소합니다. 단추를 누르면 \
                 서비스가 그 창의 같은 단추를 누릅니다.",
                local(answer_by)
            ));
            let mut pressed: Option<usize> = None;
            let mut index = 0;
            while index < screen.items.len() {
                match &screen.items[index] {
                    RelayItem::Text { text } => {
                        ui.label(text);
                    }
                    RelayItem::LongText { text } => {
                        egui::ScrollArea::vertical()
                            .id_salt(("relay_long_text", index))
                            .max_height(160.0)
                            .show(ui, |ui| {
                                ui.small(text);
                            });
                    }
                    RelayItem::Field {
                        text,
                        password,
                        enabled,
                    } => {
                        let value = draft.fields.entry(index).or_insert_with(|| text.clone());
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                *enabled,
                                egui::TextEdit::singleline(value)
                                    .password(*password)
                                    .desired_width(380.0),
                            );
                            if screen.path_prompt && crate::path_picker::AVAILABLE {
                                if ui.button("파일 고르기…").clicked() {
                                    if let Some(path) = crate::path_picker::pick(false) {
                                        *value = path;
                                    }
                                }
                                if ui.button("폴더 고르기…").clicked() {
                                    if let Some(path) = crate::path_picker::pick(true) {
                                        *value = path;
                                    }
                                }
                            }
                        });
                    }
                    RelayItem::Check {
                        text,
                        checked,
                        enabled,
                    } => {
                        let value = draft.checks.entry(index).or_insert(*checked);
                        ui.add_enabled(*enabled, egui::Checkbox::new(value, text));
                    }
                    RelayItem::Radio {
                        text,
                        checked,
                        enabled,
                    } => {
                        let chosen = match draft.radio {
                            Some(radio) => radio == index,
                            None => *checked,
                        };
                        if ui
                            .add_enabled(*enabled, egui::RadioButton::new(chosen, text))
                            .clicked()
                        {
                            draft.radio = Some(index);
                        }
                    }
                    RelayItem::Choice {
                        options,
                        selected,
                        enabled,
                    } => {
                        let mut choice = draft
                            .choices
                            .get(&index)
                            .copied()
                            .or(*selected)
                            .unwrap_or(0);
                        ui.add_enabled_ui(*enabled, |ui| {
                            egui::ComboBox::from_id_salt(("relay_choice", index))
                                .selected_text(options.get(choice).cloned().unwrap_or_default())
                                .show_ui(ui, |ui| {
                                    for (position, option) in options.iter().enumerate() {
                                        ui.selectable_value(&mut choice, position, option);
                                    }
                                });
                        });
                        if Some(choice) != *selected {
                            draft.choices.insert(index, choice);
                        }
                    }
                    RelayItem::Button { .. } => {
                        // Buttons side by side, as a window has them.
                        ui.horizontal_wrapped(|ui| {
                            while let Some(RelayItem::Button {
                                text,
                                enabled,
                                blocked,
                            }) = screen.items.get(index)
                            {
                                let shown = text.replace('&', "");
                                let button = ui
                                    .add_enabled(*enabled && !*blocked, egui::Button::new(&shown));
                                let button = if *blocked {
                                    button.on_disabled_hover_text(
                                        "다른 창(파일 고르기 등)을 여는 단추는 누를 수 없습니다. \
                                         관리자 권한으로 다른 프로그램을 여는 길이 되기 때문입니다.",
                                    )
                                } else {
                                    button
                                };
                                if button.clicked() {
                                    pressed = Some(index);
                                }
                                index += 1;
                            }
                        });
                        continue;
                    }
                }
                index += 1;
            }
            if let Some(button) = pressed {
                // Only what the user changed goes along.
                let mut answer = draft.clone();
                answer.button = button;
                answer.fields.retain(|field, value| {
                    matches!(screen.items.get(*field), Some(RelayItem::Field { text, .. }) if text != value)
                });
                answer.checks.retain(|check, value| {
                    matches!(screen.items.get(*check), Some(RelayItem::Check { checked, .. }) if checked != value)
                });
                self.relay_message =
                    match call_value(self.session, "relay_answer", serde_json::to_value(&answer).unwrap_or_default()) {
                        Ok(_) => format!(
                            "\"{}\"을(를) 눌렀습니다. 다음 창을 기다립니다.",
                            screen.button_text(button).unwrap_or_default().replace('&', "")
                        ),
                        Err(error) => error,
                    };
                self.care_fetched_at = None;
            }
            if !self.relay_message.is_empty() {
                ui.small(&self.relay_message);
            }
        });
    }

    /// Ask for an install or uninstall with its windows on this screen (`program_visible`):
    /// what to tell the user (in force now, or scheduled in strict mode).
    fn request_visible(&mut self, params: serde_json::Value, what: &str) -> String {
        self.care_fetched_at = None;
        // The scheduled update shows up in the settings snapshot.
        self.fetched_at = None;
        let relayed = params["mode"] == json!("relayed");
        match call_value(self.session, "program_visible", params) {
            Ok(_) if relayed => format!(
                "서비스가 보이지 않는 화면에서 {what}을(를) 시작합니다. 설치 프로그램이 무언가를 \
                 물으면 이 탭 맨 위의 \"대신 눌러 주기\"에 나옵니다."
            ),
            Ok(reply) => {
                let first_question = reply["permission"]["scheduled"]["first_question_at"]
                    .as_str()
                    .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                    .map(|time| local(time.with_timezone(&Utc)));
                match first_question {
                    Some(at) => format!(
                        "엄격 모드라서 {what}을(를) 예약된 업데이트로 만들었습니다. {at}부터 확인 \
                         질문이 나오고, 정해진 횟수만큼 \"예\"라고 답하면 이 화면에 창이 뜹니다."
                    ),
                    None => format!(
                        "{what}의 창이 몇 초 뒤에 이 화면에 뜹니다. 창의 안내대로 눌러 주세요."
                    ),
                }
            }
            Err(error) => error,
        }
    }

    /// "창을 보여 주는 설치·지우기": the runs waiting (for their permission or their turn),
    /// the one going on, and the last ones.
    fn visible_runs_ui(
        &mut self,
        ui: &mut egui::Ui,
        care: &CareStatus,
        snapshot: &SettingsSnapshot,
    ) {
        use system_care::visible::VisibleOutcome;
        if care.pending_visible.is_empty()
            && care.state.visible_running.is_none()
            && care.state.visible_runs.is_empty()
        {
            return;
        }
        ui.add_space(4.0);
        ui.strong("창을 보여 주거나 대신 눌러 주는 설치·지우기");
        let allowed: Vec<&str> = snapshot
            .files
            .get("ai_focus")
            .and_then(|settings| settings[system_care::visible::FIELD].as_array())
            .map(|labels| labels.iter().filter_map(|label| label.as_str()).collect())
            .unwrap_or_default();
        if let Some(running) = &care.state.visible_running {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small(format!("{running}: 창이 열려 있습니다(최대 30분)"));
            });
        }
        for request in &care.pending_visible {
            ui.horizontal_wrapped(|ui| {
                ui.label(request.action.describe());
                if request.mode == system_care::visible::VisibleMode::Relayed {
                    ui.colored_label(GREEN, "대신 눌러 주기");
                    ui.small("곧 시작합니다.");
                } else if allowed.contains(&request.label.as_str()) {
                    ui.colored_label(GREEN, "허락됨");
                    ui.small("이 계정이 화면에 있으면 곧 창이 뜹니다.");
                } else {
                    ui.colored_label(YELLOW, "확인 기다리는 중");
                    ui.small("예약된 업데이트의 확인 질문에 답하면 실행됩니다.");
                }
            });
        }
        for run in care.state.visible_runs.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                VisibleOutcome::Done => (GREEN, "끝남"),
                VisibleOutcome::RestartNeeded => (YELLOW, "끝남(다시 시작 필요)"),
                VisibleOutcome::Failed => (RED, "실패"),
                VisibleOutcome::Refused => (RED, "거절"),
                VisibleOutcome::NotAllowed => (YELLOW, "허락받지 못함"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(run.action.describe());
                ui.colored_label(color, outcome);
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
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
            self.downloaded_installers = downloaded_installers();
        }
        let care = match &self.care {
            Some(Ok(care)) => Some(care.clone()),
            Some(Err(error)) => {
                ui.colored_label(RED, error);
                None
            }
            None => None,
        };

        if let Some(relay) = care.as_ref().and_then(|care| care.relay.clone()) {
            self.relay_ui(ui, &relay);
        } else {
            self.relay_draft = None;
        }
        self.self_update_ui(ui, protected);
        self.confirmations_ui(ui, snapshot, protected);

        crate::style::section(ui, "프로그램 업데이트");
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
            self.installer_ui(ui, care, snapshot, protected);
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
            for edit in &edits {
                let fixes_the_lockdown = block.file == "ai_focus"
                    && self
                        .fix_now
                        .iter()
                        .any(|path| edit.path().starts_with(path.as_slice()));
                let (color, when) = if !protected {
                    (GREEN, "적용하면 바로")
                } else if fixes_the_lockdown {
                    (GREEN, "적용하면 바로(잠금을 풀기 위한 변경)")
                } else {
                    match machine::settings::direction(block.file, edit, &in_force) {
                        Direction::Looser => (YELLOW, "적용하면 예약"),
                        _ => (GREEN, "적용하면 바로"),
                    }
                };
                let described = if block.id == USAGE_RULES.id {
                    usage_rule_edit_text(edit, &current[index], &in_force)
                } else {
                    redact(&edit.describe())
                };
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, when);
                    ui.small(described);
                });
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
            json!({ "name": block.file, "content": content, "via": "settings tab" }),
        )
        .and_then(|reply| {
            serde_json::from_value::<PutOutcome>(reply).map_err(|error| error.to_string())
        });
        match reply {
            Ok(outcome) => {
                // Applied: these edits are no longer the user's pending ones.
                setting_edits::apply(&mut drafts.loaded[index], edits);
                self.fetched_at = None;
                match outcome.scheduled {
                    None => "적용했습니다. 지금부터 효력이 있습니다.".to_string(),
                    Some(scheduled) if outcome.applied.is_empty() => format!(
                        "예약했습니다. 첫 질문은 {}에 옵니다.",
                        local(scheduled.first_question_at)
                    ),
                    Some(scheduled) => format!(
                        "{}개는 바로 적용했고, 나머지는 예약했습니다. 첫 질문은 {}에 옵니다.",
                        outcome.applied.len(),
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
                ReservationOrigin::Settings => file_name(&reservation.name).to_string(),
                ReservationOrigin::TodoChange => "할 일 변경".to_string(),
                ReservationOrigin::Separate => "창을 보여 주는 설치·지우기".to_string(),
            };
            let every = interval_text(reservation.interval_seconds);
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&what);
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
                        for line in reservation.describe() {
                            ui.label(redact(&line));
                        }
                    });
                if reservation.question_due(now) {
                    changed |= self.question_ui(ui, reservation, &what);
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
                            self.message = format!("{what}의 업데이트를 거두었습니다.");
                            changed = true;
                        }
                        Err(error) => self.error = error,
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
            Err(error) => self.error = error,
        }
        true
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

/// The three files as [`file_view`] shows them, through the typed settings (as the drafts are
/// compared).
fn loaded_values(snapshot: &SettingsSnapshot) -> [Value; 3] {
    let policy: ListConfig = from_value(&file_view(snapshot, "policy"));
    let ai_focus: AiFocusConfig = from_value(&file_view(snapshot, "ai_focus"));
    let planner: PlannerConfig = from_value(&file_view(snapshot, "planner"));
    [to_value(&policy), to_value(&ai_focus), to_value(&planner)]
}

/// `values` without `updated_at`, which a file that lacks it gets anew on every read.
fn without_timestamps(mut values: [Value; 3]) -> [Value; 3] {
    for value in &mut values {
        if let Some(fields) = value.as_object_mut() {
            fields.remove("updated_at");
        }
    }
    values
}

/// Editable copies of the three files as [`file_view`] shows them, with `pending` (the user's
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
        policy: ListConfig::default(),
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

/// The program's defaults of the three files, in [`EDITABLE`] order.
fn default_values() -> [Value; 3] {
    [
        to_value(&ListConfig::default()),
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

/// Calls and estimated cost today and this month, all users together.
/// What each kind of AI call is for, in Korean: (name, what it does).
fn purpose_label(purpose: &str) -> (&str, &str) {
    match purpose {
        "focus check" => (
            "창 검사(AI 검사)",
            "창을 검사할 때 먼저 묻는 모델(Haiku)이 화면 캡처와 창 제목을 봅니다",
        ),
        "focus escalation sonnet" => (
            "창 검사(Sonnet으로 넘김)",
            "Haiku가 할 일과 관계있다고 보지 않은 창을 Sonnet이 다시 볼 때",
        ),
        "focus escalation opus" => (
            "창 검사(Opus로 넘김)",
            "Sonnet도 할 일과 관계있다고 보지 않은 창을 Opus가 다시 볼 때",
        ),
        "focus escalation" => (
            "창 검사(윗단계 모델, 예전 기록)",
            "rc.54~rc.57: Sonnet과 Opus가 다시 본 창 검사를 나누지 않고 셈",
        ),
        "focus recheck" => (
            "창 다시 검사(싼 모델)",
            "예전 버전: 이미 판정한 창을 다시 검사할 때 싼 모델이 먼저 봄",
        ),
        "access review" => ("접근 요청 심사", "차단 탭의 접근 요청"),
        "planner pick" => ("할 일 고르기", "\"할 일 받기\"를 누를 때"),
        "planner review" => ("변경 요청 심사", "끝냈다, 다른 일 받기, AI 검사 멈추기"),
        "to-do change review" => ("할 일 변경 심사", "할 일 추가, 고치기, 지우기"),
        "appointment review" => ("약속 심사", "약속 추가"),
        "week plan" => ("7일 계획", "통계 탭의 앞으로 7일 계획"),
        "assistant" => ("AI 비서(없앤 기능)", "rc.78까지 있던 AI 비서 탭의 대화"),
        "model comparison" => (
            "모델 비교",
            "질문 중 일부를 다른 크기의 모델에게도 똑같이 물어 답을 비교할 때(설정 탭의 비율)",
        ),
        "connection check" => (
            "연결 확인",
            "크레딧이 없을 때 30초마다 보내는 가장 짧은 메시지",
        ),
        // The rule simulation (설정 탭 → AI 규칙 → 시뮬레이션 돌려보기).
        "simulation: planner pick" => ("시뮬레이션: 할 일 고르기", "시뮬레이션 돌려보기"),
        "simulation: planner review" => ("시뮬레이션: 변경 요청 심사", "시뮬레이션 돌려보기"),
        "simulation: to-do change review" => ("시뮬레이션: 할 일 변경 심사", "시뮬레이션 돌려보기"),
        "simulation: appointment review" => ("시뮬레이션: 약속 심사", "시뮬레이션 돌려보기"),
        "simulation: week plan" => ("시뮬레이션: 7일 계획", "시뮬레이션 돌려보기"),
        other => (other, ""),
    }
}

/// How often Opus, Sonnet and Haiku answered as each other did, per feature, from every
/// user's sampled questions (`ai_client::comparison`), with the latest questions they
/// answered differently.
pub(crate) fn comparison_ui(ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
    use ai_client::comparison::{disagrees, summarize, ComparisonRecord, COMPARED_MODELS};
    let mut records: Vec<ComparisonRecord> = snapshot
        .usage
        .values()
        .flat_map(|value| from_value::<UsageLog>(value).comparisons)
        .collect();
    records.sort_by_key(|record| record.at);
    crate::style::section(ui, "모델 비교");
    ui.small(
        "질문 중 일부(설정 탭의 비율)를 Opus, Sonnet, Haiku에게 한 번씩 똑같이 묻고, 세 모델이 서로 \
         같은 답을 했는지 셉니다. 설정에서 고른 모델과 상관없이 세 모델에게 모두 묻습니다. 표의 칸은 \
         왼쪽 모델과 위쪽 모델이 같은 답을 한 비율입니다. \"느슨\"은 위쪽 모델이 왼쪽 모델보다 \
         느슨하게 답한 비율입니다(왼쪽 모델이 딴짓이라고 본 창을 할 일이라고 봄, 왼쪽 모델이 거절한 \
         요청을 승인함). 할 일 고르기는 답에 방향이 없어 \"느슨\"을 세지 않습니다. 답이 \
         달라도 둘 다 괜찮을 수 있으니, 아래의 예를 읽고 판단하세요.",
    );
    if records.is_empty() {
        ui.label("아직 비교한 질문이 없습니다.");
        return;
    }
    fn model_name(model: &str) -> &str {
        match model {
            "claude-opus-5-5" => "Opus",
            "claude-sonnet-5-5" => "Sonnet",
            "claude-haiku-5-5" => "Haiku",
            other => other,
        }
    }
    let percent = |part: usize, whole: usize| {
        if whole == 0 {
            "-".to_string()
        } else {
            format!(
                "{:.0}% ({part}/{whole})",
                part as f64 / whole as f64 * 100.0
            )
        }
    };
    for feature in summarize(&records) {
        ui.add_space(6.0);
        ui.strong(format!(
            "{} — 질문 {}개",
            purpose_label(&feature.purpose).0,
            feature.samples
        ));
        egui::Grid::new(("model_comparison", feature.purpose.as_str()))
            .striped(true)
            .num_columns(COMPARED_MODELS.len() + 1)
            .show(ui, |ui| {
                ui.label("");
                for column in COMPARED_MODELS {
                    ui.strong(model_name(column));
                }
                ui.end_row();
                for row in COMPARED_MODELS {
                    ui.strong(model_name(row));
                    for column in COMPARED_MODELS {
                        if row == column {
                            ui.weak("-");
                            continue;
                        }
                        let tally = feature
                            .pairs
                            .get(&(row.to_string(), column.to_string()))
                            .cloned()
                            .unwrap_or_default();
                        let mut cell = percent(tally.agreed, tally.compared);
                        if feature.has_direction && tally.compared > 0 {
                            cell.push_str(&format!(
                                " · 느슨 {:.0}%",
                                tally.risky as f64 / tally.compared as f64 * 100.0
                            ));
                        }
                        ui.label(cell);
                    }
                    ui.end_row();
                }
            });
        let failed: Vec<String> = COMPARED_MODELS
            .iter()
            .filter_map(|model| {
                feature
                    .errors
                    .get(*model)
                    .map(|count| format!("{} {count}번", model_name(model)))
            })
            .collect();
        if !failed.is_empty() {
            ui.small(format!("실패한 질문(세지 않음): {}", failed.join(", ")));
        }
    }
    let differing: Vec<&ComparisonRecord> = records
        .iter()
        .rev()
        .filter(|record| disagrees(record))
        .take(20)
        .collect();
    egui::CollapsingHeader::new(format!("답이 다른 질문(최근 {}개)", differing.len()))
        .id_salt("comparison_differences")
        .show(ui, |ui| {
            for record in differing {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(purpose_label(&record.purpose).0);
                        ui.weak(local(record.at));
                    });
                    if !record.asked.is_empty() {
                        ui.small(&record.asked);
                    }
                    // Opus, Sonnet, Haiku, then any other model.
                    let mut answers: Vec<(&String, &ai_client::comparison::ComparedAnswer)> =
                        record.answers.iter().collect();
                    answers.sort_by_key(|(model, _)| {
                        ai_client::comparison::COMPARED_MODELS
                            .iter()
                            .position(|compared| compared == model)
                            .unwrap_or(usize::MAX)
                    });
                    for (model, answer) in answers {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(format!("{}:", model_name(model)));
                            ui.label(&answer.key);
                            if !answer.detail.is_empty() {
                                ui.weak(&answer.detail);
                            }
                        });
                    }
                });
            }
        });
}

/// How often a window check was passed on from Haiku to Sonnet and from Sonnet to Opus, of
/// every user (the owner: "창 검사에서 fallback이 얼마나 되었는지 알려주는 창도 띄워주도록").
pub(crate) fn escalation_ui(ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
    const FIRST: &str = "focus check";
    const TO_SONNET: &str = "focus escalation sonnet";
    const TO_OPUS: &str = "focus escalation opus";
    const UNSPLIT: &str = "focus escalation";
    let columns = UsageColumns::gather(snapshot);
    crate::style::section(ui, "창 검사 단계");
    ui.small(
        "창 검사는 Haiku에게 먼저 묻습니다. Haiku가 딴짓으로 본 창과 답에서 빠진 창만 Sonnet에게 \
         넘기고, Sonnet도 딴짓으로 본 창만 Opus에게 넘깁니다. 넘긴 비율이 높을수록 비용이 많이 듭니다. \
         비율은 Haiku 검사 수에 대한 비율입니다.",
    );
    let calls = |rows: &BTreeMap<String, Vec<Totals>>, purpose: &str| -> Vec<Totals> {
        UsageColumns::column_totals(rows, Some(purpose))
    };
    let share = |part: u64, whole: u64| {
        if whole == 0 {
            format!("{part}번")
        } else {
            format!("{part}번 ({:.0}%)", part as f64 / whole as f64 * 100.0)
        }
    };
    // One row per day, newest first, and a row for the last 24 hours on top.
    let mut table: Vec<(String, [Totals; 4])> = Vec::new();
    let mut add_rows = |rows: &BTreeMap<String, Vec<Totals>>,
                        labels: Vec<String>,
                        sum_all: bool| {
        let parts = [FIRST, TO_SONNET, TO_OPUS, UNSPLIT].map(|purpose| calls(rows, purpose));
        let width = labels.len();
        let mut lines: Vec<(String, [Totals; 4])> = (0..width)
            .map(|column| {
                (
                    labels[column].clone(),
                    [0, 1, 2, 3].map(|part| parts[part].get(column).cloned().unwrap_or_default()),
                )
            })
            .collect();
        if sum_all {
            let mut summed: [Totals; 4] = Default::default();
            for (_, line) in &lines {
                for (sum, part) in summed.iter_mut().zip(line) {
                    sum.merge(part);
                }
            }
            lines = vec![("최근 24시간".to_string(), summed)];
        }
        table.extend(lines);
    };
    add_rows(
        &columns.by_hour,
        vec![String::new(); columns.hours.len()],
        true,
    );
    add_rows(
        &columns.by_day,
        columns
            .days
            .iter()
            .map(|date| date.format("%m-%d").to_string())
            .collect(),
        false,
    );
    egui::Grid::new("check_escalation")
        .striped(true)
        .num_columns(5)
        .show(ui, |ui| {
            for heading in [
                "기간",
                "Haiku 검사",
                "Sonnet으로 넘김",
                "Opus로 넘김",
                "창 검사 비용",
            ] {
                ui.strong(heading);
            }
            ui.end_row();
            for (label, [first, to_sonnet, to_opus, unsplit]) in &table {
                ui.label(label);
                ui.label(format!("{}번", first.calls));
                ui.label(share(to_sonnet.calls, first.calls));
                ui.label(share(to_opus.calls, first.calls));
                ui.label(format!(
                    "${:.2}",
                    first.cost_usd + to_sonnet.cost_usd + to_opus.cost_usd + unsplit.cost_usd
                ));
                ui.end_row();
            }
        });
    let unsplit: u64 = table.iter().skip(1).map(|(_, line)| line[3].calls).sum();
    if unsplit > 0 {
        ui.small(format!(
            "rc.57까지는 Sonnet과 Opus가 다시 본 검사를 나누지 않고 셌습니다. 최근 7일의 그 기록 \
             {unsplit}번은 넘김 칸에 넣지 않았습니다(비용에는 들어 있습니다)."
        ));
    }
}

/// Every user's usage in the last seven days (one column per local day) and in
/// the last 24 hours (one column per hour), per feature; the newest first, so today shows
/// without scrolling. The owner: "최근 7일을 하루하루
/// 보여줘. 그래야 내가 하루 보고 하루 고치고 하루 보고 하루 고치고 하지" and "최근 24시간
/// AI 사용량도 같은 포멧으로 보여줘".
struct UsageColumns {
    days: Vec<chrono::NaiveDate>,
    hours: Vec<DateTime<Utc>>,
    /// Feature -> totals per day, and per hour.
    by_day: BTreeMap<String, Vec<Totals>>,
    by_hour: BTreeMap<String, Vec<Totals>>,
}

impl UsageColumns {
    fn gather(snapshot: &SettingsSnapshot) -> Self {
        let today = Local::now().date_naive();
        let days: Vec<chrono::NaiveDate> = (0..7)
            .map(|back| today - chrono::Duration::days(back))
            .collect();
        let this_hour = ai_client::usage::start_of_hour(Utc::now());
        let hours: Vec<DateTime<Utc>> = (0..24)
            .map(|back| this_hour - chrono::Duration::hours(back))
            .collect();
        let mut by_day: BTreeMap<String, Vec<Totals>> = BTreeMap::new();
        let mut by_hour: BTreeMap<String, Vec<Totals>> = BTreeMap::new();
        for value in snapshot.usage.values() {
            let log: UsageLog = from_value(value);
            for (column, date) in days.iter().enumerate() {
                for (purpose, totals) in log.day(*date).by_purpose {
                    by_day
                        .entry(purpose)
                        .or_insert_with(|| vec![Totals::default(); days.len()])[column]
                        .merge(&totals);
                }
            }
            for (column, hour) in hours.iter().enumerate() {
                let Some(bucket) = log.hours.get(hour) else {
                    continue;
                };
                for (purpose, totals) in &bucket.by_purpose {
                    by_hour
                        .entry(purpose.clone())
                        .or_insert_with(|| vec![Totals::default(); hours.len()])[column]
                        .merge(totals);
                }
            }
        }
        Self {
            days,
            hours,
            by_day,
            by_hour,
        }
    }

    /// What one feature (or all, `None`) cost in each column.
    fn column_totals(rows: &BTreeMap<String, Vec<Totals>>, purpose: Option<&str>) -> Vec<Totals> {
        let width = rows.values().next().map_or(0, Vec::len);
        let mut sums = vec![Totals::default(); width];
        for (row_purpose, totals) in rows {
            if purpose.is_none_or(|wanted| wanted == row_purpose) {
                for (sum, totals) in sums.iter_mut().zip(totals) {
                    sum.merge(totals);
                }
            }
        }
        sums
    }
}

/// One table of [`UsageColumns`]: a row per feature (most expensive first), a column per day or
/// hour, and a total row and column. A cell shows the cost and the calls; its tooltip, the
/// tokens and the average per call.
fn usage_table(
    ui: &mut egui::Ui,
    id: &str,
    headings: &[String],
    rows: &BTreeMap<String, Vec<Totals>>,
) {
    if rows.is_empty() {
        ui.label("AI를 부르지 않았습니다.");
        return;
    }
    let sum = |totals: &[Totals]| {
        let mut sum = Totals::default();
        for column in totals {
            sum.merge(column);
        }
        sum
    };
    let mut ordered: Vec<(&String, &Vec<Totals>)> = rows.iter().collect();
    ordered.sort_by(|left, right| sum(right.1).cost_usd.total_cmp(&sum(left.1).cost_usd));
    let cell = |ui: &mut egui::Ui, totals: &Totals| {
        if totals.calls == 0 {
            ui.weak("-");
            return;
        }
        ui.label(format!("${:.2}\n{}번", totals.cost_usd, totals.calls))
            .on_hover_text(format!(
                "입력 {} 토큰(캐시 읽기 {}, 캐시 쓰기 {}) · 출력 {} 토큰 · 한 번에 평균 ${:.4}",
                totals.input_tokens + totals.cache_read_tokens + totals.cache_write_tokens,
                totals.cache_read_tokens,
                totals.cache_write_tokens,
                totals.output_tokens,
                totals.cost_usd / totals.calls as f64
            ));
    };
    egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| {
        egui::Grid::new(id)
            .striped(true)
            .num_columns(headings.len() + 2)
            .show(ui, |ui| {
                ui.strong("기능");
                for heading in headings {
                    ui.strong(heading);
                }
                ui.strong("합계");
                ui.end_row();
                for (purpose, totals) in &ordered {
                    let (name, what) = purpose_label(purpose);
                    ui.label(name).on_hover_text(what);
                    for column in totals.iter() {
                        cell(ui, column);
                    }
                    cell(ui, &sum(totals));
                    ui.end_row();
                }
                let all = UsageColumns::column_totals(rows, None);
                ui.strong("합계");
                for column in &all {
                    cell(ui, column);
                }
                cell(ui, &sum(&all));
                ui.end_row();
            });
    });
}

/// The AI usage of every user, per feature: the last seven days one day at a time, and the
/// last 24 hours one hour at a time.
pub(crate) fn usage_ui(ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
    let columns = UsageColumns::gather(snapshot);
    ui.strong("최근 7일 AI 사용량(하루씩, 추정)");
    let weekday = |date: &chrono::NaiveDate| {
        ["월", "화", "수", "목", "금", "토", "일"][date.weekday().num_days_from_monday() as usize]
    };
    let day_headings: Vec<String> = columns
        .days
        .iter()
        .map(|date| format!("{} ({})", date.format("%m-%d"), weekday(date)))
        .collect();
    usage_table(ui, "usage_by_day", &day_headings, &columns.by_day);
    ui.add_space(8.0);
    ui.strong("최근 24시간 AI 사용량(한 시간씩, 추정)");
    let hour_headings: Vec<String> = columns
        .hours
        .iter()
        .map(|hour| hour.with_timezone(&Local).format("%d일 %H시").to_string())
        .collect();
    usage_table(ui, "usage_by_hour", &hour_headings, &columns.by_hour);
    ui.small(
        "비용은 토큰 수와 가격표로 계산한 추정입니다. 실제 청구액은 Claude Console에서 확인하세요. 기능 \
         이름 위에 마우스를 올리면 그 기능이 언제 AI를 부르는지, 칸 위에 올리면 토큰과 한 번에 \
         평균 비용이 나옵니다. 표가 넓으면 옆으로 밉니다. 시간별 기록은 이 버전부터 쌓입니다.",
    );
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

/// Whether this PC syncs with other devices, and how the last sync went (`docs/sync.md`).
/// Logging in is at the top of this tab ([`crate::login`]).
fn sync_ui(ui: &mut egui::Ui, sync: Option<&agent_api::user_api::SyncStatus>) {
    crate::style::section(ui, "기기 동기화");
    let Some(sync) = sync else {
        ui.weak(
            "이 PC는 다른 기기와 동기화하지 않습니다. 동기화를 켜려면 이 탭 맨 위의 \
             \"여러 기기 동기화: 서버에 로그인하거나 회원가입하기\"를 엽니다.",
        );
        return;
    };
    ui.label(format!(
        "이 PC는 \"{}\"라는 이름으로 {} 서버와 동기화합니다.",
        sync.device_id, sync.server_url
    ));
    match sync.last_success {
        Some(time) => ui.label(format!(
            "마지막 동기화: {}",
            time.with_timezone(&chrono::Local)
                .format("%m월 %d일 %H:%M:%S")
        )),
        None => ui.label("아직 한 번도 동기화하지 못했습니다."),
    };
    if let Some(error) = &sync.last_error {
        crate::style::notice(
            ui,
            crate::style::Tone::Error,
            format!("마지막 동기화가 실패했습니다: {error}"),
        );
    }
    for refusal in &sync.refused {
        ui.colored_label(YELLOW, format!("서버가 받아들이지 않은 변경: {refusal}"));
    }
    if sync.behind {
        ui.colored_label(
            YELLOW,
            "이 PC는 새 버전을 저절로 받아 설치하고, 설치가 끝나면 다시 동기화합니다. 몇 분 뒤에도 \
             그대로이면 설정 탭 → 시스템 → 이 프로그램 업데이트에서 직접 업데이트하세요.",
        );
    }
    for device in &sync.outdated_devices {
        ui.colored_label(
            YELLOW,
            format!(
                "업데이트해야 다시 동기화하는 다른 PC: {device} (그 PC가 켜지면 저절로 업데이트합니다)"
            ),
        );
    }
    if !sync.outdated_devices.is_empty()
        || sync
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("업데이트"))
    {
        ui.hyperlink_to(
            "새 버전 내려받기(릴리스 페이지)",
            "https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases",
        );
    }
    devices_ui(ui, sync);
}

/// The paired devices with their version and last sync. The server keeps the list itself:
/// a device that has not synced for 30 days leaves it (never one whose administrator may end
/// the strict mode), and a computer logs in again by itself (the owner: "기기 자동 삭제·추가
/// 기능을 서버에 추가하고 유저 manual 삭제는 없애기").
fn devices_ui(ui: &mut egui::Ui, sync: &agent_api::user_api::SyncStatus) {
    if sync.device_details.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("서버에 붙은 기기({}대)", sync.device_details.len()))
        .id_salt("sync_devices")
        .show(ui, |ui| {
            ui.small(format!(
                "서버가 기기 목록을 저절로 관리합니다. 새 컴퓨터는 로그인하면 붙고, 같은 컴퓨터는 \
                 다시 설치해도 같은 기기로 붙습니다. {}일 동안 동기화하지 않은 기기는 서버가 목록에서 \
                 지웁니다. 다만 엄격 모드를 끌 수 있는 컴퓨터는 지우지 않습니다. 지운 컴퓨터를 다시 \
                 켜서 쓰면 저절로 다시 붙습니다.",
                agent_api::user_api::DEVICE_PRUNE_DAYS
            ));
            egui::Grid::new("sync_device_list")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    for heading in ["기기", "이름", "버전", "마지막 동기화"] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for device in &sync.device_details {
                        let this_pc = device.id == sync.device_id;
                        ui.label(if this_pc {
                            format!("{} (이 PC)", device.id)
                        } else {
                            device.id.clone()
                        });
                        ui.label(&device.name);
                        ui.label(if device.version.is_empty() {
                            "?"
                        } else {
                            device.version.as_str()
                        });
                        ui.label(device.last_seen.map_or("없음".to_string(), |seen| {
                            seen.with_timezone(&chrono::Local)
                                .format("%m월 %d일 %H:%M")
                                .to_string()
                        }));
                        ui.end_row();
                    }
                });
        });
}

/// A sync device as "name (id)", with "— 이 컴퓨터" for this PC.
fn device_label(sync: &agent_api::user_api::SyncStatus, id: &str) -> String {
    let named = sync
        .devices
        .iter()
        .find(|(device_id, _)| device_id == id)
        .map(|(_, name)| {
            if name == id {
                name.clone()
            } else {
                format!("{name} ({id})")
            }
        })
        .unwrap_or_else(|| id.to_string());
    if id == sync.device_id {
        format!("{named} — 이 컴퓨터")
    } else {
        named
    }
}

/// The installers (`.exe`, `.msi`) in the user's Downloads folder, newest first, at most 8.
fn downloaded_installers() -> Vec<PathBuf> {
    let Some(folder) = directories::UserDirs::new()
        .and_then(|user_folders| user_folders.download_dir().map(PathBuf::from))
    else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut installers: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let extension = path.extension()?.to_string_lossy().to_lowercase();
            if extension != "exe" && extension != "msi" {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    installers.sort_by(|first, second| second.0.cmp(&first.0));
    installers
        .into_iter()
        .take(8)
        .map(|(_, path)| path)
        .collect()
}

/// Responsibility: Hold a code made for the phone app and what to type next to it.
struct PhoneCode {
    code: String,
    expires_at: DateTime<Utc>,
    /// The sync server's address, typed into the app.
    server: String,
    /// Where the phone downloads the app.
    app: String,
    /// `app` as a QR code, made the first time it shows.
    app_qr: Option<egui::TextureHandle>,
}

/// `text` as a QR code a phone camera reads (black on white, whatever the theme).
fn qr_code(ui: &mut egui::Ui, text: &str, texture: &mut Option<egui::TextureHandle>) {
    const MODULE_PIXELS: usize = 4;
    const QUIET_MODULES: usize = 4;
    if texture.is_none() {
        let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
            return;
        };
        let modules = code.width();
        let colors = code.to_colors();
        let side = (modules + 2 * QUIET_MODULES) * MODULE_PIXELS;
        let mut image = egui::ColorImage::new([side, side], egui::Color32::WHITE);
        for (index, color) in colors.iter().enumerate() {
            if *color != qrcode::Color::Dark {
                continue;
            }
            let column = (index % modules + QUIET_MODULES) * MODULE_PIXELS;
            let row = (index / modules + QUIET_MODULES) * MODULE_PIXELS;
            for pixel_row in row..row + MODULE_PIXELS {
                for pixel_column in column..column + MODULE_PIXELS {
                    image.pixels[pixel_row * side + pixel_column] = egui::Color32::BLACK;
                }
            }
        }
        *texture = Some(ui.ctx().load_texture(
            "phone app link",
            image,
            egui::TextureOptions::NEAREST,
        ));
    }
    if let Some(texture) = texture {
        ui.image((texture.id(), egui::vec2(180.0, 180.0)));
    }
}

/// `text` in bold with a "복사" button next to it.
fn copyable(ui: &mut egui::Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(text);
        if ui.small_button("복사").clicked() {
            ui.ctx().copy_text(text.to_string());
        }
    });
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

/// The list of program usage rules: when each applies and what it says, a button to take it
/// off, and one to add a rule (the owner: "프로그램 사용 규칙은 리스트 형식").
/// One change to the program usage rules in words, e.g. "규칙 추가·바꿈: 취미 생활일 경우 → 노래 듣는 걸 허용"
/// (the generic line would show the rule's JSON).
fn usage_rule_edit_text(edit: &Edit, draft: &Value, in_force: &Value) -> String {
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
        file.get("usage_rules")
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

fn usage_rules_ui(ui: &mut egui::Ui, rules: &mut Vec<task_planner::UsageRule>) {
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
                egui::TextEdit::singleline(&mut rule.when).hint_text("예: 취미 생활일 경우"),
            );
            ui.add_sized(
                [rule_width, row_height],
                egui::TextEdit::singleline(&mut rule.rule).hint_text("예: 노래 듣는 걸 허용"),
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
