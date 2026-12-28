//! Responsibility: Do the administrator jobs the user may not do themselves, in the service:
//! update the programs the settings list (on request and once a day), uninstall a program winget
//! knows when the user asks (`uninstall`), install from a signed installer (`installer`), and
//! keep the time zone of the settings.
//!
//! The user's account is a standard account, so they cannot uninstall this app or change the
//! clock. Some programs (KakaoTalk, for example) need an administrator to update. The user
//! never gets administrator rights for that: the agent writes a request file, and the service
//! (SYSTEM, in session 0, where no window can be seen or used) runs
//! `winget upgrade --id <program> --silent` for programs in `updatable_programs` only. winget
//! checks the downloaded installer against the hash in its catalogue. The only other commands
//! are `winget uninstall` for a program the user picks from the service's list (`uninstall`) and
//! a signed installer (`installer`).
//!
//! A standard user may change the time zone, which would shift the hours of the life rules.
//! The service puts the time zone of the settings (`time_zone`) back within seconds and
//! records every reset.
//!
//! Files in the data folder: `update_requests\<id>.json` (written by agents, removed by the
//! service) and `system_care.json` (written by the service only).
//! Walkthrough (Korean): `docs/multi_account.md` 6.5.

pub mod installer;
#[cfg(windows)]
pub mod job;
pub mod relay;
#[cfg(windows)]
pub mod relay_windows;
pub mod self_update;
pub mod stop;
pub mod uninstall;
pub mod visible;

use ai_window_check::AiFocusConfig;
use chrono::{DateTime, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

pub const REQUESTS_FOLDER: &str = "update_requests";
pub const STATE_FILE: &str = "system_care.json";
/// The service's list of installed programs (written by the service only).
pub const INSTALLED_FILE: &str = "installed_programs.json";
/// Present while an agent waits for a new list of installed programs.
pub const INSTALLED_REQUEST_FILE: &str = "installed_programs_request";
/// Where winget writes the ids of the installed programs (`winget export`).
#[cfg_attr(not(windows), allow(dead_code))]
const EXPORT_FILE: &str = "installed_programs_export.json";
/// The daily automatic update runs once a day, from this local hour on.
pub const AUTO_UPDATE_FROM_HOUR: u32 = 4;
const KEEP_RUNS: usize = 30;
const KEEP_RESETS: usize = 20;

/// Responsibility: Name how one update ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateOutcome {
    Updated,
    /// It was not installed, so the service installed it (for every account).
    Installed,
    AlreadyUpToDate,
    NotInstalled,
    Failed,
}

/// Responsibility: Carry one update the user asked for, from the agent to the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    pub id: String,
    pub program: String,
    pub requested_at: DateTime<Utc>,
    /// The Windows user who asked.
    pub requested_by: String,
}

/// Responsibility: Record one update the service ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRun {
    pub program: String,
    /// The daily update, not a request.
    pub automatic: bool,
    pub requested_by: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub outcome: UpdateOutcome,
    /// What winget said, shortened.
    pub message: String,
}

/// Responsibility: Record one time zone the service put back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeZoneReset {
    pub at: DateTime<Utc>,
    pub from: String,
    pub to: String,
}

/// Responsibility: Hold what the service did (the contents of `system_care.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CareState {
    /// Newest last.
    pub runs: Vec<UpdateRun>,
    pub last_automatic: Option<DateTime<Utc>>,
    /// The program being updated now.
    pub running: Option<String>,
    /// Newest last.
    pub time_zone_resets: Vec<TimeZoneReset>,
    /// Why the time zone could not be read or put back, if it could not.
    pub time_zone_error: String,
    /// Installer runs (`installer`), newest last.
    pub installs: Vec<installer::InstallRun>,
    /// The installer running now (its file name).
    pub installing: Option<String>,
    /// Uninstall runs (`uninstall`), newest last.
    pub uninstalls: Vec<uninstall::UninstallRun>,
    /// The program being uninstalled now (its name).
    pub uninstalling: Option<String>,
    /// Visible runs (`visible`), newest last.
    pub visible_runs: Vec<visible::VisibleRun>,
    /// The visible run going on now (what it does).
    pub visible_running: Option<String>,
    /// What was going on when the service ended (an update of this program, a restart of the
    /// PC): it did not finish. Until the next program starts.
    pub interrupted: Option<Interrupted>,
}

impl CareState {
    /// What the service does now, by name: "창 없이 지우기: CLIP STUDIO PAINT 5.1.5".
    pub fn going_on(&self) -> Vec<String> {
        let named =
            |what: &str, name: &Option<String>| name.as_ref().map(|name| format!("{what}: {name}"));
        [
            named("업데이트", &self.running),
            named("창 없이 설치", &self.installing),
            named("창 없이 지우기", &self.uninstalling),
            // It says what it is itself.
            self.visible_running.clone(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// Responsibility: Record the work the service's end cut off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interrupted {
    pub what: Vec<String>,
    /// When the service noticed (its next start).
    pub noticed_at: DateTime<Utc>,
}

/// Responsibility: Carry what the Focus app shows about updates and the time zone.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CareStatus {
    pub programs: Vec<String>,
    pub auto_update: bool,
    pub pending: Vec<UpdateRequest>,
    pub state: CareState,
    /// The time zone of the settings, and the PC's time zone now.
    pub time_zone: String,
    pub time_zone_now: String,
    /// The programs winget knows on this PC, as the service last listed them.
    pub installed: Option<InstalledList>,
    /// A new list was asked for and the service has not written it yet.
    pub installed_waiting: bool,
    /// Installers waiting for the service, oldest first.
    pub pending_installs: Vec<installer::InstallRequest>,
    /// Uninstalls waiting for the service, oldest first.
    pub pending_uninstalls: Vec<uninstall::UninstallRequest>,
    /// Visible runs not done yet (waiting for their permission or their turn), oldest first.
    pub pending_visible: Vec<visible::VisibleRequest>,
    /// The relayed run going on now and the question it asks (`relay`).
    pub relay: Option<relay::RelayState>,
}

/// What the id of a program winget does not know starts with; its registry key follows. A
/// winget id cannot hold a colon, so such a program never gets onto the update list.
pub const WINDOWS_ID_START: &str = "windows:";

/// Is `program` the id of a program only Windows' own list knows ([`WINDOWS_ID_START`])?
pub fn is_windows_id(program: &str) -> bool {
    program
        .strip_prefix(WINDOWS_ID_START)
        .is_some_and(|key| !key.trim().is_empty())
}

/// Responsibility: Describe one program installed on this PC: one winget can update, or one
/// only Windows' own list knows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstalledProgram {
    /// The winget id (what `updatable_programs` holds), or [`WINDOWS_ID_START`] and the
    /// registry key of a program winget does not know.
    pub id: String,
    pub name: String,
    pub version: String,
    /// The newer version winget offers, if any.
    pub available: String,
    /// Who made it, for a program winget does not know.
    pub publisher: String,
}

/// Responsibility: Hold the service's last list of installed programs
/// (the contents of `installed_programs.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstalledList {
    pub listed_at: Option<DateTime<Utc>>,
    pub programs: Vec<InstalledProgram>,
    /// Why the list could not be read, if it could not.
    pub error: String,
}

/// A winget id: letters, digits and `.`, `-`, `_`, `+` only.
pub fn is_program_id(program: &str) -> bool {
    !program.is_empty()
        && program.len() <= 128
        && program
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ".-_+".contains(character))
}

/// The listed id `program` stands for, ignoring case.
fn listed(config: &AiFocusConfig, program: &str) -> Option<String> {
    config
        .updatable_programs
        .iter()
        .find(|listed| listed.eq_ignore_ascii_case(program.trim()))
        .cloned()
}

/// Ask the service to update `program` (agent side). Refused for a program the settings do
/// not list, and when that program already waits.
pub fn request_update(
    data_directory: &Path,
    config: &AiFocusConfig,
    program: &str,
    requested_by: &str,
    now: DateTime<Utc>,
) -> Result<UpdateRequest, String> {
    let program = listed(config, program).ok_or_else(|| {
        format!(
            "'{program}'은 업데이트할 프로그램 목록에 없습니다. 설정 탭의 '다른 프로그램 업데이트'에서 \
             먼저 넣으세요"
        )
    })?;
    if !is_program_id(&program) {
        return Err(format!("'{program}'은 winget 이름의 모양이 아닙니다"));
    }
    if pending_requests(data_directory)
        .iter()
        .any(|(_, request)| request.program == program)
    {
        return Err(format!("{program}의 업데이트를 이미 기다리고 있습니다"));
    }
    let request = UpdateRequest {
        id: format!(
            "{}-{}",
            now.timestamp_nanos_opt().unwrap_or_default(),
            std::process::id()
        ),
        program,
        requested_at: now,
        requested_by: requested_by.to_string(),
    };
    let folder = data_directory.join(REQUESTS_FOLDER);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&request).map_err(|error| error.to_string())?;
    let temporary = folder.join(format!("{}.tmp", request.id));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, folder.join(format!("{}.json", request.id)))
        .map_err(|error| error.to_string())?;
    Ok(request)
}

/// The requests the service has not taken yet, oldest first.
pub fn pending_requests(data_directory: &Path) -> Vec<(PathBuf, UpdateRequest)> {
    let Ok(entries) = fs::read_dir(data_directory.join(REQUESTS_FOLDER)) else {
        return Vec::new();
    };
    let mut requests: Vec<(PathBuf, UpdateRequest)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            let request = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
            Some((path, request))
        })
        .collect();
    requests.sort_by_key(|(_, request)| request.requested_at);
    requests
}

pub fn read_state(data_directory: &Path) -> CareState {
    fs::read_to_string(data_directory.join(STATE_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn write_state(data_directory: &Path, state: &CareState) {
    let path = data_directory.join(STATE_FILE);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec_pretty(state)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(&temporary, bytes))
        .and_then(|_| fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!("could not save {STATE_FILE}: {error}");
    }
}

/// What the Focus app shows.
/// Change the state file (service side): read, changed and written as one step, because the
/// service's time zone and program threads both write it.
pub(crate) fn change_state(data_directory: &Path, change: impl FnOnce(&mut CareState)) {
    static CHANGING: Mutex<()> = Mutex::new(());
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let before = read_state(data_directory);
    let mut state = before.clone();
    change(&mut state);
    if state != before {
        write_state(data_directory, &state);
    }
}

/// Mark a program as running now, with `mark` (one of the `…ing` fields).
pub(crate) fn mark_running(data_directory: &Path, mark: impl FnOnce(&mut CareState)) {
    change_state(data_directory, |state| {
        state.interrupted = None;
        mark(state);
    });
}

/// When the service starts, nothing runs yet: what the files say is running was cut off when
/// the service last ended. Without this the Focus app showed "지우는 중" for ever, with nothing
/// there to stop.
pub fn forget_interrupted(data_directory: &Path, now: DateTime<Utc>) {
    relay::forget(data_directory);
    let what = read_state(data_directory).going_on();
    if what.is_empty() {
        return;
    }
    tracing::warn!("cut off when the service ended: {}", what.join(", "));
    change_state(data_directory, |state| {
        state.running = None;
        state.installing = None;
        state.uninstalling = None;
        state.visible_running = None;
        state.interrupted = Some(Interrupted {
            what,
            noticed_at: now,
        });
    });
}

pub fn status(data_directory: &Path, config: &AiFocusConfig) -> CareStatus {
    CareStatus {
        programs: config.updatable_programs.iter().cloned().collect(),
        auto_update: config.auto_update_programs,
        pending: pending_requests(data_directory)
            .into_iter()
            .map(|(_, request)| request)
            .collect(),
        state: read_state(data_directory),
        time_zone: config.time_zone.clone(),
        time_zone_now: current_time_zone().unwrap_or_default(),
        installed: read_installed_list(data_directory),
        installed_waiting: data_directory.join(INSTALLED_REQUEST_FILE).exists(),
        pending_installs: installer::pending_installs(data_directory)
            .into_iter()
            .map(|(_, request)| request)
            .collect(),
        pending_uninstalls: uninstall::pending_uninstalls(data_directory)
            .into_iter()
            .map(|(_, request)| request)
            .collect(),
        pending_visible: visible::pending(data_directory)
            .into_iter()
            .map(|(_, request)| request)
            .collect(),
        relay: relay::read_state(data_directory),
    }
}

/// Ask the service for a new list of installed programs (agent side).
pub fn request_installed_list(data_directory: &Path) -> Result<(), String> {
    fs::write(
        data_directory.join(INSTALLED_REQUEST_FILE),
        Utc::now().to_rfc3339(),
    )
    .map_err(|error| error.to_string())
}

pub fn read_installed_list(data_directory: &Path) -> Option<InstalledList> {
    serde_json::from_str(&fs::read_to_string(data_directory.join(INSTALLED_FILE)).ok()?).ok()
}

/// One pass of the service: when an agent asked for it, list the installed programs with
/// `list` ([`installed_programs`] in production: the programs and what could not be read) and
/// write the list.
pub fn list_installed_if_asked(
    data_directory: &Path,
    list: &dyn Fn(&Path) -> (Vec<InstalledProgram>, String),
) {
    let request = data_directory.join(INSTALLED_REQUEST_FILE);
    if !request.exists() {
        return;
    }
    tracing::info!("listing the installed programs");
    let (programs, error) = list(data_directory);
    let installed = InstalledList {
        listed_at: Some(Utc::now()),
        programs,
        error,
    };
    let path = data_directory.join(INSTALLED_FILE);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec_pretty(&installed)
        .map_err(std::io::Error::other)
        .and_then(|bytes| fs::write(&temporary, bytes))
        .and_then(|_| fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!("could not save {INSTALLED_FILE}: {error}");
    }
    // Removed last, so the Focus app shows "waiting" until the list is there.
    let _ = fs::remove_file(request);
}

/// The installed programs: each id of `winget export` (the exact ids winget can update), with
/// the name, version and newer version from the table `winget list` printed. The table's
/// headers are in the PC's language and long cells end in "…", so rows are found by the id.
pub fn installed_from(
    export_json: &str,
    list_table: &str,
) -> Result<Vec<InstalledProgram>, String> {
    let export: serde_json::Value =
        serde_json::from_str(export_json).map_err(|error| format!("winget export: {error}"))?;
    let mut ids: Vec<String> = export["Sources"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|source| source["Packages"].as_array().cloned().unwrap_or_default())
        .filter_map(|package| package["PackageIdentifier"].as_str().map(str::to_string))
        .filter(|id| is_program_id(id))
        .collect();
    ids.sort_by_key(|id| id.to_lowercase());
    ids.dedup_by(|first, second| first.eq_ignore_ascii_case(second));
    let rows: Vec<&str> = list_table
        .lines()
        .skip_while(|line| !is_rule_line(line))
        .skip(1)
        .collect();
    Ok(ids
        .into_iter()
        .map(|id| {
            rows.iter()
                .find_map(|row| program_in_row(row, &id))
                .unwrap_or_else(|| InstalledProgram {
                    name: id.clone(),
                    id,
                    ..InstalledProgram::default()
                })
        })
        .collect())
}

/// The line of dashes under a winget table's headers.
fn is_rule_line(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 10 && line.chars().all(|character| character == '-')
}

/// `id`'s program in one row of `winget list` (name, id, version, newer version, source), if
/// the row is that program's.
fn program_in_row(row: &str, id: &str) -> Option<InstalledProgram> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (position, character) in row.char_indices() {
        match (character.is_whitespace(), start) {
            (true, Some(token_start)) => {
                tokens.push((token_start, &row[token_start..position]));
                start = None;
            }
            (false, None) => start = Some(position),
            _ => {}
        }
    }
    if let Some(token_start) = start {
        tokens.push((token_start, &row[token_start..]));
    }
    let matches_id = |token: &str| {
        token.eq_ignore_ascii_case(id)
            || token.strip_suffix('…').is_some_and(|shortened| {
                !shortened.is_empty() && id.to_lowercase().starts_with(&shortened.to_lowercase())
            })
    };
    // The id is not the first cell: that is the name.
    let index = (1..tokens.len()).find(|&index| matches_id(tokens[index].1))?;
    let name = row[..tokens[index].0].trim().to_string();
    let mut cells: Vec<String> = Vec::new();
    let mut after = tokens[index + 1..]
        .iter()
        .map(|(_, token)| *token)
        .peekable();
    while let Some(token) = after.next() {
        // winget writes an unknown version as "< 1.2" or "> 1.2".
        if (token == "<" || token == ">") && after.peek().is_some() {
            cells.push(format!("{token} {}", after.next().unwrap_or_default()));
        } else {
            cells.push(token.to_string());
        }
    }
    if cells.last().is_some_and(|last| last == "winget") {
        cells.pop();
    }
    Some(InstalledProgram {
        id: id.to_string(),
        name: if name.is_empty() {
            id.to_string()
        } else {
            name
        },
        version: cells.first().cloned().unwrap_or_default(),
        available: cells.get(1).cloned().unwrap_or_default(),
        ..InstalledProgram::default()
    })
}

/// The daily update is due: not yet run on this local day, and it is past
/// [`AUTO_UPDATE_FROM_HOUR`].
pub fn automatic_due(last: Option<DateTime<Utc>>, now: DateTime<Local>) -> bool {
    now.hour() >= AUTO_UPDATE_FROM_HOUR
        && last.is_none_or(|last| last.with_timezone(&Local).date_naive() < now.date_naive())
}

/// One pass of the service: run the requested updates, then the daily one when it is due.
/// `update` runs one program (winget in production).
pub fn run_updates(
    data_directory: &Path,
    config: &AiFocusConfig,
    now: DateTime<Local>,
    update: &dyn Fn(&str) -> (UpdateOutcome, String),
) {
    for (path, request) in pending_requests(data_directory) {
        // Taken first, so a crash in the update does not repeat it forever.
        let _ = fs::remove_file(&path);
        match listed(config, &request.program).filter(|program| is_program_id(program)) {
            Some(program) => run_one(
                data_directory,
                &program,
                false,
                &request.requested_by,
                update,
            ),
            None => record(
                data_directory,
                UpdateRun {
                    program: request.program.clone(),
                    automatic: false,
                    requested_by: request.requested_by.clone(),
                    started_at: Utc::now(),
                    finished_at: Utc::now(),
                    outcome: UpdateOutcome::Failed,
                    message: "업데이트할 프로그램 목록에 없습니다".into(),
                },
            ),
        }
    }
    if !config.auto_update_programs || config.updatable_programs.is_empty() {
        return;
    }
    if !automatic_due(read_state(data_directory).last_automatic, now) {
        return;
    }
    // Marked before running: a failing update is tried again tomorrow, not every few seconds.
    change_state(data_directory, |state| {
        state.last_automatic = Some(now.with_timezone(&Utc));
    });
    for program in config
        .updatable_programs
        .iter()
        .filter(|program| is_program_id(program))
    {
        run_one(data_directory, program, true, "", update);
    }
}

fn run_one(
    data_directory: &Path,
    program: &str,
    automatic: bool,
    requested_by: &str,
    update: &dyn Fn(&str) -> (UpdateOutcome, String),
) {
    let _running = stop::begin(data_directory);
    mark_running(data_directory, |state| {
        state.running = Some(program.to_string());
    });
    let started_at = Utc::now();
    tracing::info!("updating {program} (automatic: {automatic})");
    let (outcome, message) = update(program);
    tracing::info!("update of {program}: {outcome:?} {message}");
    record(
        data_directory,
        UpdateRun {
            program: program.to_string(),
            automatic,
            requested_by: requested_by.to_string(),
            started_at,
            finished_at: Utc::now(),
            outcome,
            message,
        },
    );
}

fn record(data_directory: &Path, run: UpdateRun) {
    change_state(data_directory, |state| {
        state.running = None;
        state.runs.push(run);
        let extra = state.runs.len().saturating_sub(KEEP_RUNS);
        state.runs.drain(..extra);
    });
}

/// Responsibility: Say what [`guard_time_zone`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeZoneAction {
    Nothing,
    /// The settings had no time zone; the PC's one is now the setting.
    Recorded(String),
    /// The PC's time zone differed and was put back.
    PutBack {
        from: String,
        to: String,
    },
    Failed(String),
}

/// One pass of the service: keep the time zone of the settings. `current` is the PC's time
/// zone; `set` changes it.
pub fn guard_time_zone(
    data_directory: &Path,
    config: &AiFocusConfig,
    current: Result<String, String>,
    set: &dyn Fn(&str) -> Result<(), String>,
) -> TimeZoneAction {
    let action = match current {
        Err(error) => TimeZoneAction::Failed(format!("시간대를 읽지 못했습니다: {error}")),
        Ok(current) if config.time_zone.trim().is_empty() => {
            let edit = machine::setting_edits::Edit::Set {
                path: vec!["time_zone".into()],
                value: serde_json::Value::String(current.clone()),
            };
            match machine::settings::apply_now(
                data_directory,
                ai_window_check::SETTINGS_FILE.name,
                &[edit],
            ) {
                Ok(()) => TimeZoneAction::Recorded(current),
                Err(error) => {
                    TimeZoneAction::Failed(format!("시간대를 설정에 적지 못했습니다: {error}"))
                }
            }
        }
        Ok(current) if current == config.time_zone.trim() => TimeZoneAction::Nothing,
        Ok(current) => match set(config.time_zone.trim()) {
            Ok(()) => TimeZoneAction::PutBack {
                from: current,
                to: config.time_zone.trim().to_string(),
            },
            Err(error) => TimeZoneAction::Failed(format!(
                "시간대를 '{}'(으)로 되돌리지 못했습니다: {error}",
                config.time_zone.trim()
            )),
        },
    };
    change_state(data_directory, |state| match &action {
        TimeZoneAction::PutBack { from, to } => {
            tracing::warn!("time zone changed to {from}; put back to {to}");
            state.time_zone_resets.push(TimeZoneReset {
                at: Utc::now(),
                from: from.clone(),
                to: to.clone(),
            });
            let extra = state.time_zone_resets.len().saturating_sub(KEEP_RESETS);
            state.time_zone_resets.drain(..extra);
            state.time_zone_error.clear();
        }
        TimeZoneAction::Failed(error) => {
            if state.time_zone_error != *error {
                tracing::warn!("{error}");
            }
            state.time_zone_error = error.clone();
        }
        TimeZoneAction::Recorded(zone) => {
            tracing::info!("time zone {zone} recorded in the settings");
            state.time_zone_error.clear();
        }
        TimeZoneAction::Nothing => state.time_zone_error.clear(),
    });
    action
}

/// The PC's time zone as `tzutil /g` names it (`Korea Standard Time`, `…_dstoff`).
#[cfg(windows)]
pub fn current_time_zone() -> Result<String, String> {
    use windows_sys::Win32::System::Time::{
        GetDynamicTimeZoneInformation, DYNAMIC_TIME_ZONE_INFORMATION,
    };
    // SAFETY: an all-zero DYNAMIC_TIME_ZONE_INFORMATION is valid, and the call fills it.
    let mut information: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `information` is a valid out-pointer.
    let result = unsafe { GetDynamicTimeZoneInformation(&mut information) };
    if result == u32::MAX {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let name_units = &information.TimeZoneKeyName;
    let length = name_units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name_units.len());
    let mut name = String::from_utf16_lossy(&name_units[..length]);
    if u8::from(information.DynamicDaylightTimeDisabled) != 0 {
        name.push_str("_dstoff");
    }
    Ok(name)
}

#[cfg(not(windows))]
pub fn current_time_zone() -> Result<String, String> {
    Err("시간대 지키기는 Windows에서만 됩니다".into())
}

/// Set the PC's time zone with `tzutil /s` (needs the service's rights).
#[cfg(windows)]
pub fn set_time_zone(name: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("tzutil")
        .args(["/s", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(short_output(&output.stdout, &output.stderr))
    }
}

#[cfg(not(windows))]
pub fn set_time_zone(_name: &str) -> Result<(), String> {
    Err("시간대 지키기는 Windows에서만 됩니다".into())
}

/// winget's error "no applicable update found".
const WINGET_NO_UPDATE: u32 = 0x8A15_002B;
/// winget's error "no installed package found".
const WINGET_NOT_INSTALLED: u32 = 0x8A15_0014;
/// winget's error "no applicable installer found" (here: none that installs for every account).
const WINGET_NO_APPLICABLE_INSTALLER: u32 = 0x8A15_0010;
/// winget's error "package is already installed".
const WINGET_ALREADY_INSTALLED: u32 = 0x8A15_0061;
/// An update that runs longer is stopped.
#[cfg(windows)]
const UPDATE_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Update `program` with winget, silently and without a window (service side). When winget
/// finds it not installed, install it for every account (`--scope machine`): a program the
/// service installs for itself alone would not reach the user.
#[cfg(windows)]
pub fn winget_upgrade(program: &str) -> (UpdateOutcome, String) {
    if !is_program_id(program) {
        return (
            UpdateOutcome::Failed,
            "winget 이름의 모양이 아닙니다".into(),
        );
    }
    let winget = match winget_path() {
        Ok(winget) => winget,
        Err(diagnosis) => {
            return (
                UpdateOutcome::Failed,
                format!("서비스가 winget을 찾지 못했습니다 ({diagnosis})"),
            )
        }
    };
    let common = [
        "--id",
        program,
        "--exact",
        "--source",
        "winget",
        "--silent",
        "--disable-interactivity",
        "--accept-source-agreements",
        "--accept-package-agreements",
    ];
    let upgrade = match run_winget(&winget, &[&["upgrade"][..], &common].concat()) {
        Ok((code, stdout, stderr)) => outcome_of(code, short_output(&stdout, &stderr)),
        Err(message) => return (UpdateOutcome::Failed, message),
    };
    if upgrade.0 != UpdateOutcome::NotInstalled {
        return upgrade;
    }
    tracing::info!("{program} is not installed; installing it");
    let for_everyone = match run_winget(
        &winget,
        &[&["install", "--scope", "machine"][..], &common].concat(),
    ) {
        Ok((code, stdout, stderr)) => (code, short_output(&stdout, &stderr)),
        Err(message) => return (UpdateOutcome::Failed, message),
    };
    if for_everyone.0.map(|code| code as u32) != Some(WINGET_NO_APPLICABLE_INSTALLER) {
        return install_outcome_of(for_everyone.0, for_everyone.1);
    }
    // Many catalogue entries do not say whose the install is, so "--scope machine" finds no
    // installer for them; their installers mostly need an administrator and install for
    // everyone anyway (Clip Studio Paint on the owner's PC). Once more without the scope.
    tracing::info!("{program}: no installer says \"machine\"; installing without a scope");
    match run_winget(&winget, &[&["install"][..], &common].concat()) {
        Ok((code, stdout, stderr)) => {
            let (outcome, output) = install_outcome_of(code, short_output(&stdout, &stderr));
            let output = if outcome == UpdateOutcome::Installed {
                format!(
                    "설치 파일이 누구에게 설치하는지 밝히지 않아 범위를 정하지 않고 설치했습니다. \
                     작업 계정의 시작 메뉴에 보이지 않으면 서비스 계정에만 설치된 것입니다. {output}"
                )
            } else {
                output
            };
            (outcome, output)
        }
        Err(message) => (UpdateOutcome::Failed, message),
    }
}

#[cfg(not(windows))]
pub fn winget_upgrade(_program: &str) -> (UpdateOutcome, String) {
    (
        UpdateOutcome::Failed,
        "프로그램 업데이트는 Windows에서만 됩니다".into(),
    )
}

/// The programs installed for every account: those winget can update, then those only Windows'
/// own list ("설치된 앱") has. What could not be read is in the second part; the rest of the
/// list still counts.
pub fn installed_programs(work_folder: &Path) -> (Vec<InstalledProgram>, String) {
    let mut errors = Vec::new();
    let mut programs = winget_installed(work_folder).unwrap_or_else(|error| {
        errors.push(error);
        Vec::new()
    });
    match visible::uninstall_entries() {
        Ok(entries) => {
            let others = visible::programs_winget_misses(&entries, &programs);
            programs.extend(others);
        }
        Err(error) => errors.push(error),
    }
    (programs, errors.join(" "))
}

/// Is `program` (an id of [`installed_programs`]) still installed?
pub fn is_installed(work_folder: &Path, program: &str) -> Result<bool, String> {
    if is_windows_id(program) {
        return visible::uninstall_entries()
            .map(|entries| entries.iter().any(|entry| entry.has_id(program)));
    }
    winget_installed(work_folder).map(|installed| {
        installed
            .iter()
            .any(|listed| listed.id.eq_ignore_ascii_case(program))
    })
}

/// The installed programs winget can update, as the service sees them (`winget export` for
/// the ids, `winget list` for the names). `work_folder` holds the export file meanwhile.
#[cfg(windows)]
pub fn winget_installed(work_folder: &Path) -> Result<Vec<InstalledProgram>, String> {
    let winget = winget_path()
        .map_err(|diagnosis| format!("서비스가 winget을 찾지 못했습니다 ({diagnosis})"))?;
    let export_path = work_folder.join(EXPORT_FILE);
    let _ = fs::remove_file(&export_path);
    let export_argument = export_path.to_string_lossy().to_string();
    let (code, stdout, stderr) = run_hidden(
        &winget,
        &[
            "export",
            "--output",
            &export_argument,
            "--source",
            "winget",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        LIST_TIME_LIMIT,
        LIST_TIME_LIMIT,
    )?;
    let export_json = fs::read_to_string(&export_path).map_err(|error| {
        format!(
            "winget export가 목록을 쓰지 못했습니다 (코드 {code:?}, {error}). {}",
            short_output(&stdout, &stderr)
        )
    })?;
    let _ = fs::remove_file(&export_path);
    let (_, list_stdout, _) = run_hidden(
        &winget,
        &[
            "list",
            "--source",
            "winget",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        LIST_TIME_LIMIT,
        LIST_TIME_LIMIT,
    )?;
    installed_from(&export_json, &String::from_utf8_lossy(&list_stdout))
}

#[cfg(not(windows))]
pub fn winget_installed(_work_folder: &Path) -> Result<Vec<InstalledProgram>, String> {
    Err("설치된 프로그램 목록은 Windows에서만 읽을 수 있습니다".into())
}

/// Run winget with `arguments`, without a window, for at most [`UPDATE_TIME_LIMIT`]: its exit
/// code and output.
#[cfg(windows)]
fn run_winget(
    winget: &Path,
    arguments: &[&str],
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), String> {
    run_hidden(winget, arguments, UPDATE_TIME_LIMIT, UPDATE_TIME_LIMIT)
}

/// How long the rest of a program's output may take after it ended.
#[cfg(windows)]
const OUTPUT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Responsibility: Collect a program's output on a thread of its own, and give up waiting for
/// its end when a program that got away still holds it open (that wait had no limit, and
/// nothing could stop it).
#[cfg_attr(not(windows), allow(dead_code))]
struct OutputReader {
    bytes: Arc<Mutex<Vec<u8>>>,
    thread: std::thread::JoinHandle<()>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl OutputReader {
    fn start(source: Option<impl std::io::Read + Send + 'static>) -> OutputReader {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let collected = bytes.clone();
        let thread = std::thread::spawn(move || {
            let Some(mut source) = source else {
                return;
            };
            let mut part = [0u8; 4096];
            while let Ok(length @ 1..) = source.read(&mut part) {
                collected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&part[..length]);
            }
        });
        OutputReader { bytes, thread }
    }

    /// The output so far, once it has ended or `limit` has passed.
    fn finish(self, limit: std::time::Duration) -> Vec<u8> {
        let started = std::time::Instant::now();
        while !self.thread.is_finished() && started.elapsed() < limit {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::mem::take(&mut *self.bytes.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// How long winget may take to list the installed programs: everything else waits behind it.
#[cfg(windows)]
const LIST_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Run `program` with `arguments`, without a window, for at most `limit`, and what it started for at most `rest_limit` after it ended (then all is stopped, as when the user
/// asks: [`stop`]); its exit code and output. Waits until every program it started has ended too
/// ([`job::Job`]): an installer that starts a copy of itself and ends at once is not done.
#[cfg(windows)]
pub(crate) fn run_hidden(
    program: &Path,
    arguments: &[&str],
    limit: std::time::Duration,
    rest_limit: std::time::Duration,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), String> {
    let mut command = std::process::Command::new(program);
    command.args(arguments);
    run_command(command, limit, rest_limit)
}

/// [`run_hidden`] for a prepared command.
#[cfg(windows)]
fn run_command(
    mut command: std::process::Command,
    limit: std::time::Duration,
    rest_limit: std::time::Duration,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), String> {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let job = job::Job::new()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("프로그램을 실행하지 못했습니다: {error}"))?;
    // What it starts from now on joins the job. (Something started in the first instant may
    // escape; installers start their second copy later than that.)
    // SAFETY: the child's handle stays open while `child` lives.
    if let Err(error) = unsafe { job.assign(child.as_raw_handle()) } {
        tracing::warn!("{error}");
    }
    // Read the output on threads, or a full pipe would stop the program.
    let stdout_reader = OutputReader::start(child.stdout.take());
    let stderr_reader = OutputReader::start(child.stderr.take());
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > limit || stop::asked() => {
                job.terminate();
                let _ = child.kill();
                break None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(500)),
            Err(_) => break None,
        }
    };
    // The programs it started (a copy of the installer, for example) may still run.
    let left = limit.saturating_sub(started.elapsed());
    let rest = job.wait(left.min(rest_limit), &[]);
    let stdout = stdout_reader.finish(OUTPUT_LIMIT);
    let stderr = stderr_reader.finish(OUTPUT_LIMIT);
    match status {
        Some(status) if rest.finished => Ok((status.code(), stdout, stderr)),
        _ if stop::asked() => Err("멈추기를 눌러 멈췄습니다.".into()),
        Some(_) => Err(format!(
            "프로그램은 끝났지만 그 프로그램이 띄운 다른 프로그램(예: 설치 프로그램의 복사본)이 \
             {}분 안에 끝나지 않아 멈췄습니다. 창 없이 실행되므로, 누군가 눌러 주기를 기다렸을 \
             수 있습니다. '대신 눌러 주며' 다시 해 보세요. {}",
            rest_limit.as_secs() / 60,
            short_output(&stdout, &stderr)
        )),
        None => Err(format!(
            "{}분 안에 끝나지 않아 멈췄습니다. 창 없이 실행되므로, 누군가 눌러 주기를 기다렸을 \
             수 있습니다. '대신 눌러 주며' 다시 해 보세요. {}",
            limit.as_secs() / 60,
            short_output(&stdout, &stderr)
        )),
    }
}

/// Run a PowerShell `script` with `variables` in its environment, for at most two minutes: its
/// exit code and output. (Without a limit, one that hangs held up every program job.)
#[cfg(windows)]
pub(crate) fn run_powershell(
    script: &str,
    variables: &[(&str, &Path)],
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), String> {
    let mut command = std::process::Command::new(
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .args(["-Command", script]);
    for (name, value) in variables {
        command.env(name, value);
    }
    run_command(
        command,
        std::time::Duration::from_secs(2 * 60),
        std::time::Duration::from_secs(10),
    )
}

/// The outcome of winget's exit code.
pub fn outcome_of(code: Option<i32>, output: String) -> (UpdateOutcome, String) {
    match code.map(|code| code as u32) {
        Some(0) => (UpdateOutcome::Updated, output),
        Some(WINGET_NO_UPDATE) => (UpdateOutcome::AlreadyUpToDate, output),
        Some(WINGET_NOT_INSTALLED) => (UpdateOutcome::NotInstalled, output),
        Some(code) => (
            UpdateOutcome::Failed,
            format!("winget 오류 {code:#X}. {output}"),
        ),
        None => (UpdateOutcome::Failed, output),
    }
}

/// The outcome of `winget install`'s exit code (run when the update found nothing installed).
pub fn install_outcome_of(code: Option<i32>, output: String) -> (UpdateOutcome, String) {
    match code.map(|code| code as u32) {
        Some(0) => (UpdateOutcome::Installed, output),
        // The install found the program installed after all (the upgrade, which matches
        // installed programs differently, did not) and nothing newer: up to date.
        Some(WINGET_NO_UPDATE) => (UpdateOutcome::AlreadyUpToDate, output),
        Some(WINGET_NO_APPLICABLE_INSTALLER) => (
            UpdateOutcome::Failed,
            format!(
                "설치되어 있지 않아 설치하려 했지만, 이 프로그램에는 모든 사용자에게 설치하는 설치 \
                 파일이 없어 서비스가 설치할 수 없습니다. {output}"
            ),
        ),
        Some(WINGET_NOT_INSTALLED) => (
            UpdateOutcome::Failed,
            format!("winget 목록에 이 이름의 프로그램이 없습니다. {output}"),
        ),
        Some(WINGET_ALREADY_INSTALLED) => (
            UpdateOutcome::Failed,
            format!(
                "업데이트할 때는 설치되어 있지 않다고 했는데, 설치할 때는 이미 설치되어 있다고 \
                 합니다. {output}"
            ),
        ),
        Some(code) => (
            UpdateOutcome::Failed,
            format!(
                "설치되어 있지 않아 설치하려 했지만 실패했습니다: winget 오류 {code:#X}. {output}"
            ),
        ),
        None => (UpdateOutcome::Failed, output),
    }
}

/// The App Installer package's publisher id, the end of its folder names.
const APP_INSTALLER_PUBLISHER: &str = "8wekyb3d8bbwe";

/// The winget of the newest App Installer package. The service has no user profile, so winget
/// is not on its PATH: the packages come from the WindowsApps folder and from Windows' own list
/// (`Get-AppxPackage -AllUsers`, which also knows packages installed on another drive). On
/// failure, says what was looked at.
#[cfg(windows)]
fn winget_path() -> Result<PathBuf, String> {
    let program_files = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let apps_folder = program_files.join("WindowsApps");
    let mut notes = Vec::new();
    let mut packages: Vec<PathBuf> = Vec::new();
    match fs::read_dir(&apps_folder) {
        Ok(entries) => packages.extend(
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| is_app_installer_folder(path)),
        ),
        Err(error) => notes.push(format!("{}을 읽지 못함: {error}", apps_folder.display())),
    }
    match installed_app_installers() {
        Ok(locations) => packages.extend(locations),
        Err(error) => notes.push(format!("Windows의 앱 목록을 읽지 못함: {error}")),
    }
    newest_winget(packages).map_err(|searched| {
        notes.insert(0, searched);
        notes.join("; ")
    })
}

/// The install folders of App Installer for every account, as Windows lists them.
#[cfg(windows)]
fn installed_app_installers() -> Result<Vec<PathBuf>, String> {
    let (code, stdout, stderr) = run_powershell(
        "Get-AppxPackage -AllUsers -Name Microsoft.DesktopAppInstaller | \
         ForEach-Object { $_.InstallLocation }",
        &[],
    )?;
    if code != Some(0) {
        return Err(short_output(&stdout, &stderr));
    }
    Ok(String::from_utf8_lossy(&stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect())
}

/// An App Installer package's own folder (`Microsoft.DesktopAppInstaller_<version>_<cpu>__<publisher>`),
/// not its bundle or language folders.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_app_installer_folder(path: &Path) -> bool {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .is_some_and(|name| {
            name.starts_with("Microsoft.DesktopAppInstaller_")
                && name.ends_with(&format!("__{APP_INSTALLER_PUBLISHER}"))
        })
}

/// The version in a package folder's name, for ordering (`1.29.380.0` -> [1, 29, 380, 0]).
#[cfg_attr(not(windows), allow(dead_code))]
fn package_version(path: &Path) -> Vec<u32> {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
        .split('_')
        .nth(1)
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// The winget of the newest of `packages` that has one; otherwise, which folders were searched.
#[cfg_attr(not(windows), allow(dead_code))]
fn newest_winget(mut packages: Vec<PathBuf>) -> Result<PathBuf, String> {
    packages.sort();
    packages.dedup();
    packages.sort_by_key(|package| std::cmp::Reverse(package_version(package)));
    if let Some(winget) = packages.iter().find_map(|package| winget_in(package)) {
        return Ok(winget);
    }
    let names: Vec<String> = packages
        .iter()
        .map(|package| package.display().to_string())
        .collect();
    Err(if names.is_empty() {
        "앱 설치 관리자 폴더를 찾지 못함".into()
    } else {
        format!("앱 설치 관리자 폴더 [{}]에 winget이 없음", names.join(", "))
    })
}

/// The winget program inside one App Installer package folder: the program its manifest names
/// for the `winget.exe` command, else a `winget.exe` in the folder or one level below.
#[cfg_attr(not(windows), allow(dead_code))]
fn winget_in(package: &Path) -> Option<PathBuf> {
    let from_manifest = fs::read_to_string(package.join("AppxManifest.xml"))
        .ok()
        .and_then(|manifest| winget_executable_in_manifest(&manifest))
        .map(|executable| package.join(executable));
    let below = fs::read_dir(package)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("winget.exe"));
    from_manifest
        .into_iter()
        .chain(std::iter::once(package.join("winget.exe")))
        .chain(below)
        .find(|candidate| candidate.is_file())
}

/// The `Executable` of the manifest entry that gives the `winget.exe` command (the attribute
/// nearest before `Alias="winget.exe"`).
#[cfg_attr(not(windows), allow(dead_code))]
fn winget_executable_in_manifest(manifest: &str) -> Option<String> {
    let alias = manifest.find("Alias=\"winget.exe\"")?;
    let attribute = "Executable=\"";
    let start = manifest[..alias].rfind(attribute)? + attribute.len();
    let length = manifest[start..].find('"')?;
    let executable = manifest[start..start + length].trim();
    (!executable.is_empty() && !executable.contains("..")).then(|| executable.to_string())
}

/// The last few meaningful lines of a program's output (winget draws progress bars).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn short_output(stdout: &[u8], stderr: &[u8]) -> String {
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    let lines: Vec<&str> = text
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .filter(|line| !line.contains('█') && !line.contains('▒'))
        .collect();
    let start = lines.len().saturating_sub(4);
    lines[start..].join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::cell::RefCell;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dw_care_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn config_with(programs: &[&str]) -> AiFocusConfig {
        AiFocusConfig {
            updatable_programs: programs.iter().map(|program| program.to_string()).collect(),
            ..AiFocusConfig::default()
        }
    }

    #[test]
    fn only_listed_programs_are_requested_and_run() {
        let data = folder("requests");
        let config = config_with(&["Kakao.KakaoTalk"]);
        let now = Utc::now();
        assert!(request_update(&data, &config, "Valve.Steam", "me", now).is_err());
        let request = request_update(&data, &config, "kakao.kakaotalk", "me", now).unwrap();
        assert_eq!(request.program, "Kakao.KakaoTalk");
        assert!(
            request_update(&data, &config, "Kakao.KakaoTalk", "me", now).is_err(),
            "already waiting"
        );
        let ran = RefCell::new(Vec::new());
        let update = |program: &str| {
            ran.borrow_mut().push(program.to_string());
            (UpdateOutcome::Updated, "done".to_string())
        };
        // 03:00: the request runs, the daily update is not due yet.
        let night = Local.with_ymd_and_hms(2026, 11, 2, 3, 0, 0).unwrap();
        run_updates(&data, &config, night, &update);
        assert_eq!(*ran.borrow(), ["Kakao.KakaoTalk"]);
        assert!(pending_requests(&data).is_empty());
        let state = read_state(&data);
        assert_eq!(state.runs.len(), 1);
        assert!(!state.runs[0].automatic);
        assert_eq!(state.runs[0].requested_by, "me");
        assert!(state.running.is_none());

        // 09:00: the daily update runs once.
        let morning = Local.with_ymd_and_hms(2026, 11, 2, 9, 0, 0).unwrap();
        run_updates(&data, &config, morning, &update);
        run_updates(&data, &config, morning, &update);
        assert_eq!(ran.borrow().len(), 2);
        assert!(read_state(&data).runs[1].automatic);

        // A program taken off the list after the request is not run.
        request_update(&data, &config, "Kakao.KakaoTalk", "me", now).unwrap();
        run_updates(&data, &config_with(&[]), morning, &update);
        assert_eq!(ran.borrow().len(), 2);
        assert_eq!(read_state(&data).runs[2].outcome, UpdateOutcome::Failed);
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn program_ids_cannot_carry_other_arguments() {
        assert!(is_program_id("Kakao.KakaoTalk"));
        assert!(is_program_id("Notepad++.Notepad++"));
        assert!(!is_program_id("Kakao.KakaoTalk --uninstall"));
        assert!(!is_program_id("\"x\""));
        assert!(!is_program_id(""));
    }

    #[test]
    fn winget_is_found_through_the_manifest_or_the_folder() {
        let root = folder("winget_lookup");
        let old = root.join("Microsoft.DesktopAppInstaller_1.9.100.0_x64__8wekyb3d8bbwe");
        let new = root.join("Microsoft.DesktopAppInstaller_1.29.380.0_x64__8wekyb3d8bbwe");
        let language = root.join(
            "Microsoft.DesktopAppInstaller_1.29.380.0_neutral_split.language-ko_8wekyb3d8bbwe",
        );
        for package in [&old, &new, &language] {
            fs::create_dir_all(package).unwrap();
        }
        assert!(is_app_installer_folder(&old) && is_app_installer_folder(&new));
        assert!(!is_app_installer_folder(&language));
        // The old package has winget.exe at its top; the new one only through its manifest.
        fs::write(old.join("winget.exe"), b"").unwrap();
        fs::create_dir_all(new.join("cli")).unwrap();
        fs::write(new.join(r"cli").join("wg.exe"), b"").unwrap();
        fs::write(
            new.join("AppxManifest.xml"),
            r#"<Application Id="winget" Executable="cli\wg.exe"><uap3:Extension Category="windows.appExecutionAlias" Executable="cli/wg.exe"><desktop:ExecutionAlias Alias="winget.exe"/></uap3:Extension></Application>"#,
        )
        .unwrap();
        assert_eq!(
            newest_winget(vec![old.clone(), new.clone(), old.clone()]).unwrap(),
            new.join("cli/wg.exe")
        );
        // Without the manifest, a winget.exe one level below is found.
        fs::remove_file(new.join("AppxManifest.xml")).unwrap();
        fs::write(new.join("cli").join("winget.exe"), b"").unwrap();
        assert_eq!(
            newest_winget(vec![old.clone(), new.clone()]).unwrap(),
            new.join("cli").join("winget.exe")
        );
        // Nothing found: the error names the folders searched.
        fs::remove_file(new.join("cli").join("winget.exe")).unwrap();
        let error = newest_winget(vec![new.clone()]).unwrap_err();
        assert!(error.contains("1.29.380.0"), "{error}");
        assert_eq!(
            newest_winget(Vec::new()).unwrap_err(),
            "앱 설치 관리자 폴더를 찾지 못함"
        );
        assert_eq!(
            winget_executable_in_manifest(r#"Executable="..\x.exe" Alias="winget.exe""#),
            None
        );
    }

    #[test]
    fn installed_programs_come_from_the_export_with_the_tables_names() {
        let export = r#"{"Sources":[{"Packages":[
            {"PackageIdentifier":"Kakao.KakaoTalk"},
            {"PackageIdentifier":"Microsoft.VisualStudioCode"},
            {"PackageIdentifier":"Anthropic.Claude"},
            {"PackageIdentifier":"Git.Git"},
            {"PackageIdentifier":"bad id; rm"}],
            "SourceDetails":{"Name":"winget"}}]}"#;
        // A Korean table: headers in Korean, a long id cut short with "…", an unknown version.
        let table = "   - \\ |\r\n\
이름                          ID                           버전          사용 가능     원본\n\
--------------------------------------------------------------------------------------------\n\
카카오톡                      Kakao.KakaoTalk              4.2.1.3683    4.2.3.3720    winget\n\
Microsoft Visual Studio Code  Microsoft.VisualStudioCo…    1.95.0                      winget\n\
Git                           Git.Git                      < 2.40.0                    winget\n";
        let programs = installed_from(export, table).unwrap();
        let ids: Vec<&str> = programs.iter().map(|program| program.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Anthropic.Claude",
                "Git.Git",
                "Kakao.KakaoTalk",
                "Microsoft.VisualStudioCode"
            ]
        );
        let kakao = &programs[2];
        assert_eq!(
            (
                kakao.name.as_str(),
                kakao.version.as_str(),
                kakao.available.as_str()
            ),
            ("카카오톡", "4.2.1.3683", "4.2.3.3720")
        );
        let code = &programs[3];
        assert_eq!(
            (
                code.name.as_str(),
                code.version.as_str(),
                code.available.as_str()
            ),
            ("Microsoft Visual Studio Code", "1.95.0", "")
        );
        assert_eq!(programs[1].version, "< 2.40.0");
        // Not in the table: shown by its id alone.
        assert_eq!(programs[0].name, "Anthropic.Claude");
        assert!(installed_from("not json", table).is_err());
    }

    #[test]
    fn the_installed_list_is_written_only_when_asked() {
        let data_directory = folder("installed_list");
        let calls = RefCell::new(0);
        let list = |_: &Path| {
            *calls.borrow_mut() += 1;
            let program = InstalledProgram {
                id: "Kakao.KakaoTalk".into(),
                name: "카카오톡".into(),
                ..InstalledProgram::default()
            };
            (vec![program], String::new())
        };
        list_installed_if_asked(&data_directory, &list);
        assert_eq!(*calls.borrow(), 0);
        assert!(read_installed_list(&data_directory).is_none());
        request_installed_list(&data_directory).unwrap();
        let config = AiFocusConfig::default();
        assert!(status(&data_directory, &config).installed_waiting);
        list_installed_if_asked(&data_directory, &list);
        list_installed_if_asked(&data_directory, &list);
        assert_eq!(*calls.borrow(), 1);
        let shown = status(&data_directory, &config);
        assert!(!shown.installed_waiting);
        let installed = shown.installed.unwrap();
        assert_eq!(installed.programs[0].name, "카카오톡");
        assert!(installed.listed_at.is_some() && installed.error.is_empty());
        // A failed listing is written with its reason.
        request_installed_list(&data_directory).unwrap();
        list_installed_if_asked(&data_directory, &|_: &Path| {
            (Vec::new(), "winget 없음".to_string())
        });
        let installed = read_installed_list(&data_directory).unwrap();
        assert!(installed.programs.is_empty());
        assert_eq!(installed.error, "winget 없음");
    }

    #[test]
    fn winget_exit_codes() {
        assert_eq!(outcome_of(Some(0), String::new()).0, UpdateOutcome::Updated);
        assert_eq!(
            outcome_of(Some(0x8A15_002Bu32 as i32), String::new()).0,
            UpdateOutcome::AlreadyUpToDate
        );
        assert_eq!(
            outcome_of(Some(0x8A15_0014u32 as i32), String::new()).0,
            UpdateOutcome::NotInstalled
        );
        assert_eq!(outcome_of(Some(1), String::new()).0, UpdateOutcome::Failed);
        assert_eq!(
            install_outcome_of(Some(0), String::new()).0,
            UpdateOutcome::Installed
        );
        // Slack on the owner's PC: the upgrade said "not installed", the install found it
        // installed and up to date.
        assert_eq!(
            install_outcome_of(Some(0x8A15_002Bu32 as i32), String::new()).0,
            UpdateOutcome::AlreadyUpToDate
        );
        let (outcome, message) = install_outcome_of(Some(0x8A15_0010u32 as i32), String::new());
        assert_eq!(outcome, UpdateOutcome::Failed);
        assert!(message.contains("모든 사용자에게 설치하는"), "{message}");
        assert_eq!(
            install_outcome_of(Some(1), String::new()).0,
            UpdateOutcome::Failed
        );
        assert_eq!(
            short_output(
                "Found KakaoTalk\r  ██████▒▒ 50%\r\nSuccessfully installed\n".as_bytes(),
                b""
            ),
            "Found KakaoTalk / Successfully installed"
        );
    }

    #[test]
    fn the_time_zone_is_recorded_once_and_then_kept() {
        let data = folder("time_zone");
        fs::write(data.join("ai_focus.json"), "{}").unwrap();
        let set_to = RefCell::new(Vec::new());
        let set = |name: &str| {
            set_to.borrow_mut().push(name.to_string());
            Ok(())
        };
        let config = AiFocusConfig::default();
        assert_eq!(
            guard_time_zone(&data, &config, Ok("Korea Standard Time".into()), &set),
            TimeZoneAction::Recorded("Korea Standard Time".into())
        );
        let saved: AiFocusConfig =
            serde_json::from_str(&fs::read_to_string(data.join("ai_focus.json")).unwrap()).unwrap();
        assert_eq!(saved.time_zone, "Korea Standard Time");

        assert_eq!(
            guard_time_zone(&data, &saved, Ok("Korea Standard Time".into()), &set),
            TimeZoneAction::Nothing
        );
        assert_eq!(
            guard_time_zone(&data, &saved, Ok("Pacific Standard Time".into()), &set),
            TimeZoneAction::PutBack {
                from: "Pacific Standard Time".into(),
                to: "Korea Standard Time".into()
            }
        );
        assert_eq!(*set_to.borrow(), ["Korea Standard Time"]);
        assert_eq!(read_state(&data).time_zone_resets.len(), 1);
        let failing = |_: &str| Err("denied".to_string());
        assert!(matches!(
            guard_time_zone(&data, &saved, Ok("UTC".into()), &failing),
            TimeZoneAction::Failed(_)
        ));
        assert!(read_state(&data).time_zone_error.contains("denied"));
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn work_cut_off_by_the_services_end_is_no_longer_shown_as_running() {
        let data = std::env::temp_dir().join(format!("dw_interrupted_{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        fs::create_dir_all(&data).unwrap();
        // Nothing was going on: nothing to tell.
        forget_interrupted(&data, Utc::now());
        assert_eq!(read_state(&data), CareState::default());
        // The service was stopped (an update) in the middle of an uninstall and a relay.
        write_state(
            &data,
            &CareState {
                uninstalling: Some("CLIP STUDIO PAINT 5.1.5".into()),
                visible_running: Some("지우기: Small (Small)".into()),
                ..CareState::default()
            },
        );
        fs::write(data.join(relay::RELAY_FILE), "{}").unwrap();
        forget_interrupted(&data, Utc::now());
        let state = read_state(&data);
        assert_eq!((state.uninstalling, state.visible_running), (None, None));
        assert_eq!(
            state.interrupted.unwrap().what,
            [
                "창 없이 지우기: CLIP STUDIO PAINT 5.1.5",
                "지우기: Small (Small)"
            ]
        );
        assert!(!data.join(relay::RELAY_FILE).exists());
        // Told until the next program starts.
        mark_running(&data, |state| {
            state.running = Some("Kakao.KakaoTalk".into())
        });
        assert!(read_state(&data).interrupted.is_none());
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn output_held_open_by_a_program_that_got_away_is_not_waited_for() {
        /// Responsibility: Give some output and then never end.
        struct HeldOpen(bool);
        impl std::io::Read for HeldOpen {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if self.0 {
                    std::thread::sleep(std::time::Duration::from_secs(600));
                }
                self.0 = true;
                buffer[..4].copy_from_slice(b"done");
                Ok(4)
            }
        }
        let started = std::time::Instant::now();
        let reader = OutputReader::start(Some(HeldOpen(false)));
        assert_eq!(
            reader.finish(std::time::Duration::from_millis(300)),
            b"done"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        // Output that ends is read to the end, at once.
        let reader = OutputReader::start(Some(std::io::Cursor::new(vec![7u8; 10_000])));
        assert_eq!(
            reader.finish(std::time::Duration::from_secs(30)).len(),
            10_000
        );
    }

    /// The service's thread comes back within seconds after "멈추기", with what runs stopped,
    /// and the list read next is not stopped by it.
    #[cfg(windows)]
    #[test]
    fn a_stop_ends_a_real_program_and_not_the_next_one() {
        let _alone = stop::ONE_REAL_PROGRAM
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let data = std::env::temp_dir().join(format!("dw_real_stop_{}", std::process::id()));
        fs::create_dir_all(&data).unwrap();
        let running = stop::begin(&data);
        let asking = std::thread::spawn({
            let data = data.clone();
            move || {
                // Again and again: other tests start programs of their own meanwhile.
                for _ in 0..20 {
                    stop::request(&data).unwrap();
                    stop::watch(&data);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        });
        let started = std::time::Instant::now();
        let ended = run_hidden(
            Path::new(r"C:\Windows\System32\cmd.exe"),
            // A program started by the program, as an uninstaller's copy of itself.
            &["/c", "ping -n 120 127.0.0.1"],
            UPDATE_TIME_LIMIT,
            UPDATE_TIME_LIMIT,
        );
        assert!(ended.is_err(), "{ended:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        asking.join().unwrap();
        drop(running);
        let (code, stdout, _) = run_powershell(
            "Write-Output $env:DW_WORD",
            &[("DW_WORD", Path::new("hello"))],
        )
        .unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(String::from_utf8_lossy(&stdout).trim(), "hello");
        let _ = fs::remove_dir_all(&data);
    }
}
