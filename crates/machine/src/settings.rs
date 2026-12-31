//! Responsibility: Let users edit the settings through their agent; once the settings are
//! protected, keep every looser edit as a scheduled update that takes effect only after the
//! user confirmed it the number of times set in `planner.json` (`confirmations`; by default
//! three times, two days apart); and turn the protection on (one way).
//!
//! The settings (`ai_focus.json`, `planner.json` — the last one also holds the
//! planner's AI instructions and the life rules) sit in the data folder, which only SYSTEM and
//! Administrators can write; the user works in a standard account. The program does not tell
//! accounts apart. The agent (SYSTEM) reads them for any local user who asks ([`snapshot`])
//! and saves what the user sends ([`put`]); the Focus app's Settings tab and the Claude
//! Desktop connector are built on this.
//!
//! - **setup** (right after installing, `settings_protection.json` missing): a saved file
//!   takes effect at once, so the user can set everything up;
//! - **protected** ([`protect`], one way; nothing in the program turns it off): a saved file
//!   is split into edits ([`crate::setting_edits`]). Edits that make the rules stricter (block
//!   more, allow less, check more closely) take effect at once, unless the same item of the
//!   settings has a looser one too: an item changes as a whole. Each other item is kept as a
//!   scheduled update of its own ([`Reservation`], `settings_reservations.json`), with its own
//!   questions (the owner: "항목마다 따로 묻게 바꿔줘"). The set interval (by
//!   default two days) after it was scheduled the Focus app asks "is this update really
//!   right?"; each "yes" ([`answer`]) brings the next question the same interval after the
//!   answer, and the set number of "yes" answers in a row (by default three) puts it in
//!   force. The update keeps the numbers in force when it was scheduled. One "no" rejects it. A question waits until it is answered. Saving
//!   other looser edits of an item replaces that item's scheduled update and starts over; the
//!   updates of the other items go on.
//! - A to-do change the AI rejected can be scheduled the same way ([`schedule`]), with
//!   with its own numbers (by default three questions, two hours apart).
//!
//! So a change made in an irrational moment cannot take effect before the user has stood by
//! it on three different days. (Windows cannot stop an administrator account from deleting
//! these files or the service; the user does not work in one. Standard users cannot change
//! the system clock, so the waiting cannot be skipped by setting the clock forward.)

use crate::setting_edits::{self, Direction, Edit, SettingsFile};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::Path;

/// The rules whose settings a user may edit. Each rule describes its own file (name, how to
/// read it, which edits are stricter); this list is the only place that names them.
/// `machine.json` (which accounts are managed) is not among them.
/// (`policy.json`, the always-blocked programs, was one until rc.139: the owner removed it,
/// "항상 막을 프로그램/웹사이트 기능은 삭제하자".)
pub const SETTINGS_FILES: [&SettingsFile; 2] = [
    &ai_window_check::SETTINGS_FILE,
    &task_planner::SETTINGS_FILE,
];

/// [`SETTINGS_FILES`] as (name, file in the data folder), in the same order.
pub const EDITABLE: [(&str, &str); 2] = {
    let mut pairs = [("", ""); 2];
    let mut index = 0;
    while index < SETTINGS_FILES.len() {
        pairs[index] = (SETTINGS_FILES[index].name, SETTINGS_FILES[index].file_name);
        index += 1;
    }
    pairs
};

/// Which way `edit` of the settings file `name` moves the rules, as that file's rule says
/// (an unknown file: looser, so it is never applied at once).
pub fn direction(name: &str, edit: &Edit, in_force: &Value) -> Direction {
    SETTINGS_FILES
        .iter()
        .find(|file| file.name == name)
        .map_or(Direction::Looser, |file| {
            setting_edits::direction(file, edit, in_force)
        })
}

/// `edits` of the settings file `name` in two: those that take effect at once in strict mode and
/// those that are scheduled ([`setting_edits::split`]; an unknown file: all scheduled).
pub fn split(name: &str, edits: Vec<Edit>, in_force: &Value) -> (Vec<Edit>, Vec<Edit>) {
    match SETTINGS_FILES.iter().find(|file| file.name == name) {
        Some(file) => setting_edits::split(file, edits, in_force),
        None => (Vec::new(), edits),
    }
}

/// `edits` of the settings file `name`, one group per item ([`setting_edits::by_item`]; an
/// unknown file: all in one).
fn by_item(name: &str, edits: Vec<Edit>) -> Vec<Vec<Edit>> {
    match SETTINGS_FILES.iter().find(|file| file.name == name) {
        Some(file) => setting_edits::by_item(file, edits),
        None if edits.is_empty() => Vec::new(),
        None => vec![edits],
    }
}

/// Whether `left` and `right`, each the edits of one item of the file `name`, are of the same
/// item.
fn same_item(name: &str, left: &[Edit], right: &[Edit]) -> bool {
    by_item(name, [left, right].concat()).len() == 1
}

/// Which of `edits` wait for the confirmations in strict mode, once `whole` (every change of
/// the file `name` from what is in force, these edits included) is saved: the ones of an item
/// that is scheduled.
pub fn waiting(name: &str, edits: &[Edit], whole: Vec<Edit>, in_force: &Value) -> Vec<Edit> {
    let Some(file) = SETTINGS_FILES.iter().find(|file| file.name == name) else {
        return edits.to_vec();
    };
    let items: Vec<Vec<Vec<String>>> = split(name, whole, in_force)
        .1
        .iter()
        .map(|edit| setting_edits::item_of(file, edit.path()))
        .collect();
    edits
        .iter()
        .filter(|edit| items.contains(&setting_edits::item_of(file, edit.path())))
        .cloned()
        .collect()
}

/// "Yes" answers in a row that put a scheduled update in force, for updates scheduled by
/// versions that did not record their own number.
const OLD_APPROVALS_NEEDED: usize = 3;

pub(crate) const PROTECTION_FILE: &str = "settings_protection.json";
/// The name of the protection in scheduled updates (adding a computer whose administrator may
/// end it). Not an editable setting: `put` refuses it.
const PROTECTION_EDIT_NAME: &str = "protection";
const RESERVATIONS_FILE: &str = "settings_reservations.json";
/// Written by versions that had a settings lock: its presence means the settings were
/// protected; pending edits of that time become scheduled updates.
const OLD_LOCK_FILE: &str = "settings_lock.json";
const OLD_PENDING_FILE: &str = "settings_pending.json";
const HISTORY_CAPACITY: usize = 50;

/// Time between scheduling a settings update and its first question, and between an answer
/// and the next question, for updates of versions that did not record their own.
const SETTINGS_QUESTION_INTERVAL_SECONDS: i64 = 2 * 24 * 3600;

/// The confirmation numbers in force (`planner.json`'s `confirmations`).
pub fn confirmations(data_directory: &Path) -> task_planner::Confirmations {
    serde_json::from_value::<task_planner::PlannerConfig>(read_json(
        &data_directory
            .join(file_of(task_planner::SETTINGS_FILE.name).expect("planner is editable")),
    ))
    .map(|planner| planner.confirmations)
    .unwrap_or_default()
}

/// `DW_SETTINGS_CONFIRM_INTERVAL_SECONDS` replaces every interval, for tests; only an
/// administrator can set the service's environment.
fn question_interval(interval_seconds: i64) -> Duration {
    std::env::var("DW_SETTINGS_CONFIRM_INTERVAL_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse::<i64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::seconds)
        .unwrap_or_else(|| Duration::seconds(interval_seconds))
}

/// Held while a settings file or the scheduled updates are read, changed and written back,
/// so two requests at once (the Focus app and Claude Desktop) cannot lose each other's change.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn settings_interval() -> i64 {
    SETTINGS_QUESTION_INTERVAL_SECONDS
}

fn old_approvals_needed() -> usize {
    OLD_APPROVALS_NEEDED
}

/// Responsibility: Record when the settings were protected, and how the protection may end.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Protection {
    pub protected_since: Option<DateTime<Utc>>,
    /// Files from before the options were permanent.
    pub mode: ProtectionMode,
    /// When it was paused ([`pause`]): it is then off until `protected_since`, and on again by
    /// itself at that time, on every device the file reached by sync. `None`: not paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<DateTime<Utc>>,
}

/// Responsibility: Say how a protection may be turned off (chosen when protecting, like
/// Cold Turkey's lock options).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProtectionMode {
    /// Never, from inside the program.
    #[default]
    Permanent,
    /// Not before `until`; then with one press.
    Until { until: DateTime<Utc> },
    /// Only by a program run with administrator rights (Windows asks for an administrator's
    /// approval, `digital-wellbeing-service settings-unlock`), and only on one of the
    /// computers listed ([`Self::administrator_devices`]): their administrators, not another
    /// computer's (the owner: "어느 컴퓨터의 관리자가 끌 수 있나를 리스트 형식으로 만들어서").
    /// An empty list (a PC that does not sync) means any administrator of this PC; once the PC
    /// syncs, the list is filled with the computers registered then
    /// ([`pin_administrator_devices`]), so a computer added later cannot end it.
    Administrator {
        /// The one computer older versions named; kept as the list's first for them.
        #[serde(default)]
        device: Option<String>,
        /// The sync devices whose administrator may end the protection.
        #[serde(default)]
        devices: Vec<String>,
    },
    /// With the password set when protecting (kept as a hash only).
    Password {
        password: crate::password::PasswordHash,
    },
}

/// Responsibility: Carry the protection the user chose (the password in plain text, only
/// until it is hashed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProtectionChoice {
    Permanent,
    Until {
        until: DateTime<Utc>,
    },
    Administrator {
        /// One sync device whose administrator may turn it off (older Focus apps).
        #[serde(default)]
        device: Option<String>,
        /// The sync devices whose administrator may turn it off (empty: any administrator of
        /// a PC that does not sync).
        #[serde(default)]
        devices: Vec<String>,
    },
    Password {
        password: String,
    },
}

impl ProtectionMode {
    /// The computers whose administrator may end an administrator protection: its list and
    /// the one computer older versions named. Empty: any administrator (or not such a
    /// protection).
    pub fn administrator_devices(&self) -> Vec<String> {
        let ProtectionMode::Administrator { device, devices } = self else {
            return Vec::new();
        };
        let mut all = devices.clone();
        if let Some(device) = device {
            if !all.contains(device) {
                all.push(device.clone());
            }
        }
        all
    }

    /// An administrator protection for exactly `devices` (the first one also as `device`, for
    /// older versions).
    fn administrator_for(devices: Vec<String>) -> Self {
        ProtectionMode::Administrator {
            device: devices.first().cloned(),
            devices,
        }
    }
}

/// Responsibility: Carry how the user asks to turn the protection off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlock<'a> {
    /// A press of the button (a time protection whose time is over).
    Press,
    /// The password of a password protection.
    Password(&'a str),
    /// The program runs with administrator rights, on this sync device (`None`: this PC does
    /// not sync).
    Administrator { device: Option<String> },
}

/// This PC's sync device id (`sync.json`), if it syncs.
pub fn this_device_id(data_directory: &Path) -> Option<String> {
    let config: Value =
        serde_json::from_str(&fs::read_to_string(data_directory.join("sync.json")).ok()?).ok()?;
    config["device_id"].as_str().map(str::to_string)
}

/// The shortest time protection: shorter would be no protection at all.
pub const MIN_PROTECTION_MINUTES: i64 = 10;

/// Responsibility: Say where a scheduled update came from, which decides how it is replaced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationOrigin {
    /// The looser edits of one item of a saved settings file; saving other edits of the item
    /// replaces it.
    #[default]
    Settings,
    /// One to-do or appointment change the AI rejected (or could not review) and the user
    /// scheduled anyway.
    TodoChange,
    /// One permission of its own ([`put_separately`]), such as a program run with its windows
    /// on the screen; saving the settings file again leaves it alone.
    Separate,
}

/// Responsibility: Hold one scheduled update of a settings file and the answers it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reservation {
    pub id: String,
    /// One of the [`EDITABLE`] names.
    pub name: String,
    /// What changes, field by field; applied to the file as it is when the update takes
    /// effect.
    #[serde(default)]
    pub edits: Vec<Edit>,
    pub scheduled_at: DateTime<Utc>,
    /// Who scheduled it, as the caller said ("settings tab", "claude desktop").
    pub via: String,
    /// When the user answered "yes", oldest first.
    #[serde(default)]
    pub approvals: Vec<DateTime<Utc>>,
    #[serde(default)]
    pub origin: ReservationOrigin,
    /// Seconds between questions (by default two days for settings, two hours for a to-do
    /// change), as set when it was scheduled.
    #[serde(default = "settings_interval")]
    pub interval_seconds: i64,
    /// "Yes" answers that put it in force (by default three), as set when it was scheduled.
    #[serde(default = "old_approvals_needed")]
    pub approvals_needed: usize,
    /// What the user wrote about it (a to-do change's request and reason).
    #[serde(default)]
    pub note: String,
    /// The whole new file, as versions before field-level edits kept it; turned into
    /// `edits` when read.
    #[serde(default, skip_serializing)]
    content: Option<Value>,
}

impl Reservation {
    /// When the next "is this update really right?" question is due.
    pub fn next_question_at(&self) -> DateTime<Utc> {
        self.approvals.last().copied().unwrap_or(self.scheduled_at)
            + question_interval(self.interval_seconds)
    }

    /// One line per edit, for the Settings tab.
    pub fn describe(&self) -> Vec<String> {
        self.edits.iter().map(Edit::describe).collect()
    }

    pub fn question_due(&self, now: DateTime<Utc>) -> bool {
        now >= self.next_question_at()
    }
}

/// Responsibility: Say how a scheduled update ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationOutcome {
    /// Confirmed the needed number of times: in force.
    Applied,
    /// The user answered "no".
    Rejected,
    /// The user withdrew it before it was confirmed enough times.
    Withdrawn,
    /// The same item was saved again; the newer update replaced this one.
    Replaced,
}

/// Responsibility: Remember how a past scheduled update ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReservationRecord {
    pub id: String,
    pub name: String,
    pub via: String,
    pub scheduled_at: DateTime<Utc>,
    pub outcome: ReservationOutcome,
    pub at: DateTime<Utc>,
}

/// Responsibility: Hold the scheduled updates and how earlier ones ended.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Reservations {
    pub scheduled: Vec<Reservation>,
    /// Newest last.
    pub history: VecDeque<ReservationRecord>,
}

/// Responsibility: Say what became of a saved file: which edits are in force now, and which
/// were scheduled.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PutOutcome {
    /// Edits in force now: every edit during setup, the stricter ones once protected.
    pub applied: Vec<String>,
    /// The items with looser edits, each kept as a scheduled update.
    pub scheduled: Vec<ScheduledUpdate>,
}

/// Responsibility: Name a scheduled update and when it is first asked about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledUpdate {
    pub id: String,
    pub first_question_at: DateTime<Utc>,
    pub edits: Vec<String>,
    /// A setting of the item it changes (object keys from the file's root).
    #[serde(default)]
    pub path: Vec<String>,
}

impl ScheduledUpdate {
    fn of(reservation: &Reservation) -> Self {
        Self {
            id: reservation.id.clone(),
            first_question_at: reservation.next_question_at(),
            edits: reservation.describe(),
            path: reservation
                .edits
                .first()
                .map(|edit| edit.path().to_vec())
                .unwrap_or_default(),
        }
    }
}

/// Responsibility: Say what an answer did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AnswerOutcome {
    /// "Yes", and more questions follow; the next one is due then.
    Approved {
        approvals: usize,
        next_question_at: DateTime<Utc>,
    },
    /// The third "yes": the update is in force.
    Applied,
    /// "No": the update is dropped.
    Rejected,
}

/// Responsibility: Carry the admin settings and what the admin panels show next to them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsSnapshot {
    /// Editable files in force by name (see [`EDITABLE`]); a missing file is `null`.
    pub files: BTreeMap<String, Value>,
    /// Setup is over: edits are scheduled and need three confirmations.
    pub protected: bool,
    pub reservations: Reservations,
    /// Read-only views: `planner_state.json` and every user's access requests, temporary
    /// states and blocks files.
    pub planner_state: Value,
    pub grants: BTreeMap<String, Value>,
    #[serde(default)]
    pub states: BTreeMap<String, Value>,
    pub blocks: BTreeMap<String, Value>,
    /// Every user's token usage file (see `ai_client::usage`).
    pub usage: BTreeMap<String, Value>,
    /// The models the key can use, for the model choice.
    #[serde(default)]
    pub models: crate::model_catalog::ModelCatalog,
    /// Whether safe mode is no way around this program ([`crate::safe_mode::runs_in_safe_mode`]);
    /// `None` where that cannot be read (not Windows).
    #[serde(default)]
    pub safe_mode_blocked: Option<bool>,
}

/// Setup is over (or an older version had locked the settings).
pub fn is_protected(data_directory: &Path) -> bool {
    protection(data_directory).is_some()
}

/// The protection in force (an older version's lock counts as a permanent protection).
pub fn protection(data_directory: &Path) -> Option<Protection> {
    let path = data_directory.join(PROTECTION_FILE);
    if path.exists() {
        let protection: Protection = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            // A file that cannot be read still protects.
            .unwrap_or_else(|| Protection {
                protected_since: Some(Utc::now()),
                mode: ProtectionMode::Permanent,
                paused_at: None,
            });
        // Turned off (a file is kept so that sync carries the change to other devices), or
        // set to start later ([`scheduled_protection`]).
        return protection
            .protected_since
            .is_some_and(|since| since <= Utc::now())
            .then_some(protection);
    }
    data_directory
        .join(OLD_LOCK_FILE)
        .exists()
        .then(Protection::default)
}

/// A protection set to start later (its `protected_since` is still to come): until then the
/// settings are in the setup stage, and it may be cancelled ([`cancel_scheduled_protection`]).
/// At its time it is in force by itself, on every device the file reached by sync.
pub fn scheduled_protection(data_directory: &Path) -> Option<Protection> {
    let protection: Protection =
        serde_json::from_str(&fs::read_to_string(data_directory.join(PROTECTION_FILE)).ok()?)
            .ok()?;
    protection
        .protected_since
        .is_some_and(|since| since > Utc::now())
        .then_some(protection)
}

/// The latest start a protection may be set to (the owner's examples: "몇 시간 뒤, 내일
/// 아침부터").
pub const MAX_PROTECTION_START_DAYS: i64 = 30;

/// End the setup: from now on every looser edit is scheduled. The protection ends only the
/// way `choice` allows ([`unprotect`]).
pub fn protect(
    data_directory: &Path,
    now: DateTime<Utc>,
    choice: ProtectionChoice,
) -> Result<Protection, String> {
    protect_from(data_directory, now, choice, None)
}

/// [`protect`] from `starts_at` when it is later than now (the owner: "엄격 모드 예약 설정이
/// 가능하도록 만들어라. 예를 들면 몇 시간 뒤, 내일 아침부터"). Until then the settings stay in
/// the setup stage; setting it again before it starts replaces the start.
pub fn protect_from(
    data_directory: &Path,
    now: DateTime<Utc>,
    choice: ProtectionChoice,
    starts_at: Option<DateTime<Utc>>,
) -> Result<Protection, String> {
    let _write = write_lock();
    if let Some(current) = protection(data_directory) {
        return Ok(current);
    }
    let start = starts_at.filter(|start| *start > now).unwrap_or(now);
    if start > now + chrono::Duration::days(MAX_PROTECTION_START_DAYS) {
        return Err(format!(
            "엄격 모드는 {MAX_PROTECTION_START_DAYS}일 안에 시작해야 합니다"
        ));
    }
    let mode =
        match choice {
            // No longer offered (the owner: "엄격 모드에서 기간, 영구 옵션을 없애고, 관리자 권한,
            // 비밀번호에 기반한 해제 옵션만 남겨"); protections chosen so before still hold.
            ProtectionChoice::Permanent | ProtectionChoice::Until { .. } => return Err(
                "기간과 영구 엄격 모드는 더 고를 수 없습니다. 관리자 권한이나 비밀번호를 고르세요"
                    .into(),
            ),
            ProtectionChoice::Administrator { device, devices } => {
                let mut chosen: Vec<String> = Vec::new();
                for id in devices.into_iter().chain(device) {
                    let id = id.trim().to_string();
                    if !id.is_empty() && !chosen.contains(&id) {
                        chosen.push(id);
                    }
                }
                ProtectionMode::administrator_for(chosen)
            }
            ProtectionChoice::Password { password } => {
                if password.chars().count() < 4 {
                    return Err("비밀번호는 적어도 4글자여야 합니다".into());
                }
                ProtectionMode::Password {
                    password: crate::password::PasswordHash::new(&password)?,
                }
            }
        };
    let protection = Protection {
        protected_since: Some(start),
        mode,
        paused_at: None,
    };
    let bytes = serde_json::to_vec_pretty(&protection).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))?;
    Ok(protection)
}

/// Cancel a protection set to start later. One that has started ends only the way it was
/// chosen ([`unprotect`]).
pub fn cancel_scheduled_protection(
    data_directory: &Path,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let _write = write_lock();
    if protection(data_directory).is_some() {
        return Err("엄격 모드가 이미 켜졌습니다".into());
    }
    let Some(scheduled) = scheduled_protection(data_directory) else {
        return Ok(());
    };
    if scheduled.paused_at.is_some() {
        return Err(
            "일시 정지한 엄격 모드는 취소할 수 없습니다. 지금 다시 켜거나, 켤 때 고른 방법으로 \
                    끄세요"
                .into(),
        );
    }
    // Written, not removed, so that sync carries the cancellation to the other devices.
    let cancelled = json!({ "protected_since": null, "mode": scheduled.mode, "cancelled_at": now });
    let bytes = serde_json::to_vec_pretty(&cancelled).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))
}

/// Whether `protection` may end now, and if not, why (in Korean, for the Focus app).
pub fn may_unprotect(
    protection: &Protection,
    now: DateTime<Utc>,
    unlock: &Unlock,
) -> Result<(), String> {
    match (&protection.mode, unlock) {
        (ProtectionMode::Permanent, _) => Err("영구 엄격 모드는 끌 수 없습니다".into()),
        (ProtectionMode::Until { until }, _) if now < *until => Err(format!(
            "{}까지는 엄격 모드를 끌 수 없습니다",
            until.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
        )),
        (ProtectionMode::Until { .. }, _) => Ok(()),
        (mode @ ProtectionMode::Administrator { .. }, Unlock::Administrator { device })
            if !mode.administrator_devices().is_empty()
                && !device
                    .as_ref()
                    .is_some_and(|device| mode.administrator_devices().contains(device)) =>
        {
            Err(format!(
                "다음 컴퓨터의 관리자 권한으로만 엄격 모드를 끌 수 있습니다: {}",
                mode.administrator_devices().join(", ")
            ))
        }
        (ProtectionMode::Administrator { .. }, Unlock::Administrator { .. }) => Ok(()),
        (ProtectionMode::Administrator { .. }, _) => Err(
            "관리자 권한으로만 엄격 모드를 끌 수 있습니다(관리자 승인 창에서 승인하세요)".into(),
        ),
        (ProtectionMode::Password { password }, Unlock::Password(typed)) => {
            if password.matches(typed) {
                Ok(())
            } else {
                Err("비밀번호가 맞지 않습니다".into())
            }
        }
        (ProtectionMode::Password { .. }, _) => {
            Err("비밀번호를 넣어야 엄격 모드를 끌 수 있습니다".into())
        }
    }
}

/// Turn the protection off (back to setup) when its mode allows it now. Scheduled updates
/// stay as they are. Every blocks file is emptied: without the protection a block means
/// nothing (the owner's rule); running agents also lift theirs when they see the change.
pub fn unprotect(data_directory: &Path, now: DateTime<Utc>, unlock: Unlock) -> Result<(), String> {
    let _write = write_lock();
    // Also while paused: ended for good, the way it was chosen.
    let Some(current) = protection(data_directory).or_else(|| paused_protection(data_directory))
    else {
        return Ok(());
    };
    may_unprotect(&current, now, &unlock)?;
    // "Not protected" is written, not the file removed: sync carries a written file to the
    // other devices (and a removed one nowhere). The mode stays, so they can check it.
    let ended = json!({ "protected_since": null, "mode": current.mode, "ended_at": now });
    let bytes = serde_json::to_vec_pretty(&ended).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))?;
    let old_lock = data_directory.join(OLD_LOCK_FILE);
    if old_lock.exists() {
        fs::remove_file(&old_lock)
            .map_err(|error| format!("could not remove {OLD_LOCK_FILE}: {error}"))?;
    }
    clear_blocks(data_directory);
    apply_all_scheduled(data_directory, now);
    Ok(())
}

/// The shortest and the longest pause of strict mode ([`pause`]), in minutes.
pub const MIN_PAUSE_MINUTES: i64 = 5;
pub const MAX_PAUSE_MINUTES: i64 = 7 * 24 * 60;

/// A paused protection ([`pause`]): off until its `protected_since`.
pub fn paused_protection(data_directory: &Path) -> Option<Protection> {
    scheduled_protection(data_directory).filter(|protection| protection.paused_at.is_some())
}

/// Pause the protection in force for `minutes` (the owner: "엄격 모드 일시 정지 옵션은 지정한
/// 시간이 지나면 자동으로 엄격모드가 다시 켜지게 만드는 거야"). It takes what turning it off takes
/// (`unlock`, [`may_unprotect`]), and does what turning it off does: the setup stage, the blocks
/// lifted, the scheduled updates applied. At the end it is on again by itself, the same way, on
/// every device; [`resume`] ends the pause early and [`unprotect`] ends the protection.
pub fn pause(
    data_directory: &Path,
    now: DateTime<Utc>,
    unlock: Unlock,
    minutes: i64,
) -> Result<Protection, String> {
    let _write = write_lock();
    let Some(current) = protection(data_directory) else {
        return Err("엄격 모드가 켜져 있지 않습니다".into());
    };
    if !(MIN_PAUSE_MINUTES..=MAX_PAUSE_MINUTES).contains(&minutes) {
        return Err(format!(
            "일시 정지는 {MIN_PAUSE_MINUTES}분부터 {}일까지 할 수 있습니다",
            MAX_PAUSE_MINUTES / (24 * 60)
        ));
    }
    may_unprotect(&current, now, &unlock)?;
    let paused = Protection {
        protected_since: Some(now + chrono::Duration::minutes(minutes)),
        mode: current.mode,
        paused_at: Some(now),
    };
    let bytes = serde_json::to_vec_pretty(&paused).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))?;
    clear_blocks(data_directory);
    apply_all_scheduled(data_directory, now);
    Ok(paused)
}

/// End a pause now: the protection is on again at once (a stricter change, so it needs
/// nothing).
pub fn resume(data_directory: &Path, now: DateTime<Utc>) -> Result<Protection, String> {
    let _write = write_lock();
    let Some(paused) = paused_protection(data_directory) else {
        return Err("일시 정지한 엄격 모드가 없습니다".into());
    };
    let resumed = Protection {
        protected_since: Some(now),
        mode: paused.mode,
        paused_at: None,
    };
    let bytes = serde_json::to_vec_pretty(&resumed).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))?;
    Ok(resumed)
}

/// Apply every scheduled update at once (strict mode has just ended, and outside it every edit
/// takes effect at once; the owner: "엄격 모드 풀렸을 때 예약된 프롬프트, 설정 업데이트가 있다면
/// 바로 적용해줘"). One that no longer applies stays scheduled, where the owner can withdraw it.
fn apply_all_scheduled(data_directory: &Path, now: DateTime<Utc>) {
    let mut reservations = read_reservations(data_directory);
    let scheduled = std::mem::take(&mut reservations.scheduled);
    for reservation in scheduled {
        match apply_edits(data_directory, &reservation.name, &reservation.edits) {
            Ok(()) => record(
                &mut reservations,
                &reservation,
                ReservationOutcome::Applied,
                now,
            ),
            Err(error) => {
                tracing::warn!(
                    "scheduled update {} could not be applied when strict mode ended: {error}",
                    reservation.id
                );
                reservations.scheduled.push(reservation);
            }
        }
    }
    if let Err(error) = write_reservations(data_directory, &reservations) {
        tracing::warn!("could not save the scheduled updates: {error}");
    }
}

/// While an administrator protection names no computer and this PC syncs, name the computers
/// `registered` now (the owner chose "그때 등록된 PC들로 목록 고정"): a computer registered
/// later cannot end the protection. Returns whether it wrote the file.
pub fn pin_administrator_devices(data_directory: &Path, registered: &[String]) -> bool {
    let _write = write_lock();
    let Some(mut protection) = protection(data_directory) else {
        return false;
    };
    if !matches!(protection.mode, ProtectionMode::Administrator { .. })
        || !protection.mode.administrator_devices().is_empty()
        || registered.is_empty()
    {
        return false;
    }
    protection.mode = ProtectionMode::administrator_for(registered.to_vec());
    write_protection(data_directory, &protection).is_ok()
}

/// Take `device` off the computers that may end the administrator protection, at once (it
/// makes the protection stricter). Refused for the last one.
pub fn remove_administrator_device(data_directory: &Path, device: &str) -> Result<(), String> {
    let _write = write_lock();
    let mut protection =
        protection(data_directory).ok_or("엄격 모드가 켜져 있지 않습니다".to_string())?;
    let mut devices = protection.mode.administrator_devices();
    if !matches!(protection.mode, ProtectionMode::Administrator { .. }) {
        return Err("관리자 권한으로 끄는 엄격 모드가 아닙니다".into());
    }
    if !devices.iter().any(|listed| listed == device) {
        return Err(format!("'{device}'는 목록에 없습니다"));
    }
    devices.retain(|listed| listed != device);
    if devices.is_empty() {
        return Err("마지막 컴퓨터는 뺄 수 없습니다. 그러면 엄격 모드를 끌 수 없게 됩니다".into());
    }
    protection.mode = ProtectionMode::administrator_for(devices);
    write_protection(data_directory, &protection)
}

/// Schedule `device` to join the computers that may end the administrator protection (it
/// makes the protection looser, so it waits for the confirmations like other looser edits).
pub fn schedule_administrator_device(
    data_directory: &Path,
    now: DateTime<Utc>,
    device: &str,
    via: &str,
) -> Result<ScheduledUpdate, String> {
    let _write = write_lock();
    let protection =
        protection(data_directory).ok_or("엄격 모드가 켜져 있지 않습니다".to_string())?;
    if !matches!(protection.mode, ProtectionMode::Administrator { .. }) {
        return Err("관리자 권한으로 끄는 엄격 모드가 아닙니다".into());
    }
    let device = device.trim();
    if device.is_empty() {
        return Err("컴퓨터를 고르세요".into());
    }
    if protection
        .mode
        .administrator_devices()
        .iter()
        .any(|listed| listed == device)
    {
        return Err(format!("'{device}'는 이미 목록에 있습니다"));
    }
    let mut reservations = read_reservations(data_directory);
    let numbers = confirmations(data_directory);
    let reservation = new_reservation(
        now,
        PROTECTION_EDIT_NAME,
        vec![Edit::AddItems {
            path: vec!["mode".into(), "devices".into()],
            items: vec![Value::String(device.to_string())],
        }],
        via,
        ReservationOrigin::Settings,
        (
            numbers.settings_interval_seconds(),
            numbers.settings_times(),
        ),
        "",
    );
    let scheduled = add_scheduled(&mut reservations, reservation);
    write_reservations(data_directory, &reservations)?;
    Ok(scheduled)
}

fn write_protection(data_directory: &Path, protection: &Protection) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(protection).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(PROTECTION_FILE), &bytes)
        .map_err(|error| format!("could not save {PROTECTION_FILE}: {error}"))
}

/// Empty every user's blocks file.
fn clear_blocks(data_directory: &Path) {
    let Ok(entries) = fs::read_dir(data_directory.join("blocks")) else {
        return;
    };
    let empty = serde_json::to_vec_pretty(&ai_window_check::SavedBlocks::default())
        .unwrap_or_else(|_| b"{}".to_vec());
    for path in entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
    {
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            if let Err(error) = write_atomic(&path, &empty) {
                tracing::warn!("could not empty {}: {error}", path.display());
            }
        }
    }
}

/// Read everything the admin panels need from `data_directory`.
pub fn snapshot(data_directory: &Path) -> Result<SettingsSnapshot, String> {
    let files = EDITABLE
        .iter()
        .map(|(name, file)| (name.to_string(), read_json(&data_directory.join(file))))
        .collect();
    Ok(SettingsSnapshot {
        files,
        protected: is_protected(data_directory),
        reservations: read_reservations(data_directory),
        planner_state: read_json(&data_directory.join("planner_state.json")),
        grants: read_folder(&data_directory.join("grants")),
        states: read_folder(&data_directory.join("states")),
        blocks: read_folder(&data_directory.join("blocks")),
        usage: read_folder(&data_directory.join("usage")),
        models: crate::model_catalog::load(data_directory),
        safe_mode_blocked: crate::safe_mode::runs_in_safe_mode(),
    })
}

/// The scheduled updates whose question is due now.
pub fn questions_due(data_directory: &Path, now: DateTime<Utc>) -> usize {
    read_reservations(data_directory)
        .scheduled
        .iter()
        .filter(|reservation| reservation.question_due(now))
        .count()
}

/// Save `content` as the editable file `name`. During setup it takes effect at once. Once
/// protected, the items that only get stricter change at once, and each other item becomes a
/// scheduled update (replacing the item's earlier one, whose answers are lost, unless it holds
/// exactly the same edits); an item back as it is in force has its update withdrawn. Refused when `content` does not
/// parse as that file's settings. Edits of the settings in `fix_now` (paths of keys; the API
/// key while a broken AI connection locks every app, see [`crate::lockdown`]) take effect at
/// once like stricter ones.
pub fn put(
    data_directory: &Path,
    now: DateTime<Utc>,
    name: &str,
    content: &Value,
    via: &str,
    fix_now: &[Vec<String>],
) -> Result<PutOutcome, String> {
    let _write = write_lock();
    if name == PROTECTION_EDIT_NAME {
        return Err("엄격 모드는 설정처럼 고칠 수 없습니다".into());
    }
    let file = file_of(name)?;
    validate(name, content)?;
    // Both sides as the program reads them (defaults filled in), so only real changes count.
    let in_force = normalize(name, &read_json(&data_directory.join(file)))?;
    let content = &normalize(name, content)?;
    let edits = setting_edits::diff(&in_force, content);
    if !is_protected(data_directory) {
        write_setting(data_directory, file, content)?;
        return Ok(PutOutcome {
            applied: edits.iter().map(Edit::describe).collect(),
            scheduled: Vec::new(),
        });
    }
    let (mut stricter, looser) = split(name, edits, &in_force);
    let (fixing, looser): (Vec<Edit>, Vec<Edit>) = looser.into_iter().partition(|edit| {
        name == ai_window_check::SETTINGS_FILE.name
            && fix_now
                .iter()
                .any(|path| edit.path().starts_with(path.as_slice()))
    });
    stricter.extend(fixing);
    if !stricter.is_empty() {
        apply_edits(data_directory, name, &stricter)?;
    }
    let mut reservations = read_reservations(data_directory);
    let mut outcome = PutOutcome {
        applied: stricter.iter().map(Edit::describe).collect(),
        scheduled: Vec::new(),
    };
    let items = by_item(name, looser);
    // An item saved again with the same looser edits (only another item was changed) keeps its
    // update and its answers; the updates of the other items end here.
    let (kept, ended): (Vec<Reservation>, Vec<Reservation>) =
        std::mem::take(&mut reservations.scheduled)
            .into_iter()
            .partition(|reservation| {
                reservation.name != name
                    || reservation.origin != ReservationOrigin::Settings
                    || items.contains(&reservation.edits)
            });
    reservations.scheduled = kept;
    for reservation in &ended {
        let replaced = items
            .iter()
            .any(|edits| same_item(name, edits, &reservation.edits));
        let ending = if replaced {
            ReservationOutcome::Replaced
        } else {
            ReservationOutcome::Withdrawn
        };
        record(&mut reservations, reservation, ending, now);
    }
    // The numbers in force now, stricter edits of them included.
    let numbers = confirmations(data_directory);
    for edits in items {
        let waiting_already = reservations.scheduled.iter().find(|reservation| {
            reservation.name == name
                && reservation.origin == ReservationOrigin::Settings
                && reservation.edits == edits
        });
        let update = match waiting_already {
            Some(reservation) => ScheduledUpdate::of(reservation),
            None => add_scheduled(
                &mut reservations,
                new_reservation(
                    now,
                    name,
                    edits,
                    via,
                    ReservationOrigin::Settings,
                    (
                        numbers.settings_interval_seconds(),
                        numbers.settings_times(),
                    ),
                    "",
                ),
            ),
        };
        outcome.scheduled.push(update);
    }
    write_reservations(data_directory, &reservations)?;
    Ok(outcome)
}

/// Put `edits` of the settings file `name` in force now, on top of the file as it is.
/// Refused when the result does not parse as that file's settings.
pub fn apply_now(data_directory: &Path, name: &str, edits: &[Edit]) -> Result<(), String> {
    let _write = write_lock();
    apply_edits(data_directory, name, edits)
}

/// [`apply_now`] for a caller that already holds the write lock.
fn apply_edits(data_directory: &Path, name: &str, edits: &[Edit]) -> Result<(), String> {
    let file = file_of(name)?;
    let path = data_directory.join(file);
    let current = read_json(&path);
    // An unreadable file must not be replaced by the defaults (it holds the API key).
    if current.is_null() && path.exists() {
        return Err(format!("{file}을(를) 읽지 못해서 바꾸지 않았습니다"));
    }
    let mut updated = normalize(name, &current)?;
    setting_edits::apply(&mut updated, edits);
    validate(name, &updated)?;
    write_setting(data_directory, file, &updated)
}

/// Put `edits` of `name` in force now during setup; in strict mode put the stricter ones in
/// force and schedule the looser ones as their own update ([`ReservationOrigin::Separate`]),
/// confirmed as settings are. Unlike [`put`], a later save of the file does not replace it.
pub fn put_separately(
    data_directory: &Path,
    now: DateTime<Utc>,
    name: &str,
    edits: &[Edit],
    via: &str,
    note: &str,
) -> Result<PutOutcome, String> {
    let _write = write_lock();
    let file = file_of(name)?;
    let in_force = normalize(name, &read_json(&data_directory.join(file)))?;
    if !is_protected(data_directory) {
        apply_edits(data_directory, name, edits)?;
        return Ok(PutOutcome {
            applied: edits.iter().map(Edit::describe).collect(),
            scheduled: Vec::new(),
        });
    }
    let (stricter, looser) = split(name, edits.to_vec(), &in_force);
    if !stricter.is_empty() {
        apply_edits(data_directory, name, &stricter)?;
    }
    let mut outcome = PutOutcome {
        applied: stricter.iter().map(Edit::describe).collect(),
        scheduled: Vec::new(),
    };
    if looser.is_empty() {
        return Ok(outcome);
    }
    let mut preview = in_force;
    setting_edits::apply(&mut preview, &looser);
    validate(name, &preview)?;
    let mut reservations = read_reservations(data_directory);
    let numbers = confirmations(data_directory);
    for edits in by_item(name, looser) {
        let reservation = new_reservation(
            now,
            name,
            edits,
            via,
            ReservationOrigin::Separate,
            (
                numbers.settings_interval_seconds(),
                numbers.settings_times(),
            ),
            note,
        );
        outcome
            .scheduled
            .push(add_scheduled(&mut reservations, reservation));
    }
    write_reservations(data_directory, &reservations)?;
    Ok(outcome)
}

/// The items that scheduled updates of `name` would add to the list at `path` (the visible
/// runs waiting for strict mode's confirmations, for example).
pub fn scheduled_additions(data_directory: &Path, name: &str, path: &[&str]) -> Vec<Value> {
    read_reservations(data_directory)
        .scheduled
        .iter()
        .filter(|reservation| reservation.name == name)
        .flat_map(|reservation| reservation.edits.iter())
        .filter_map(|edit| match edit {
            Edit::AddItems {
                path: edit_path,
                items,
            } if edit_path
                .iter()
                .map(String::as_str)
                .eq(path.iter().copied()) =>
            {
                Some(items.clone())
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// Withdraw the scheduled updates that do nothing but add items to the list at `path` of
/// settings file `name`, when `wanted` holds for none of those items any more (the program a
/// permission was asked for is not going to run). How many were withdrawn.
pub fn withdraw_unwanted_additions(
    data_directory: &Path,
    now: DateTime<Utc>,
    name: &str,
    path: &[&str],
    wanted: &dyn Fn(&Value) -> bool,
) -> Result<usize, String> {
    let _write = write_lock();
    let mut reservations = read_reservations(data_directory);
    let (unwanted, kept): (Vec<Reservation>, Vec<Reservation>) =
        std::mem::take(&mut reservations.scheduled)
            .into_iter()
            .partition(|reservation| {
                reservation.name == name
                    && !reservation.edits.is_empty()
                    && reservation.edits.iter().all(|edit| {
                        matches!(edit, Edit::AddItems { path: edit_path, items }
                            if edit_path.iter().map(String::as_str).eq(path.iter().copied())
                                && !items.iter().any(wanted))
                    })
            });
    reservations.scheduled = kept;
    if unwanted.is_empty() {
        return Ok(0);
    }
    for reservation in &unwanted {
        record(
            &mut reservations,
            reservation,
            ReservationOutcome::Withdrawn,
            now,
        );
    }
    write_reservations(data_directory, &reservations)?;
    Ok(unwanted.len())
}

/// Schedule `edits` of `name` as their own update (a to-do or appointment change the AI did
/// not approve), confirmed `questions` times, that many seconds apart: `(seconds, times)`.
/// Returns the update.
pub fn schedule(
    data_directory: &Path,
    now: DateTime<Utc>,
    name: &str,
    edits: Vec<Edit>,
    questions: (i64, usize),
    via: &str,
    note: &str,
) -> Result<ScheduledUpdate, String> {
    let _write = write_lock();
    let file = file_of(name)?;
    let mut preview = read_json(&data_directory.join(file));
    setting_edits::apply(&mut preview, &edits);
    validate(name, &preview)?;
    let mut reservations = read_reservations(data_directory);
    let reservation = new_reservation(
        now,
        name,
        edits,
        via,
        ReservationOrigin::TodoChange,
        questions,
        note,
    );
    let scheduled = add_scheduled(&mut reservations, reservation);
    write_reservations(data_directory, &reservations)?;
    Ok(scheduled)
}

/// Keep `reservation` as a scheduled update, under an id no other one has (two of the same
/// millisecond would share theirs).
fn add_scheduled(reservations: &mut Reservations, mut reservation: Reservation) -> ScheduledUpdate {
    while reservations
        .scheduled
        .iter()
        .any(|existing| existing.id == reservation.id)
    {
        reservation.id.push('x');
    }
    let scheduled = ScheduledUpdate::of(&reservation);
    reservations.scheduled.push(reservation);
    scheduled
}

fn new_reservation(
    now: DateTime<Utc>,
    name: &str,
    edits: Vec<Edit>,
    via: &str,
    origin: ReservationOrigin,
    (interval_seconds, approvals_needed): (i64, usize),
    note: &str,
) -> Reservation {
    Reservation {
        id: format!("u{}", now.timestamp_millis()),
        name: name.to_string(),
        edits,
        scheduled_at: now,
        via: via.trim().chars().take(40).collect(),
        approvals: Vec::new(),
        origin,
        interval_seconds,
        approvals_needed,
        note: note.trim().chars().take(500).collect(),
        content: None,
    }
}

/// The scheduled update `id`, as it waits now.
pub fn scheduled_update(data_directory: &Path, id: &str) -> Option<Reservation> {
    scheduled_updates(data_directory)
        .into_iter()
        .find(|reservation| reservation.id == id)
}

/// Every scheduled update that waits now.
pub fn scheduled_updates(data_directory: &Path) -> Vec<Reservation> {
    read_reservations(data_directory).scheduled
}

/// The user's answer to "is this update really right?". Refused before the question is due.
pub fn answer(
    data_directory: &Path,
    now: DateTime<Utc>,
    id: &str,
    approve: bool,
) -> Result<AnswerOutcome, String> {
    let _write = write_lock();
    let mut reservations = read_reservations(data_directory);
    let index = reservations
        .scheduled
        .iter()
        .position(|reservation| reservation.id == id)
        .ok_or_else(|| format!("no scheduled update '{id}'"))?;
    let due_at = reservations.scheduled[index].next_question_at();
    if now < due_at {
        return Err(format!(
            "the next question about this update is due at {}",
            due_at.to_rfc3339()
        ));
    }
    if !approve {
        let rejected = reservations.scheduled.remove(index);
        record(
            &mut reservations,
            &rejected,
            ReservationOutcome::Rejected,
            now,
        );
        write_reservations(data_directory, &reservations)?;
        return Ok(AnswerOutcome::Rejected);
    }
    reservations.scheduled[index].approvals.push(now);
    let approvals_needed = reservations.scheduled[index].approvals_needed.max(1);
    if reservations.scheduled[index].approvals.len() < approvals_needed {
        let reservation = &reservations.scheduled[index];
        let outcome = AnswerOutcome::Approved {
            approvals: reservation.approvals.len(),
            next_question_at: reservation.next_question_at(),
        };
        write_reservations(data_directory, &reservations)?;
        return Ok(outcome);
    }
    let applied = reservations.scheduled.remove(index);
    // Applied to the file as it is now; checked again, since it may have changed meanwhile.
    apply_edits(data_directory, &applied.name, &applied.edits)?;
    record(
        &mut reservations,
        &applied,
        ReservationOutcome::Applied,
        now,
    );
    write_reservations(data_directory, &reservations)?;
    Ok(AnswerOutcome::Applied)
}

/// Drop a scheduled update before it takes effect. Withdrawing gains nothing, so it needs
/// no confirmation.
pub fn withdraw(data_directory: &Path, now: DateTime<Utc>, id: &str) -> Result<(), String> {
    let _write = write_lock();
    let mut reservations = read_reservations(data_directory);
    let index = reservations
        .scheduled
        .iter()
        .position(|reservation| reservation.id == id)
        .ok_or_else(|| format!("no scheduled update '{id}'"))?;
    let withdrawn = reservations.scheduled.remove(index);
    record(
        &mut reservations,
        &withdrawn,
        ReservationOutcome::Withdrawn,
        now,
    );
    write_reservations(data_directory, &reservations)
}

fn record(
    reservations: &mut Reservations,
    reservation: &Reservation,
    outcome: ReservationOutcome,
    now: DateTime<Utc>,
) {
    if reservations.history.len() >= HISTORY_CAPACITY {
        reservations.history.pop_front();
    }
    reservations.history.push_back(ReservationRecord {
        id: reservation.id.clone(),
        name: reservation.name.clone(),
        via: reservation.via.clone(),
        scheduled_at: reservation.scheduled_at,
        outcome,
        at: now,
    });
}

fn file_of(name: &str) -> Result<&'static str, String> {
    if name == PROTECTION_EDIT_NAME {
        return Ok(PROTECTION_FILE);
    }
    EDITABLE
        .iter()
        .find(|(editable_name, _)| *editable_name == name)
        .map(|(_, file)| *file)
        .ok_or_else(|| format!("'{name}' is not an editable setting"))
}

fn write_setting(data_directory: &Path, file: &str, content: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(content).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(file), &bytes)
        .map_err(|error| format!("could not save {file}: {error}"))
}

/// The scheduled updates; edits an older version kept "until the lock ends" join them as
/// updates scheduled when they were saved.
fn is_for_a_former_list(data_directory: &Path, reservation: &Reservation) -> bool {
    // Only list edits need the file read.
    if !reservation
        .edits
        .iter()
        .any(|edit| !matches!(edit, Edit::Set { .. }))
    {
        return false;
    }
    file_of(&reservation.name)
        .and_then(|file| normalize(&reservation.name, &read_json(&data_directory.join(file))))
        .is_ok_and(|in_force| {
            reservation
                .edits
                .iter()
                .any(|edit| edit.is_for_a_former_list(&in_force))
        })
}

fn read_reservations(data_directory: &Path) -> Reservations {
    let mut reservations: Reservations = fs::read_to_string(data_directory.join(RESERVATIONS_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let old_pending: BTreeMap<String, OldPendingFile> =
        fs::read_to_string(data_directory.join(OLD_PENDING_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
    if !old_pending.is_empty() {
        for (name, pending) in old_pending {
            if reservations
                .scheduled
                .iter()
                .any(|reservation| reservation.name == name)
            {
                continue;
            }
            let mut reservation = new_reservation(
                pending.saved_at,
                &name,
                Vec::new(),
                "settings tab (older version)",
                ReservationOrigin::Settings,
                (SETTINGS_QUESTION_INTERVAL_SECONDS, OLD_APPROVALS_NEEDED),
                "",
            );
            reservation.id = format!("u{}{}", pending.saved_at.timestamp_millis(), name.len());
            reservation.content = Some(pending.content);
            reservations.scheduled.push(reservation);
        }
        if write_reservations(data_directory, &reservations).is_ok() {
            let _ = fs::remove_file(data_directory.join(OLD_PENDING_FILE));
        }
    }
    // Whole-file updates of earlier versions become the edits against the file in force.
    let mut converted = false;
    for reservation in &mut reservations.scheduled {
        if let Some(content) = reservation.content.take() {
            if let Ok(file) = file_of(&reservation.name) {
                reservation.edits =
                    setting_edits::diff(&read_json(&data_directory.join(file)), &content);
                converted = true;
            }
        }
    }
    // Updates of a setting that was a list when they were scheduled and is one text now
    // (`privacy_rules` up to rc.167) cannot be applied any more: they end here.
    let (former, scheduled): (Vec<Reservation>, Vec<Reservation>) =
        std::mem::take(&mut reservations.scheduled)
            .into_iter()
            .partition(|reservation| is_for_a_former_list(data_directory, reservation));
    reservations.scheduled = scheduled;
    for reservation in &former {
        record(
            &mut reservations,
            reservation,
            ReservationOutcome::Withdrawn,
            Utc::now(),
        );
        converted = true;
    }
    if converted {
        let _ = write_reservations(data_directory, &reservations);
    }
    reservations.scheduled = std::mem::take(&mut reservations.scheduled)
        .into_iter()
        .flat_map(one_per_item)
        .collect();
    reservations
}

/// `reservation` as one update per item, each with the answers it got so far: versions before
/// rc.159 kept all items of a file in one. The ids come out the same on every read, so an
/// update can be answered before the file is written again. A to-do change stays whole.
fn one_per_item(reservation: Reservation) -> Vec<Reservation> {
    if reservation.origin == ReservationOrigin::TodoChange {
        return vec![reservation];
    }
    let mut items = by_item(&reservation.name, reservation.edits.clone());
    if items.len() < 2 {
        return vec![reservation];
    }
    items
        .drain(..)
        .enumerate()
        .map(|(index, edits)| Reservation {
            id: match index {
                0 => reservation.id.clone(),
                _ => format!("{}-{}", reservation.id, index + 1),
            },
            edits,
            ..reservation.clone()
        })
        .collect()
}

/// Responsibility: Read an edit an older version kept until its settings lock ended.
#[derive(Deserialize)]
struct OldPendingFile {
    content: Value,
    saved_at: DateTime<Utc>,
}

fn write_reservations(data_directory: &Path, reservations: &Reservations) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(reservations).map_err(|error| error.to_string())?;
    write_atomic(&data_directory.join(RESERVATIONS_FILE), &bytes)
        .map_err(|error| format!("could not save {RESERVATIONS_FILE}: {error}"))
}

/// `content` as the program reads it, written back: missing settings get their defaults.
/// A missing file (`null`) counts as all defaults.
pub fn normalize(name: &str, content: &Value) -> Result<Value, String> {
    let content = if content.is_null() {
        &Value::Object(Default::default())
    } else {
        content
    };
    if name == PROTECTION_EDIT_NAME {
        return setting_edits::round_trip::<Protection>(content)
            .map_err(|error| format!("{name}: {error}"));
    }
    let file = SETTINGS_FILES
        .iter()
        .find(|file| file.name == name)
        .ok_or_else(|| format!("'{name}' is not an editable setting"))?;
    (file.normalize)(content).map_err(|error| format!("{name}: {error}"))
}

/// The content must load as the program that reads the file expects it.
fn validate(name: &str, content: &Value) -> Result<(), String> {
    if name == PROTECTION_EDIT_NAME {
        return serde_json::from_value::<Protection>(content.clone())
            .map(drop)
            .map_err(|error| format!("{name}: {error}"));
    }
    let file = SETTINGS_FILES
        .iter()
        .find(|file| file.name == name)
        .ok_or_else(|| format!("'{name}' is not an editable setting"))?;
    (file.normalize)(content)
        .map(drop)
        .map_err(|error| format!("{name}: {error}"))
}

fn read_json(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

/// Every `<name>.json` in `data_directory` by file stem; unreadable files are left out.
fn read_folder(data_directory: &Path) -> BTreeMap<String, Value> {
    let Ok(entries) = fs::read_dir(data_directory) else {
        return BTreeMap::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            let value = read_json(&path);
            let name = path.file_stem()?.to_string_lossy().to_string();
            (!value.is_null()).then_some((name, value))
        })
        .collect()
}

/// Temp file + rename, so a reader never sees half a file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Unique per write, so two writers never share a temporary file.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp_path = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&temp_path, bytes)?;
    fs::rename(&temp_path, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A protection to switch strict mode on with in tests (a password one).
    fn test_protection() -> ProtectionChoice {
        ProtectionChoice::Password {
            password: "test password".into(),
        }
    }
    use serde_json::json;
    use std::path::PathBuf;

    /// The one scheduled update of an outcome.
    fn only(mut scheduled: Vec<ScheduledUpdate>) -> ScheduledUpdate {
        assert_eq!(scheduled.len(), 1, "{scheduled:?}");
        scheduled.remove(0)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let data_directory =
            std::env::temp_dir().join(format!("dw_settings_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&data_directory);
        fs::create_dir_all(&data_directory).unwrap();
        data_directory
    }

    fn in_force(data_directory: &Path, name: &str) -> Value {
        snapshot(data_directory).unwrap().files[name].clone()
    }

    /// Save `content`; return the id of the scheduled update it made.
    fn schedule_file(data_directory: &Path, at: DateTime<Utc>, content: Value) -> String {
        only(
            put(
                data_directory,
                at,
                task_planner::SETTINGS_FILE.name,
                &content,
                "settings tab",
                &[],
            )
            .unwrap()
            .scheduled,
        )
        .id
    }

    #[test]
    fn a_protection_set_to_start_later_is_in_force_only_from_then() {
        let now = Utc::now();
        let data_directory = temp_dir("protect_later");
        let starts_at = now + chrono::Duration::hours(3);
        assert!(protect_from(
            &data_directory,
            now,
            test_protection(),
            Some(now + chrono::Duration::days(MAX_PROTECTION_START_DAYS + 1))
        )
        .is_err());
        protect_from(&data_directory, now, test_protection(), Some(starts_at)).unwrap();
        // Not yet: still the setup stage, and it may be cancelled or set again.
        assert!(!is_protected(&data_directory));
        assert_eq!(
            scheduled_protection(&data_directory)
                .unwrap()
                .protected_since,
            Some(starts_at)
        );
        cancel_scheduled_protection(&data_directory, now).unwrap();
        assert!(scheduled_protection(&data_directory).is_none());
        assert!(!is_protected(&data_directory));
        // Its time came (written as it would be by then): in force, and no longer cancelled.
        let started = now - chrono::Duration::minutes(1);
        protect_from(&data_directory, now, test_protection(), Some(starts_at)).unwrap();
        let mut protection: Protection = serde_json::from_str(
            &fs::read_to_string(data_directory.join(PROTECTION_FILE)).unwrap(),
        )
        .unwrap();
        protection.protected_since = Some(started);
        write_protection(&data_directory, &protection).unwrap();
        assert!(is_protected(&data_directory));
        assert!(scheduled_protection(&data_directory).is_none());
        assert!(cancel_scheduled_protection(&data_directory, now).is_err());
        assert!(is_protected(&data_directory));
    }

    #[test]
    fn a_pause_turns_strict_mode_off_for_a_while_and_on_again_by_itself() {
        // The owner: "엄격 모드 일시 정지 옵션은 지정한 시간이 지나면 자동으로 엄격모드가 다시
        // 켜지게 만드는 거야".
        let now = Utc::now();
        let data_directory = temp_dir("pause");
        assert!(pause(&data_directory, now, Unlock::Press, 60).is_err());
        protect(&data_directory, now, test_protection()).unwrap();
        // It takes what turning it off takes, and a length within the limits.
        assert!(pause(&data_directory, now, Unlock::Password("wrong"), 60).is_err());
        assert!(pause(&data_directory, now, Unlock::Password("test password"), 1).is_err());
        let paused = pause(&data_directory, now, Unlock::Password("test password"), 60).unwrap();
        assert_eq!(paused.paused_at, Some(now));
        // Off now: the setup stage; it may not be cancelled like a scheduled start.
        assert!(!is_protected(&data_directory));
        assert!(paused_protection(&data_directory).is_some());
        assert!(cancel_scheduled_protection(&data_directory, now).is_err());
        assert!(pause(&data_directory, now, Unlock::Password("test password"), 60).is_err());
        // At its end it is in force again, the same way (written as it would be by then).
        let mut later = paused.clone();
        later.protected_since = Some(now - chrono::Duration::minutes(1));
        write_protection(&data_directory, &later).unwrap();
        assert!(is_protected(&data_directory));
        assert!(matches!(
            protection(&data_directory).unwrap().mode,
            ProtectionMode::Password { .. }
        ));

        // Resumed early: in force at once, with nothing to unlock.
        let data_directory = temp_dir("pause_resume");
        protect(&data_directory, now, test_protection()).unwrap();
        pause(&data_directory, now, Unlock::Password("test password"), 120).unwrap();
        resume(&data_directory, now).unwrap();
        assert!(is_protected(&data_directory));
        assert!(protection(&data_directory).unwrap().paused_at.is_none());
        assert!(resume(&data_directory, now).is_err());

        // Turned off during the pause: off for good, only the way it was chosen.
        let data_directory = temp_dir("pause_off");
        protect(&data_directory, now, test_protection()).unwrap();
        pause(&data_directory, now, Unlock::Password("test password"), 120).unwrap();
        assert!(unprotect(&data_directory, now, Unlock::Password("wrong")).is_err());
        unprotect(&data_directory, now, Unlock::Password("test password")).unwrap();
        assert!(paused_protection(&data_directory).is_none());
        assert!(scheduled_protection(&data_directory).is_none());
        assert!(!is_protected(&data_directory));
    }

    #[test]
    fn each_protection_ends_only_its_own_way() {
        let now = Utc::now();
        // Permanent and time protections can no longer be chosen (the owner: "엄격 모드에서
        // 기간, 영구 옵션을 없애고, 관리자 권한, 비밀번호에 기반한 해제 옵션만 남겨").
        let data_directory = temp_dir("unprotect_choices");
        let until = now + chrono::Duration::hours(2);
        assert!(protect(&data_directory, now, ProtectionChoice::Permanent).is_err());
        assert!(protect(&data_directory, now, ProtectionChoice::Until { until }).is_err());
        assert!(!is_protected(&data_directory));

        // One chosen so before still holds. Permanent: never.
        let data_directory = temp_dir("unprotect_permanent");
        let old = |mode| Protection {
            protected_since: Some(now),
            mode,
            paused_at: None,
        };
        write_protection(&data_directory, &old(ProtectionMode::Permanent)).unwrap();
        assert!(unprotect(&data_directory, now, Unlock::Press).is_err());
        assert!(unprotect(&data_directory, now, Unlock::Administrator { device: None }).is_err());
        assert!(pause(&data_directory, now, Unlock::Press, 60).is_err());
        assert!(is_protected(&data_directory));

        // Until a time: not before it, then with a press.
        let data_directory = temp_dir("unprotect_until");
        write_protection(&data_directory, &old(ProtectionMode::Until { until })).unwrap();
        assert!(unprotect(&data_directory, now, Unlock::Press).is_err());
        assert!(is_protected(&data_directory));
        unprotect(&data_directory, until, Unlock::Press).unwrap();
        assert!(!is_protected(&data_directory));

        // Administrator: only with administrator rights.
        let data_directory = temp_dir("unprotect_administrator");
        protect(
            &data_directory,
            now,
            ProtectionChoice::Administrator {
                device: None,
                devices: Vec::new(),
            },
        )
        .unwrap();
        assert!(unprotect(&data_directory, now, Unlock::Press).is_err());
        assert!(unprotect(&data_directory, now, Unlock::Password("x")).is_err());
        unprotect(&data_directory, now, Unlock::Administrator { device: None }).unwrap();
        assert!(!is_protected(&data_directory));

        // Administrator of one computer: only there.
        let data_directory = temp_dir("unprotect_administrator_device");
        let choice = ProtectionChoice::Administrator {
            device: Some("desktop".into()),
            devices: Vec::new(),
        };
        protect(&data_directory, now, choice).unwrap();
        let elsewhere = Unlock::Administrator {
            device: Some("laptop".into()),
        };
        let error = unprotect(&data_directory, now, elsewhere).unwrap_err();
        assert!(error.contains("desktop"), "{error}");
        assert!(unprotect(&data_directory, now, Unlock::Administrator { device: None }).is_err());
        let there = Unlock::Administrator {
            device: Some("desktop".into()),
        };
        unprotect(&data_directory, now, there).unwrap();
        assert!(!is_protected(&data_directory));

        // Administrators of a list of computers: any listed one, none other; the last one
        // stays, a removal applies at once, an addition is scheduled.
        let data_directory = temp_dir("unprotect_administrator_list");
        let choice = ProtectionChoice::Administrator {
            device: None,
            devices: vec!["desktop".into(), "laptop".into()],
        };
        protect(&data_directory, now, choice).unwrap();
        let on = |device: &str| Unlock::Administrator {
            device: Some(device.into()),
        };
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("vm")).is_err());
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("laptop")).is_ok());
        remove_administrator_device(&data_directory, "laptop").unwrap();
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("laptop")).is_err());
        assert!(remove_administrator_device(&data_directory, "desktop").is_err());
        let scheduled =
            schedule_administrator_device(&data_directory, now, "laptop", "test").unwrap();
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("laptop")).is_err());
        assert!(put(&data_directory, now, "protection", &json!({}), "", &[]).is_err());
        let interval = confirmations(&data_directory).settings_interval_seconds();
        let mut at = now;
        for _ in 0..confirmations(&data_directory).settings_times() {
            at += Duration::seconds(interval as i64 + 1);
            answer(&data_directory, at, &scheduled.id, true).unwrap();
        }
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("laptop")).is_ok());
        unprotect(&data_directory, now, on("desktop")).unwrap();

        // "Any computer" (a PC that did not sync): pinned to the computers registered once
        // it syncs, so a computer added later cannot end it.
        let data_directory = temp_dir("unprotect_administrator_pin");
        protect(
            &data_directory,
            now,
            ProtectionChoice::Administrator {
                device: None,
                devices: Vec::new(),
            },
        )
        .unwrap();
        assert!(pin_administrator_devices(
            &data_directory,
            &["desktop".to_string(), "laptop".to_string()]
        ));
        assert!(!pin_administrator_devices(
            &data_directory,
            &["vm".to_string()]
        ));
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("vm")).is_err());
        assert!(may_unprotect(&protection(&data_directory).unwrap(), now, &on("desktop")).is_ok());

        // Password: only the right one; the file keeps a hash only.
        let data_directory = temp_dir("unprotect_password");
        let choice = ProtectionChoice::Password {
            password: "open sesame".into(),
        };
        protect(&data_directory, now, choice).unwrap();
        let saved = fs::read_to_string(data_directory.join(PROTECTION_FILE)).unwrap();
        assert!(!saved.contains("open sesame"));
        assert!(unprotect(&data_directory, now, Unlock::Password("wrong")).is_err());
        assert!(unprotect(&data_directory, now, Unlock::Administrator { device: None }).is_err());
        unprotect(&data_directory, now, Unlock::Password("open sesame")).unwrap();
        assert!(!is_protected(&data_directory));
    }

    #[test]
    fn turning_the_protection_off_lifts_every_block() {
        let data_directory = temp_dir("unprotect_blocks");
        fs::create_dir_all(data_directory.join("blocks")).unwrap();
        let mut saved = ai_window_check::SavedBlocks::default();
        saved.processes.insert(
            "steam.exe".into(),
            serde_json::from_value(json!({ "reason": "games", "until": null })).unwrap(),
        );
        fs::write(
            data_directory.join("blocks").join("me.json"),
            serde_json::to_string(&saved).unwrap(),
        )
        .unwrap();
        let now = Utc::now();
        protect(
            &data_directory,
            now,
            ProtectionChoice::Administrator {
                device: None,
                devices: Vec::new(),
            },
        )
        .unwrap();
        unprotect(&data_directory, now, Unlock::Administrator { device: None }).unwrap();
        let after: ai_window_check::SavedBlocks = serde_json::from_str(
            &fs::read_to_string(data_directory.join("blocks").join("me.json")).unwrap(),
        )
        .unwrap();
        assert!(after.processes.is_empty());
    }

    #[test]
    fn a_protection_saved_before_the_options_is_permanent() {
        let data_directory = temp_dir("unprotect_old");
        fs::write(
            data_directory.join(PROTECTION_FILE),
            r#"{ "protected_since": "2026-11-01T00:00:00Z" }"#,
        )
        .unwrap();
        assert_eq!(
            protection(&data_directory).unwrap().mode,
            ProtectionMode::Permanent
        );
        assert!(unprotect(
            &data_directory,
            Utc::now(),
            Unlock::Administrator { device: None }
        )
        .is_err());
    }

    #[test]
    fn an_unreadable_file_is_never_replaced_by_the_defaults() {
        let data_directory = temp_dir("unreadable");
        fs::write(
            data_directory.join("ai_focus.json"),
            "{ \"api_key\": \"k\", broken",
        )
        .unwrap();
        let edit = Edit::Set {
            path: vec!["time_zone".into()],
            value: json!("Korea Standard Time"),
        };
        assert!(apply_now(&data_directory, "ai_focus", &[edit]).is_err());
        let left = fs::read_to_string(data_directory.join("ai_focus.json")).unwrap();
        assert!(left.contains("\"k\""), "{left}");
    }

    #[test]
    fn a_new_key_takes_effect_at_once_in_strict_mode() {
        let data_directory = temp_dir("lockdown_key");
        let now = Utc::now();
        put(
            &data_directory,
            now,
            "ai_focus",
            &json!({ "api_key": "old" }),
            "",
            &[],
        )
        .unwrap();
        protect(&data_directory, now, test_protection()).unwrap();
        let new_key = json!({ "api_key": "new", "model": "other-model" });
        let fix_now = vec![vec!["api_key".to_string()]];
        let outcome = put(
            &data_directory,
            now,
            "ai_focus",
            &new_key,
            "settings tab",
            &fix_now,
        )
        .unwrap();
        assert_eq!(outcome.applied.len(), 1, "{outcome:?}");
        assert!(outcome.applied[0].starts_with("api_key"), "{outcome:?}");
        // The model is not part of the fix: still scheduled.
        assert!(outcome.scheduled.len() == 1);
        assert_eq!(in_force(&data_directory, "ai_focus")["api_key"], "new");
        // Without a lockdown too (the owner: "API Key도 프로그램 업데이트와 마찬가지로 바로
        // 적용되도록 만들어줘"); the model is still scheduled.
        let outcome = put(
            &data_directory,
            now,
            "ai_focus",
            &json!({ "api_key": "third", "model": "cheaper-model" }),
            "",
            &[],
        )
        .unwrap();
        // The key itself is never written out (logs, screens).
        assert_eq!(outcome.applied, ["api_key = (새 키)"], "{outcome:?}");
        assert!(outcome.scheduled.len() == 1);
        assert_eq!(in_force(&data_directory, "ai_focus")["api_key"], "third");
    }

    #[test]
    fn during_setup_edits_take_effect_at_once() {
        let data_directory = temp_dir("setup");
        let now = Utc::now();
        let outcome = put(
            &data_directory,
            now,
            "planner",
            &json!({ "enabled": true, "todos": [] }),
            "settings tab",
            &[],
        )
        .unwrap();
        assert!(outcome.scheduled.is_empty());
        assert!(!outcome.applied.is_empty());
        fs::create_dir_all(data_directory.join("blocks")).unwrap();
        fs::write(
            data_directory.join("blocks").join("work.json"),
            r#"{"processes":{}}"#,
        )
        .unwrap();
        let settings_snapshot = snapshot(&data_directory).unwrap();
        assert_eq!(settings_snapshot.files["planner"]["enabled"], true);
        assert!(settings_snapshot.blocks.contains_key("work"));
        assert!(!settings_snapshot.protected);
        // Content that would not load is refused, and so are other files.
        assert!(put(
            &data_directory,
            now,
            "planner",
            &json!({ "enabled": "yes" }),
            "",
            &[]
        )
        .is_err());
        assert!(put(&data_directory, now, "machine", &json!({}), "", &[]).is_err());
    }

    #[test]
    fn ending_strict_mode_applies_the_scheduled_updates_at_once() {
        let data_directory = temp_dir("end_applies");
        let start = Utc::now();
        put(
            &data_directory,
            start,
            "ai_focus",
            &json!({ "model": "m" }),
            "",
            &[],
        )
        .unwrap();
        protect(
            &data_directory,
            start,
            ProtectionChoice::Password {
                password: "pass1".into(),
            },
        )
        .unwrap();
        let outcome = put(
            &data_directory,
            start,
            "ai_focus",
            &json!({ "model": "cheap" }),
            "settings tab",
            &[],
        )
        .unwrap();
        assert!(outcome.scheduled.len() == 1);
        assert_eq!(in_force(&data_directory, "ai_focus")["model"], "m");
        unprotect(&data_directory, start, Unlock::Password("pass1")).unwrap();
        assert_eq!(in_force(&data_directory, "ai_focus")["model"], "cheap");
        let reservations = snapshot(&data_directory).unwrap().reservations;
        assert!(reservations.scheduled.is_empty(), "{reservations:?}");
    }

    /// The owner: "항목별로 적용시기를 통일해줘".
    #[test]
    fn an_item_of_the_settings_changes_as_a_whole() {
        let data_directory = temp_dir("item");
        let start = Utc::now();
        let before = json!({ "always_allow": ["a.exe"], "strikes_to_block": 2,
            "check_interval_secs": 60 });
        put(&data_directory, start, "ai_focus", &before, "", &[]).unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        // One allowed program for another, and fewer strikes with rarer checks: each item has
        // a looser edit, so nothing changes yet.
        let mut saved = json!({ "always_allow": ["b.exe"], "strikes_to_block": 1,
            "check_interval_secs": 90 });
        let outcome = put(&data_directory, start, "ai_focus", &saved, "", &[]).unwrap();
        assert!(outcome.applied.is_empty(), "{outcome:?}");
        let edits: Vec<usize> = outcome
            .scheduled
            .iter()
            .map(|update| update.edits.len())
            .collect();
        assert_eq!(edits, [2, 2]);
        assert_eq!(
            in_force(&data_directory, "ai_focus")["always_allow"],
            json!(["a.exe"])
        );
        // A stricter edit of an item that waits already waits with it; one of another item
        // does not.
        let file = normalize("ai_focus", &before).unwrap();
        let send = |on: bool| Edit::Set {
            path: vec!["send_screenshot".into()],
            value: json!(on),
        };
        let shorter = Edit::Set {
            path: vec!["max_grant_minutes".into()],
            value: json!(1),
        };
        saved["send_screenshot"] = json!(true);
        saved["max_grant_minutes"] = json!(1);
        let whole = setting_edits::diff(&file, &normalize("ai_focus", &saved).unwrap());
        assert_eq!(
            waiting("ai_focus", &[send(true), shorter], whole, &file),
            [send(true)]
        );
        let outcome = put(&data_directory, start, "ai_focus", &saved, "", &[]).unwrap();
        assert_eq!(outcome.applied, ["max_grant_minutes = 1"]);
        let _ = fs::remove_dir_all(&data_directory);
    }

    /// The owner scheduled one setting at 5 and another at 7: "항목마다 따로 묻게 바꿔줘".
    #[test]
    fn each_item_is_asked_about_on_its_own() {
        let data_directory = temp_dir("own_clock");
        let start = Utc::now();
        let hours = |count: i64| start + Duration::hours(count);
        let save = |at: DateTime<Utc>, content: Value| {
            put(&data_directory, at, "planner", &content, "", &[])
                .unwrap()
                .scheduled
        };
        let scheduled = || snapshot(&data_directory).unwrap().reservations.scheduled;
        let both = |rules: &str| json!({ "life_rules": rules, "instructions": { "pick": "new" } });
        save(start, json!({ "life_rules": "old" }));
        protect(&data_directory, start, test_protection()).unwrap();

        // At 5 o'clock the life rules; two hours later the first "yes", then an instruction.
        let rules = only(save(start, json!({ "life_rules": "new" })));
        assert_eq!(rules.path, ["life_rules"]);
        answer(&data_directory, hours(2), &rules.id, true).unwrap();
        let updates = save(hours(2), both("new"));
        assert_eq!(updates.len(), 2);
        let pick = updates
            .iter()
            .find(|update| update.path == ["instructions", "pick"])
            .unwrap();
        // The life rules keep their "yes" and their next question.
        assert_eq!(scheduled()[0].id, rules.id);
        assert_eq!(scheduled()[0].approvals.len(), 1);
        assert_eq!(scheduled()[0].next_question_at(), hours(4));
        assert_eq!(pick.first_question_at, hours(4));

        // One is refused, the other goes on and takes effect alone.
        answer(&data_directory, hours(4), &rules.id, true).unwrap();
        answer(&data_directory, hours(4), &pick.id, false).unwrap();
        assert_eq!(
            answer(&data_directory, hours(6), &rules.id, true).unwrap(),
            AnswerOutcome::Applied
        );
        let file = in_force(&data_directory, "planner");
        assert_eq!(file["life_rules"], "new");
        assert_ne!(file["instructions"]["pick"], "new");

        // Changing one item again starts only that one over; putting it back withdraws only
        // that one.
        let first = save(hours(7), both("newer"));
        answer(&data_directory, hours(9), &first[0].id, true).unwrap();
        answer(&data_directory, hours(9), &first[1].id, true).unwrap();
        save(hours(9), both("newest"));
        let answers = |path: &str| {
            scheduled()
                .iter()
                .find(|update| update.edits[0].path()[0] == path)
                .map(|update| update.approvals.len())
        };
        assert_eq!(answers("life_rules"), Some(0));
        assert_eq!(answers("instructions"), Some(1));
        save(hours(9), both("new"));
        assert_eq!(answers("life_rules"), None);
        assert_eq!(answers("instructions"), Some(1));
        let endings: Vec<_> = snapshot(&data_directory)
            .unwrap()
            .reservations
            .history
            .iter()
            .map(|record| record.outcome)
            .collect();
        assert_eq!(
            endings,
            [
                ReservationOutcome::Rejected,
                ReservationOutcome::Applied,
                ReservationOutcome::Replaced,
                ReservationOutcome::Withdrawn
            ]
        );
        let _ = fs::remove_dir_all(&data_directory);
    }

    /// Versions before rc.159 kept every item of a file in one update.
    #[test]
    fn an_older_update_of_several_items_is_taken_apart_with_its_answers() {
        let data_directory = temp_dir("take_apart");
        let start = Utc::now();
        let before = json!({ "life_rules": "old", "appointment_rules": "old" });
        put(&data_directory, start, "planner", &before, "", &[]).unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        let set = |key: &str| Edit::Set {
            path: vec![key.into()],
            value: json!("new"),
        };
        let mut old_update = new_reservation(
            start,
            "planner",
            vec![set("life_rules"), set("appointment_rules")],
            "settings tab",
            ReservationOrigin::Settings,
            (7200, 3),
            "",
        );
        old_update.approvals = vec![start + Duration::hours(2), start + Duration::hours(4)];
        let mut todo_change = old_update.clone();
        todo_change.id = "todo".into();
        todo_change.origin = ReservationOrigin::TodoChange;
        let reservations = Reservations {
            scheduled: vec![old_update, todo_change],
            ..Default::default()
        };
        write_reservations(&data_directory, &reservations).unwrap();

        let scheduled = || snapshot(&data_directory).unwrap().reservations.scheduled;
        let ids = |updates: &[Reservation]| -> Vec<String> {
            updates.iter().map(|update| update.id.clone()).collect()
        };
        let updates = scheduled();
        assert_eq!(updates.len(), 3, "a to-do change stays whole");
        assert!(updates.iter().all(|update| update.approvals.len() == 2));
        assert_eq!(ids(&updates), ids(&scheduled()));
        // The second one is answered by the id it was shown with.
        assert_eq!(
            answer(
                &data_directory,
                start + Duration::hours(6),
                &updates[1].id,
                true
            )
            .unwrap(),
            AnswerOutcome::Applied
        );
        let file = in_force(&data_directory, "planner");
        assert_eq!(file["appointment_rules"], "new");
        assert_eq!(file["life_rules"], "old");
        assert_eq!(ids(&scheduled()), [updates[0].id.clone(), "todo".into()]);
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn once_protected_stricter_edits_apply_at_once_and_looser_ones_are_scheduled() {
        let data_directory = temp_dir("split");
        let start = Utc::now();
        let ai_focus = json!({ "always_allow": ["a.exe"], "strikes_to_block": 2, "model": "m" });
        put(&data_directory, start, "ai_focus", &ai_focus, "", &[]).unwrap();
        protect(&data_directory, start, test_protection()).unwrap();

        // Stricter (fewer strikes, a.exe no longer allowed) and looser (another model).
        let saved = json!({ "always_allow": [], "strikes_to_block": 1, "model": "cheap" });
        let outcome = put(
            &data_directory,
            start,
            "ai_focus",
            &saved,
            "settings tab",
            &[],
        )
        .unwrap();
        assert_eq!(outcome.applied.len(), 2, "{outcome:?}");
        let scheduled = only(outcome.scheduled);
        assert_eq!(scheduled.edits, ["model = cheap"]);
        let now_in_force = in_force(&data_directory, "ai_focus");
        assert_eq!(now_in_force["strikes_to_block"], 1);
        assert_eq!(now_in_force["always_allow"], json!([]));
        assert_eq!(now_in_force["model"], "m");

        // Saving again with the same looser edit and one more stricter one keeps the
        // scheduled update and its answers.
        answer(
            &data_directory,
            start + Duration::days(2),
            &scheduled.id,
            true,
        )
        .unwrap();
        let resaved = json!({ "always_allow": [], "strikes_to_block": 1, "model": "cheap", "send_screenshot": true });
        let outcome = put(
            &data_directory,
            start + Duration::days(2),
            "ai_focus",
            &resaved,
            "",
            &[],
        )
        .unwrap();
        assert_eq!(only(outcome.scheduled).id, scheduled.id);
        let kept = &snapshot(&data_directory).unwrap().reservations.scheduled[0];
        assert_eq!(kept.approvals.len(), 1);
        assert_eq!(
            in_force(&data_directory, "ai_focus")["send_screenshot"],
            true
        );

        // The scheduled edit lands on the file as it is then, keeping the stricter edits.
        answer(
            &data_directory,
            start + Duration::days(4),
            &scheduled.id,
            true,
        )
        .unwrap();
        answer(
            &data_directory,
            start + Duration::days(6),
            &scheduled.id,
            true,
        )
        .unwrap();
        let final_file = in_force(&data_directory, "ai_focus");
        assert_eq!(final_file["model"], "cheap");
        assert_eq!(final_file["send_screenshot"], true);
        assert_eq!(final_file["strikes_to_block"], 1);
    }

    #[test]
    fn missing_defaults_in_the_file_in_force_are_not_changes() {
        let data_directory = temp_dir("defaults");
        let start = Utc::now();
        // A sparse file, as an older version or a hand edit leaves it.
        fs::write(
            data_directory.join("ai_focus.json"),
            json!({ "api_key": "k", "send_screenshot": false }).to_string(),
        )
        .unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        // The Settings tab sends the whole typed config, defaults included, with one change.
        let mut full: ai_window_check::AiFocusConfig =
            serde_json::from_value(json!({ "api_key": "k", "send_screenshot": false })).unwrap();
        full.send_screenshot = true;
        let outcome = put(
            &data_directory,
            start,
            "ai_focus",
            &serde_json::to_value(&full).unwrap(),
            "settings tab",
            &[],
        )
        .unwrap();
        assert_eq!(outcome.applied, ["send_screenshot = true"]);
        assert!(outcome.scheduled.is_empty(), "{outcome:?}");
        assert_eq!(
            in_force(&data_directory, "ai_focus")["send_screenshot"],
            true
        );
    }

    #[test]
    fn a_protected_edit_takes_effect_after_three_yes_answers_two_hours_apart() {
        let data_directory = temp_dir("three_yes");
        let start = Utc::now();
        put(
            &data_directory,
            start,
            "planner",
            &json!({ "life_rules": "no games" }),
            "",
            &[],
        )
        .unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        assert!(is_protected(&data_directory));
        let outcome = put(
            &data_directory,
            start,
            "planner",
            &json!({ "life_rules": "games ok" }),
            "claude desktop",
            &[],
        )
        .unwrap();
        let scheduled = only(outcome.scheduled);
        assert!(outcome.applied.is_empty());
        assert_eq!(scheduled.first_question_at, start + Duration::hours(2));
        let id = scheduled.id;
        assert_eq!(
            in_force(&data_directory, "planner")["life_rules"],
            "no games"
        );

        // Not before the question is due.
        assert!(answer(&data_directory, start + Duration::hours(1), &id, true).is_err());
        assert_eq!(
            questions_due(&data_directory, start + Duration::hours(1)),
            0
        );
        // The first question waits until it is answered, here an hour late.
        let first_answer = start + Duration::hours(3);
        assert_eq!(questions_due(&data_directory, first_answer), 1);
        assert_eq!(
            answer(&data_directory, first_answer, &id, true).unwrap(),
            AnswerOutcome::Approved {
                approvals: 1,
                next_question_at: first_answer + Duration::hours(2),
            }
        );
        // The next question is two hours after the answer, not after the schedule (two
        // hours by default since rc.104).
        assert!(answer(&data_directory, start + Duration::hours(4), &id, true).is_err());
        let second_answer = first_answer + Duration::hours(2);
        answer(&data_directory, second_answer, &id, true).unwrap();
        assert_eq!(
            in_force(&data_directory, "planner")["life_rules"],
            "no games"
        );
        assert_eq!(
            answer(
                &data_directory,
                second_answer + Duration::hours(2),
                &id,
                true
            )
            .unwrap(),
            AnswerOutcome::Applied
        );
        assert_eq!(
            in_force(&data_directory, "planner")["life_rules"],
            "games ok"
        );
        let settings_snapshot = snapshot(&data_directory).unwrap();
        assert!(settings_snapshot.reservations.scheduled.is_empty());
        assert_eq!(
            settings_snapshot
                .reservations
                .history
                .back()
                .unwrap()
                .outcome,
            ReservationOutcome::Applied
        );
    }

    #[test]
    fn one_no_rejects_and_other_looser_edits_start_over() {
        let data_directory = temp_dir("no");
        let start = Utc::now();
        put(
            &data_directory,
            start,
            "planner",
            &json!({ "life_rules": "no games" }),
            "",
            &[],
        )
        .unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        assert_eq!(
            protect(
                &data_directory,
                start + Duration::days(9),
                test_protection()
            )
            .unwrap()
            .protected_since,
            Some(start)
        );
        let first = schedule_file(&data_directory, start, json!({ "life_rules": "a" }));
        answer(&data_directory, start + Duration::days(2), &first, true).unwrap();
        // Other looser edits replace the update; its answers are lost.
        let later = start + Duration::days(2) + Duration::seconds(1);
        let second = schedule_file(&data_directory, later, json!({ "life_rules": "b" }));
        let settings_snapshot = snapshot(&data_directory).unwrap();
        assert_eq!(settings_snapshot.reservations.scheduled.len(), 1);
        assert!(settings_snapshot.reservations.scheduled[0]
            .approvals
            .is_empty());
        assert!(answer(&data_directory, start + Duration::days(5), &first, true).is_err());

        let first_question = later + Duration::days(2);
        answer(&data_directory, first_question, &second, true).unwrap();
        assert_eq!(
            answer(
                &data_directory,
                first_question + Duration::days(2),
                &second,
                false
            )
            .unwrap(),
            AnswerOutcome::Rejected
        );
        assert_eq!(
            in_force(&data_directory, "planner")["life_rules"],
            "no games"
        );
        let outcomes: Vec<_> = snapshot(&data_directory)
            .unwrap()
            .reservations
            .history
            .iter()
            .map(|record| record.outcome)
            .collect();
        assert_eq!(
            outcomes,
            [ReservationOutcome::Replaced, ReservationOutcome::Rejected]
        );

        // Saving the file back without the looser edit withdraws the update; withdrawing
        // needs no answer either.
        let third = schedule_file(
            &data_directory,
            start + Duration::days(10),
            json!({ "life_rules": "c" }),
        );
        put(
            &data_directory,
            start + Duration::days(10),
            "planner",
            &json!({ "life_rules": "no games" }),
            "",
            &[],
        )
        .unwrap();
        assert!(snapshot(&data_directory)
            .unwrap()
            .reservations
            .scheduled
            .is_empty());
        assert!(withdraw(&data_directory, start, &third).is_err());
        let fourth = schedule_file(
            &data_directory,
            start + Duration::days(11),
            json!({ "life_rules": "d" }),
        );
        withdraw(&data_directory, start + Duration::days(11), &fourth).unwrap();
        assert!(snapshot(&data_directory)
            .unwrap()
            .reservations
            .scheduled
            .is_empty());
    }

    #[test]
    fn a_separate_permission_is_in_force_at_once_in_setup_and_confirmed_in_strict_mode() {
        let data_directory = temp_dir("separate");
        let start = Utc::now();
        let add = |label: &str| {
            vec![Edit::AddItems {
                path: vec!["visible_runs".into()],
                items: vec![json!(label)],
            }]
        };
        // Setup: in force at once, nothing scheduled.
        let outcome = put_separately(
            &data_directory,
            start,
            "ai_focus",
            &add("창을 보여 주고 설치: a.exe [v1]"),
            "Focus 앱",
            "",
        )
        .unwrap();
        assert!(outcome.scheduled.is_empty());
        assert_eq!(
            in_force(&data_directory, "ai_focus")["visible_runs"],
            json!(["창을 보여 주고 설치: a.exe [v1]"])
        );
        // Strict mode: its own scheduled update, asked about like settings.
        protect(&data_directory, start, test_protection()).unwrap();
        let label = "창을 보여 주고 지우기: CLIP STUDIO PAINT 5.1.5 (Celsys.ClipStudioPaint) [v2]";
        let scheduled = only(
            put_separately(
                &data_directory,
                start,
                "ai_focus",
                &add(label),
                "Focus 앱",
                label,
            )
            .unwrap()
            .scheduled,
        );
        assert_eq!(
            scheduled_additions(&data_directory, "ai_focus", &["visible_runs"]),
            vec![json!(label)]
        );
        // A later save of ai_focus.json schedules its own update and leaves this one alone.
        let mut saved = in_force(&data_directory, "ai_focus");
        saved["model"] = json!("cheaper-model");
        put(
            &data_directory,
            start,
            "ai_focus",
            &saved,
            "settings tab",
            &[],
        )
        .unwrap();
        let reservations = snapshot(&data_directory).unwrap().reservations;
        assert_eq!(reservations.scheduled.len(), 2);
        assert!(reservations
            .scheduled
            .iter()
            .any(|reservation| reservation.id == scheduled.id
                && reservation.origin == ReservationOrigin::Separate));
        // A permission nobody waits for is withdrawn; the wanted one and other updates stay.
        put_separately(
            &data_directory,
            start,
            "ai_focus",
            &add("창을 보여 주고 지우기: 꿀뷰 (Bandisoft.Honeyview) [v3]"),
            "Focus 앱",
            "",
        )
        .unwrap();
        for expected in [1, 0] {
            let withdrawn = withdraw_unwanted_additions(
                &data_directory,
                start,
                "ai_focus",
                &["visible_runs"],
                &|item| item == &json!(label),
            );
            assert_eq!(withdrawn, Ok(expected));
        }
        assert_eq!(
            snapshot(&data_directory)
                .unwrap()
                .reservations
                .scheduled
                .len(),
            2
        );
        let numbers = confirmations(&data_directory);
        let interval = Duration::seconds(numbers.settings_interval_seconds());
        for time in 1..=numbers.settings_times() as i32 {
            answer(
                &data_directory,
                start + interval * time,
                &scheduled.id,
                true,
            )
            .unwrap();
        }
        let runs = in_force(&data_directory, "ai_focus")["visible_runs"].clone();
        assert!(runs.as_array().unwrap().contains(&json!(label)));
        assert!(scheduled_additions(&data_directory, "ai_focus", &["visible_runs"]).is_empty());
        // Taking a permission out is stricter: in force at once, in strict mode too.
        let taken = put_separately(
            &data_directory,
            start,
            "ai_focus",
            &[Edit::RemoveItems {
                path: vec!["visible_runs".into()],
                items: vec![json!(label)],
            }],
            "service",
            "",
        )
        .unwrap();
        assert!(taken.scheduled.is_empty());
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_scheduled_todo_change_is_asked_about_every_two_hours() {
        let data_directory = temp_dir("todo_change");
        let start = Utc::now();
        put(
            &data_directory,
            start,
            "planner",
            &json!({ "todos": [] }),
            "",
            &[],
        )
        .unwrap();
        protect(&data_directory, start, test_protection()).unwrap();
        let todo = json!({ "id": "t1", "title": "Read a novel" });
        let edits = vec![Edit::PutListItem {
            path: vec!["todos".into()],
            id: "t1".into(),
            item: Some(todo.clone()),
        }];
        let scheduled = schedule(
            &data_directory,
            start,
            "planner",
            edits,
            (2 * 3600, 3),
            "to-do tab",
            "add: the AI said no",
        )
        .unwrap();
        assert_eq!(scheduled.first_question_at, start + Duration::hours(2));
        // A settings save of the same file does not replace it.
        schedule_file(
            &data_directory,
            start,
            json!({ "todos": [], "life_rules": "x" }),
        );
        assert_eq!(
            snapshot(&data_directory)
                .unwrap()
                .reservations
                .scheduled
                .len(),
            2
        );
        for hours in [2, 4, 6] {
            answer(
                &data_directory,
                start + Duration::hours(hours),
                &scheduled.id,
                true,
            )
            .unwrap();
        }
        assert_eq!(in_force(&data_directory, "planner")["todos"], json!([todo]));
    }

    #[test]
    fn the_confirmation_numbers_come_from_the_settings_and_loosening_them_is_confirmed_too() {
        let data_directory = temp_dir("numbers");
        let start = Utc::now();
        let numbers = |settings_times: u32, settings_hours: u32| {
            json!({ "confirmations": {
                "settings_times": settings_times, "settings_interval_hours": settings_hours,
                "todo_change_times": 2, "todo_change_interval_hours": 5,
            } })
        };
        // A file from before appointments had numbers: one question, an hour later.
        assert_eq!(confirmations(&data_directory).appointment_change_times(), 1);
        assert_eq!(
            confirmations(&data_directory).appointment_change_interval_seconds(),
            3600
        );
        // Setup: one question a day for settings updates.
        put(&data_directory, start, "planner", &numbers(1, 24), "", &[]).unwrap();
        protect(&data_directory, start, test_protection()).unwrap();

        // Asking more often is stricter: in force now.
        let mut stricter = numbers(2, 24);
        stricter["life_rules"] = json!("games ok");
        let outcome = put(
            &data_directory,
            start,
            "planner",
            &stricter,
            "settings tab",
            &[],
        )
        .unwrap();
        assert_eq!(confirmations(&data_directory).settings_times(), 2);
        // The life rules are scheduled with the numbers now in force: twice, a day apart.
        let scheduled = only(outcome.scheduled);
        assert_eq!(scheduled.first_question_at, start + Duration::hours(24));
        let reservations = snapshot(&data_directory).unwrap().reservations.scheduled;
        assert_eq!(reservations[0].approvals_needed, 2);
        answer(
            &data_directory,
            start + Duration::hours(24),
            &scheduled.id,
            true,
        )
        .unwrap();
        assert_eq!(
            answer(
                &data_directory,
                start + Duration::hours(48),
                &scheduled.id,
                true
            )
            .unwrap(),
            AnswerOutcome::Applied
        );

        // Asking less often is looser: scheduled like any looser edit.
        let later = start + Duration::days(3);
        let outcome = put(
            &data_directory,
            later,
            "planner",
            &{
                let mut looser = numbers(2, 1);
                looser["life_rules"] = json!("games ok");
                looser
            },
            "settings tab",
            &[],
        )
        .unwrap();
        assert!(outcome.scheduled.len() == 1);
        assert_eq!(
            confirmations(&data_directory).settings_interval_seconds(),
            24 * 3600
        );

        // Asking more often about an appointment is stricter although the file does not name
        // the number yet; less often is scheduled.
        let mut asked_about = in_force(&data_directory, "planner");
        asked_about["confirmations"]["appointment_change_times"] = json!(3);
        let outcome = put(
            &data_directory,
            later,
            "planner",
            &asked_about,
            "settings tab",
            &[],
        )
        .unwrap();
        assert!(outcome.scheduled.is_empty(), "{outcome:?}");
        assert_eq!(confirmations(&data_directory).appointment_change_times(), 3);
        asked_about["confirmations"]["appointment_change_times"] = json!(1);
        let outcome = put(
            &data_directory,
            later,
            "planner",
            &asked_about,
            "settings tab",
            &[],
        )
        .unwrap();
        assert_eq!(outcome.scheduled.len(), 1, "{outcome:?}");

        // A to-do change is asked about as its caller says.
        let scheduled = schedule(
            &data_directory,
            later,
            "planner",
            vec![Edit::PutListItem {
                path: vec!["todos".into()],
                id: "t1".into(),
                item: Some(json!({ "id": "t1", "title": "Read" })),
            }],
            (5 * 3600, 2),
            "to-do tab",
            "",
        )
        .unwrap();
        assert_eq!(scheduled.first_question_at, later + Duration::hours(5));
    }

    #[test]
    fn a_list_that_became_a_text_keeps_its_rules_and_ends_its_waiting_list_edits() {
        // `privacy_rules` was a list of rules up to rc.167.
        let data_directory = temp_dir("former_list");
        let now = Utc::now();
        fs::write(
            data_directory.join("planner.json"),
            json!({ "life_rules": "a", "privacy_rules": [
                { "id": "u1", "when": "은행일 경우", "rule": "허용하지 않음" },
                { "id": "u2", "when": "", "rule": "" },
                { "id": "u3", "when": "병원 일일 경우", "rule": "메신저를 허용" } ] })
            .to_string(),
        )
        .unwrap();
        let rules_now = || {
            normalize("planner", &in_force(&data_directory, "planner")).unwrap()["privacy_rules"]
                .clone()
        };
        let kept = "- 은행일 경우 → 허용하지 않음\n- 병원 일일 경우 → 메신저를 허용";
        assert_eq!(rules_now(), kept);
        let removal = Edit::PutListItem {
            path: vec!["privacy_rules".into()],
            id: "u1".into(),
            item: None,
        };
        let life_rules = Edit::Set {
            path: vec!["life_rules".into()],
            value: json!("b"),
        };
        let mut reservations = Reservations::default();
        for edit in [removal, life_rules] {
            reservations.scheduled.push(new_reservation(
                now,
                "planner",
                vec![edit],
                "settings tab",
                ReservationOrigin::Settings,
                (7200, 3),
                "",
            ));
        }
        write_reservations(&data_directory, &reservations).unwrap();
        for _ in 0..2 {
            let read = read_reservations(&data_directory);
            assert_eq!(read.scheduled.len(), 1);
            assert_eq!(read.scheduled[0].describe(), ["life_rules = b"]);
            assert_eq!(read.history.len(), 1);
            assert_eq!(read.history[0].outcome, ReservationOutcome::Withdrawn);
        }
        assert_eq!(rules_now(), kept);
    }

    #[test]
    fn an_older_lock_means_protected_and_its_pending_edits_become_scheduled() {
        let data_directory = temp_dir("migrate");
        let saved_at = Utc::now() - Duration::days(1);
        fs::write(
            data_directory.join("planner.json"),
            json!({ "life_rules": "old" }).to_string(),
        )
        .unwrap();
        fs::write(
            data_directory.join(OLD_LOCK_FILE),
            json!({ "until": saved_at }).to_string(),
        )
        .unwrap();
        fs::write(
            data_directory.join(OLD_PENDING_FILE),
            json!({ "planner": { "content": { "life_rules": "x" }, "saved_at": saved_at } })
                .to_string(),
        )
        .unwrap();
        let settings_snapshot = snapshot(&data_directory).unwrap();
        assert!(settings_snapshot.protected);
        let scheduled = &settings_snapshot.reservations.scheduled;
        assert_eq!(scheduled.len(), 1);
        assert_eq!(scheduled[0].scheduled_at, saved_at);
        assert_eq!(scheduled[0].describe(), ["life_rules = x"]);
        assert!(!data_directory.join(OLD_PENDING_FILE).exists());
        // Read again: the edits were saved.
        assert_eq!(
            snapshot(&data_directory).unwrap().reservations.scheduled[0].describe(),
            ["life_rules = x"]
        );
    }
}

/// The stricter/looser tables of every rule, read through [`direction`].
#[cfg(test)]
mod direction_tests {
    use super::*;
    use serde_json::json;
    use setting_edits::diff;

    /// Every row of the stricter/looser table, pinned before the table moved into the rule
    /// crates (rc.81): the same edits must keep the same direction wherever the table lives.
    #[test]
    fn the_whole_direction_table_is_pinned() {
        use Direction::{Looser, Neutral, Stricter};
        let ai_focus = json!({
            "always_allow": ["a.exe"], "private_apps": ["p.exe"], "strikes_to_block": 2,
            "max_grant_minutes": 120, "max_state_minutes": 1440, "check_interval_secs": 60, "recheck_minutes": 15,
            "seconds_before_first_check": 10, "send_screenshot": false, "daily_budget_usd": 1.0,
            "updatable_programs": ["Kakao.KakaoTalk"],
            "ended_states": ["s1"], "unblocked": ["b1"],
            "model": "m", "api_key": "k", "browsers": ["chrome.exe"], "updated_at": "t",
            "visible_runs": ["창을 보여 주고 설치: a.exe [v1]"],
        });
        let planner = json!({
            "enabled": false, "life_rules": "a", "appointment_rules": "",
            "todo_add_rules": "", "todo_edit_rules": "a", "todo_remove_rules": "",
            "todo_reviews": { "add": false, "edit": true, "remove": false },
            "confirmations": { "settings_times": 3, "settings_interval_hours": 48 },
            "instructions": { "pick": "" }, "always_allowed": ["t1"],
            "cheat": {
                "mode": "charge", "charges": ["0123456 05:00 30"], "carry_over": false,
                "carry_limit_minutes": 60, "hours_limited": true, "hours": ["56 10:00-23:00"],
                "use_limited": true, "use_minutes": 30, "rest_minutes": 30,
                "times": ["21:00-22:00"],
            },
        });
        // (file, field, new value, expected); `+x`/`-x` add or remove the list item `x`.
        let rows: Vec<(&str, &str, Value, Direction)> = vec![
            ("ai_focus", "strikes_to_block", json!(1), Stricter),
            ("ai_focus", "strikes_to_block", json!(3), Looser),
            ("ai_focus", "max_grant_minutes", json!(60), Stricter),
            ("ai_focus", "max_grant_minutes", json!(180), Looser),
            ("ai_focus", "max_state_minutes", json!(600), Stricter),
            ("ai_focus", "max_state_minutes", json!(2880), Looser),
            ("ai_focus", "seconds_before_first_check", json!(5), Stricter),
            ("ai_focus", "seconds_before_first_check", json!(30), Looser),
            ("ai_focus", "check_interval_secs", json!(30), Stricter),
            ("ai_focus", "check_interval_secs", json!(120), Looser),
            ("ai_focus", "recheck_minutes", json!(10), Stricter),
            ("ai_focus", "recheck_minutes", json!(20), Looser),
            ("ai_focus", "recheck_minutes", json!(0), Stricter),
            ("ai_focus", "send_screenshot", json!(true), Stricter),
            ("ai_focus", "daily_budget_usd", json!(2.0), Stricter),
            ("ai_focus", "daily_budget_usd", json!(0.0), Stricter),
            ("ai_focus", "daily_budget_usd", json!(0.5), Looser),
            ("ai_focus", "always_allow", json!("+b.exe"), Looser),
            ("ai_focus", "always_allow", json!("-a.exe"), Stricter),
            ("ai_focus", "private_apps", json!("+q.exe"), Looser),
            ("ai_focus", "private_apps", json!("-p.exe"), Stricter),
            (
                "ai_focus",
                "updatable_programs",
                json!("+Zoom.Zoom"),
                Neutral,
            ),
            (
                "ai_focus",
                "updatable_programs",
                json!("-Kakao.KakaoTalk"),
                Neutral,
            ),
            ("ai_focus", "ended_states", json!("+s2"), Stricter),
            ("ai_focus", "ended_states", json!("-s1"), Looser),
            ("ai_focus", "unblocked", json!("+b2"), Looser),
            ("ai_focus", "unblocked", json!("-b1"), Stricter),
            ("ai_focus", "model", json!("cheap"), Looser),
            ("ai_focus", "api_key", json!("other"), Neutral),
            ("ai_focus", "browsers", json!("+x.exe"), Looser),
            (
                "ai_focus",
                "visible_runs",
                json!("+창을 보여 주고 지우기: b [v2]"),
                Looser,
            ),
            (
                "ai_focus",
                "visible_runs",
                json!("-창을 보여 주고 설치: a.exe [v1]"),
                Stricter,
            ),
            ("ai_focus", "updated_at", json!("u"), Neutral),
            ("planner", "enabled", json!(true), Stricter),
            ("planner", "life_rules", json!("b"), Looser),
            ("planner", "always_allowed", json!(["t1", "t2"]), Looser),
            ("planner", "always_allowed", json!([]), Stricter),
            ("planner", "appointment_rules", json!("no games"), Looser),
            ("planner", "todo_reviews.add", json!(true), Stricter),
            ("planner", "todo_reviews.edit", json!(false), Looser),
            ("planner", "todo_add_rules", json!("no games"), Looser),
            ("planner", "todo_edit_rules", json!(""), Looser),
            (
                "planner",
                "todo_remove_rules",
                json!("only when done"),
                Looser,
            ),
            (
                "planner",
                "confirmations.settings_times",
                json!(4),
                Stricter,
            ),
            ("planner", "confirmations.settings_times", json!(2), Looser),
            (
                "planner",
                "confirmations.settings_interval_hours",
                json!(72),
                Stricter,
            ),
            (
                "planner",
                "confirmations.settings_interval_hours",
                json!(24),
                Looser,
            ),
            ("planner", "instructions.pick", json!("mine"), Looser),
            // Cheat time (rc.101): less of it at once, more of it (or another way) scheduled.
            ("planner", "cheat.mode", json!("off"), Stricter),
            ("planner", "cheat.mode", json!("times"), Looser),
            (
                "planner",
                "cheat.charges",
                json!("-0123456 05:00 30"),
                Stricter,
            ),
            ("planner", "cheat.charges", json!("+0 18:00 10"), Looser),
            ("planner", "cheat.carry_over", json!(true), Looser),
            ("planner", "cheat.carry_limit_minutes", json!(50), Stricter),
            ("planner", "cheat.carry_limit_minutes", json!(90), Looser),
            ("planner", "cheat.hours_limited", json!(false), Looser),
            ("planner", "cheat.hours", json!("-56 10:00-23:00"), Stricter),
            ("planner", "cheat.hours", json!("+0 10:00-11:00"), Looser),
            ("planner", "cheat.use_limited", json!(false), Looser),
            ("planner", "cheat.use_minutes", json!(20), Stricter),
            ("planner", "cheat.use_minutes", json!(40), Looser),
            ("planner", "cheat.rest_minutes", json!(60), Stricter),
            ("planner", "cheat.rest_minutes", json!(0), Looser),
            ("planner", "cheat.times", json!("-21:00-22:00"), Stricter),
            ("planner", "cheat.times", json!("+12:00-13:00"), Looser),
        ];
        for (file, field, new_value, expected) in rows {
            let before = match file {
                "ai_focus" => ai_focus.clone(),
                _ => planner.clone(),
            };
            let mut after = before.clone();
            let keys: Vec<&str> = field.split('.').collect();
            let mut slot = &mut after;
            for key in &keys {
                slot = slot.get_mut(*key).expect("the field is in the fixture");
            }
            match new_value.as_str() {
                Some(item) if item.starts_with('+') => {
                    slot.as_array_mut().unwrap().push(json!(&item[1..]))
                }
                Some(item) if item.starts_with('-') => slot
                    .as_array_mut()
                    .unwrap()
                    .retain(|value| value != &json!(&item[1..])),
                _ => *slot = new_value.clone(),
            }
            let edits = diff(&before, &after);
            assert_eq!(edits.len(), 1, "{file} {field}: {edits:?}");
            let found = direction(file, &edits[0], &before);
            assert_eq!(found, expected, "{file} {field} -> {new_value}");
        }
    }

    #[test]
    fn stricter_and_looser_edits_are_told_apart() {
        let in_force = json!({
            "always_allow": ["a.exe"], "strikes_to_block": 2, "send_screenshot": false,
            "daily_budget_usd": 1.0, "recheck_minutes": 15, "check_interval_secs": 60,
            "ended_states": [], "unblocked": [], "model": "m",
            "updatable_programs": ["Kakao.KakaoTalk"],
        });
        let direction_of = |after: Value| {
            let edits = diff(&in_force, &after);
            assert_eq!(edits.len(), 1, "{edits:?}");
            direction("ai_focus", &edits[0], &in_force)
        };
        let with = |key: &str, value: Value| {
            let mut changed = in_force.clone();
            changed[key] = value;
            changed
        };
        use Direction::{Looser, Neutral, Stricter};
        // The program update list takes effect at once both ways.
        assert_eq!(
            direction_of(with(
                "updatable_programs",
                json!(["Kakao.KakaoTalk", "Slack.Slack"])
            )),
            Neutral
        );
        assert_eq!(direction_of(with("updatable_programs", json!([]))), Neutral);
        assert_eq!(direction_of(with("always_allow", json!([]))), Stricter);
        assert_eq!(
            direction_of(with("always_allow", json!(["a.exe", "b.exe"]))),
            Looser
        );
        assert_eq!(direction_of(with("strikes_to_block", json!(1))), Stricter);
        assert_eq!(direction_of(with("strikes_to_block", json!(3))), Looser);
        assert_eq!(direction_of(with("send_screenshot", json!(true))), Stricter);
        assert_eq!(direction_of(with("daily_budget_usd", json!(2.0))), Stricter);
        assert_eq!(direction_of(with("daily_budget_usd", json!(0.0))), Stricter);
        assert_eq!(direction_of(with("daily_budget_usd", json!(0.5))), Looser);
        assert_eq!(direction_of(with("recheck_minutes", json!(0))), Stricter);
        assert_eq!(direction_of(with("recheck_minutes", json!(30))), Looser);
        assert_eq!(direction_of(with("ended_states", json!(["s1"]))), Stricter);
        assert_eq!(direction_of(with("unblocked", json!(["b1"]))), Looser);
        assert_eq!(direction_of(with("model", json!("other"))), Looser);

        let planner = json!({ "enabled": false, "life_rules": "a" });
        let planner_direction =
            |after: Value| direction("planner", &diff(&planner, &after)[0], &planner);
        assert_eq!(
            planner_direction(json!({ "enabled": true, "life_rules": "a" })),
            Stricter
        );
        assert_eq!(
            planner_direction(json!({ "enabled": false, "life_rules": "b" })),
            Looser
        );
    }
}
