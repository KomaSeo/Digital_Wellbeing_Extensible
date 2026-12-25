//! Responsibility: Install or uninstall a program with its own windows shown on the user's
//! screen, with administrator rights, once strict mode allows it.
//!
//! The silent ways (`installer`, `uninstall`) run in session 0, where no window can be seen.
//! A setup or an uninstaller that asks something then waits forever (the owner's Clip Studio
//! Paint: InstallShield setups need a recorded answer file to run silently). The owner: "그냥
//! silent하게 하지 말고 관리자 권한을 제거 설치 프로그램에 한정해서 주면 안되나", and, on hearing
//! that a program shown with administrator rights can open other programs with those rights
//! (its "browse" window can run a .bat that changes the clock), "나는 장기적으로 엄격모드를 쓸 수
//! 있도록 만들고 싶은데". So a visible run is a looser change like any other:
//! - The agent writes a request (`visible_requests\<id>.json`; an installer is copied next to
//!   it and its signature checked, as for a silent install) and adds the request's label to
//!   `ai_focus.json`'s `visible_runs` through `machine::settings::put_separately`: in force at
//!   once during setup, a scheduled update of its own in strict mode, which needs the
//!   confirmations like every looser change.
//! - The service runs a request only while its label is in force, in the session of the user
//!   who asked (on their screen, as SYSTEM), and takes the label out first, so each permission
//!   is used once.
//! - In strict mode, programs that open a way around the rules (a command prompt, PowerShell,
//!   the registry editor, Explorer, ...; [`REFUSED_PROGRAMS`]) are stopped when they appear
//!   inside the run. This is a speed bump, not a wall: a short command can finish first.
//! - At most [`VISIBLE_TIME_LIMIT`]; then everything it started is stopped.
//! - A request whose permission was refused or withdrawn is dropped after
//!   [`NOT_ALLOWED_AFTER`].
//!
//! Walkthrough (Korean): `docs/multi_account.md` 6.5.

use crate::installer::{self, InstallerKind, SignatureCheck};
use crate::{change_state, mark_running, INSTALLED_REQUEST_FILE};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const VISIBLE_FOLDER: &str = "visible_requests";
/// The field of `ai_focus.json` that holds the visible runs allowed now (their labels).
pub const FIELD: &str = "visible_runs";
/// A request with no permission in force and none scheduled is dropped after this long (its
/// scheduled update was refused or withdrawn).
pub const NOT_ALLOWED_AFTER: chrono::Duration = chrono::Duration::minutes(10);
/// The longest a visible run may take.
pub const VISIBLE_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Programs stopped when they appear inside a visible run in strict mode: each could run
/// anything with administrator rights.
pub const REFUSED_PROGRAMS: [&str; 14] = [
    "cmd.exe",
    "powershell.exe",
    "powershell_ise.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "regedit.exe",
    "regedt32.exe",
    "taskmgr.exe",
    "explorer.exe",
    "notepad.exe",
    "mmc.exe",
    "wsl.exe",
];
const KEEP_RUNS: usize = 20;

/// Responsibility: Say what a visible run does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VisibleAction {
    /// Run a signed installer (copied next to the request) with its own windows.
    Install {
        file_name: String,
        kind: InstallerKind,
        publisher: String,
    },
    /// Run the Windows uninstall command of a program on the service's list (`program` is its
    /// id there).
    Uninstall { program: String, name: String },
}

impl VisibleAction {
    /// What the user reads: "설치: CSP_504w_setup.exe (서명: CELSYS,Inc.)".
    pub fn describe(&self) -> String {
        match self {
            VisibleAction::Install {
                file_name,
                publisher,
                ..
            } => format!("설치: {file_name} (서명: {publisher})"),
            // The registry key of a program winget does not know says nothing to the user.
            VisibleAction::Uninstall { program, name } if crate::is_windows_id(program) => {
                format!("지우기: {name}")
            }
            VisibleAction::Uninstall { program, name } => format!("지우기: {name} ({program})"),
        }
    }
}

/// Responsibility: Say how a run's windows reach the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibleMode {
    /// The windows themselves on the user's screen, with administrator rights: needs a
    /// permission (strict mode's confirmations).
    #[default]
    Shown,
    /// The windows stay hidden; the Focus app shows a copy and the service presses what the
    /// user picks (`relay`). Nothing to escape through, so it runs at once in strict mode too.
    Relayed,
}

/// Responsibility: Carry one visible run the user asked for, from the agent to the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleRequest {
    pub id: String,
    pub action: VisibleAction,
    /// What goes into `visible_runs` (and so into the scheduled update the user confirms).
    pub label: String,
    pub requested_at: DateTime<Utc>,
    /// The Windows user who asked: the windows open in their session.
    pub requested_by: String,
    #[serde(default)]
    pub mode: VisibleMode,
}

/// Responsibility: Name how one visible run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibleOutcome {
    /// Installed, or uninstalled (checked on the list of installed programs).
    Done,
    /// Installed; Windows needs a restart to finish.
    RestartNeeded,
    Failed,
    /// Not run: the signature no longer held, or the program may not be uninstalled.
    Refused,
    /// Not run: strict mode's confirmations did not allow it (refused or withdrawn).
    NotAllowed,
}

/// Responsibility: Record one visible run the service ran (or dropped).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleRun {
    pub action: VisibleAction,
    pub requested_by: String,
    pub requested_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub outcome: VisibleOutcome,
    pub message: String,
}

/// The label of request `id`: "창을 보여 주고 설치: … [id]". The id at the end ties a
/// permission to its request.
pub fn label_of(id: &str, action: &VisibleAction) -> String {
    format!("창을 보여 주고 {} [{id}]", action.describe())
}

fn new_id(now: DateTime<Utc>) -> String {
    format!(
        "v{}-{}",
        now.timestamp_nanos_opt().unwrap_or_default(),
        std::process::id()
    )
}

fn write_request(data_directory: &Path, request: &VisibleRequest) -> Result<(), String> {
    let folder = data_directory.join(VISIBLE_FOLDER);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(request).map_err(|error| error.to_string())?;
    let temporary = folder.join(format!("{}.tmp", request.id));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, folder.join(format!("{}.json", request.id)))
        .map_err(|error| error.to_string())
}

/// Ask for the installer at `source` to be run with its windows shown (agent side): the file
/// is copied next to the request and its signature checked with `check`. The caller then asks
/// for the permission (the label in `visible_runs`).
pub fn request_install(
    data_directory: &Path,
    source: &Path,
    kind: InstallerKind,
    mode: VisibleMode,
    requested_by: &str,
    now: DateTime<Utc>,
    check: &dyn Fn(&Path) -> Result<SignatureCheck, String>,
) -> Result<VisibleRequest, String> {
    let id = new_id(now);
    let copy_folder = data_directory.join(VISIBLE_FOLDER).join(&id);
    let (file_name, publisher) = installer::copy_checked(source, kind, &copy_folder, check)?;
    let action = VisibleAction::Install {
        file_name,
        kind,
        publisher,
    };
    let request = VisibleRequest {
        label: label_of(&id, &action),
        id,
        action,
        requested_at: now,
        requested_by: requested_by.to_string(),
        mode,
    };
    if let Err(error) = write_request(data_directory, &request) {
        let _ = fs::remove_dir_all(&copy_folder);
        return Err(error);
    }
    Ok(request)
}

/// Ask for `program` (an id on the service's list) to be uninstalled with its windows
/// shown or relayed (agent side). The caller then asks for the permission. A request for the
/// same program that waits in the other mode makes way: the user's last choice counts. (One
/// waiting for strict mode's confirmations kept every later one out: the owner's Clip Studio
/// Paint, "지우기가 이미 차례를 기다리고 있습니다" with nothing going on.)
pub fn request_uninstall(
    data_directory: &Path,
    program: &str,
    mode: VisibleMode,
    requested_by: &str,
    now: DateTime<Utc>,
) -> Result<VisibleRequest, String> {
    let listed = crate::uninstall::listed_program(data_directory, program)?;
    let waiting: Vec<VisibleRequest> = pending(data_directory)
        .into_iter()
        .map(|(_, request)| request)
        .filter(|request| {
            matches!(&request.action, VisibleAction::Uninstall { program, .. }
                if program.eq_ignore_ascii_case(&listed.id))
        })
        .collect();
    if waiting.iter().any(|request| request.mode == mode) {
        return Err(match mode {
            VisibleMode::Relayed => {
                let going_on = crate::read_state(data_directory).going_on();
                if going_on.is_empty() {
                    format!(
                        "{} 대신 눌러 주며 지우기를 이미 요청했습니다. 지금 하고 있는 다른 \
                         설치·지우기는 없으니 곧 시작합니다",
                        listed.name
                    )
                } else {
                    format!(
                        "{} 대신 눌러 주며 지우기를 이미 요청했습니다. 지금 하는 작업({})이 끝나면 \
                         시작합니다",
                        listed.name,
                        going_on.join(", ")
                    )
                }
            }
            VisibleMode::Shown => format!(
                "{} 창을 보여 주고 지우기를 이미 요청했습니다. 엄격 모드에서는 \"예약된 \
                 업데이트\"의 확인 질문에 답해야 시작합니다. 바로 지우려면 \"대신 눌러 주며 \
                 지우기\"를 누르세요",
                listed.name
            ),
        });
    }
    // The uninstall without windows is stuck on it, or the user would not ask again: it makes
    // way for this one.
    if crate::read_state(data_directory).uninstalling.as_ref() == Some(&listed.name) {
        crate::stop::request(data_directory)?;
    }
    let id = new_id(now);
    let action = VisibleAction::Uninstall {
        program: listed.id,
        name: listed.name,
    };
    let request = VisibleRequest {
        label: label_of(&id, &action),
        id,
        action,
        requested_at: now,
        requested_by: requested_by.to_string(),
        mode,
    };
    write_request(data_directory, &request)?;
    for replaced in &waiting {
        cancel(data_directory, replaced);
    }
    Ok(request)
}

/// Take back a request that has not started (agent side): the user gave it up, chose another
/// way, or its permission could not even be asked for.
pub fn cancel(data_directory: &Path, request: &VisibleRequest) {
    let folder = data_directory.join(VISIBLE_FOLDER);
    let _ = fs::remove_file(folder.join(format!("{}.json", request.id)));
    let _ = fs::remove_dir_all(folder.join(&request.id));
}

/// The visible runs the service has not done yet, oldest first.
pub fn pending(data_directory: &Path) -> Vec<(PathBuf, VisibleRequest)> {
    let Ok(entries) = fs::read_dir(data_directory.join(VISIBLE_FOLDER)) else {
        return Vec::new();
    };
    let mut requests: Vec<(PathBuf, VisibleRequest)> = entries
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

/// How a visible run's program ended: its exit code (`None`: stopped or not started) and what
/// to tell the user.
pub type RunEnd = (Option<i32>, String);

/// Responsibility: Hand the service's pass ([`run_visible`]) what it needs from Windows and
/// from the settings, so the pass itself can be tested anywhere.
pub struct VisibleRunner<'a> {
    /// The labels in force now (`ai_focus.json`'s `visible_runs`).
    pub allowed: &'a dyn Fn() -> Vec<String>,
    /// The labels waiting in scheduled updates (strict mode's confirmations).
    pub reserved: &'a dyn Fn() -> Vec<String>,
    /// Take a label out of `visible_runs` (each permission is used once).
    pub forget: &'a dyn Fn(&str) -> Result<(), String>,
    /// The session of a logged-on user, while it is the one on the screen.
    pub session_of: &'a dyn Fn(&str) -> Option<u32>,
    /// The signature check of an installer copy.
    pub check: &'a dyn Fn(&Path) -> Result<SignatureCheck, String>,
    /// The Windows uninstall command of a program, by its id and name on the list.
    pub uninstall_command: &'a dyn Fn(&str, &str) -> Result<String, String>,
    /// Run a command line with its windows in a session: its exit code (`None`: stopped or
    /// not started) and what to tell the user (programs stopped, the time limit).
    pub run: &'a dyn Fn(u32, &str) -> RunEnd,
    /// Is the winget id still installed (checked after a visible uninstall)?
    pub still_installed: &'a dyn Fn(&str) -> Result<bool, String>,
    /// Take a removed program off the update list, if it is on it.
    pub leave_update_list: &'a dyn Fn(&str) -> Result<(), String>,
    /// Run a command line hidden, relaying its windows to the user (`relay`).
    pub relay: &'a dyn Fn(&VisibleRequest, &str) -> RunEnd,
}

/// One pass of the service: run the requests whose permission is in force (in their user's
/// session, when that user is on the screen), drop those no permission is in force or waiting
/// for, and take permissions whose request is gone out of `visible_runs`.
pub fn run_visible(data_directory: &Path, now: DateTime<Utc>, runner: &VisibleRunner) {
    let requests = pending(data_directory);
    let allowed = (runner.allowed)();
    // A permission whose request is gone (done, or never written) must not linger.
    for label in &allowed {
        if !requests.iter().any(|(_, request)| &request.label == label) {
            if let Err(error) = (runner.forget)(label) {
                tracing::warn!("could not take {label} out of visible_runs: {error}");
            }
        }
    }
    if requests.is_empty() {
        return;
    }
    let reserved = (runner.reserved)();
    for (path, request) in requests {
        // Taken back while an earlier one of this pass ran.
        if !path.exists() {
            continue;
        }
        let copy_folder = data_directory.join(VISIBLE_FOLDER).join(&request.id);
        let relayed = request.mode == VisibleMode::Relayed;
        if !relayed && !allowed.contains(&request.label) {
            if !reserved.contains(&request.label) && now - request.requested_at > NOT_ALLOWED_AFTER
            {
                let _ = fs::remove_file(&path);
                let _ = fs::remove_dir_all(&copy_folder);
                record(
                    data_directory,
                    &request,
                    VisibleOutcome::NotAllowed,
                    "엄격 모드의 확인을 받지 못해 실행하지 않았습니다(\"아니요\"로 거절했거나 \
                     예약을 취소했습니다)"
                        .into(),
                );
            }
            continue;
        }
        // Only on the screen of the user who asked: the windows need someone to answer them.
        // A relayed run shows nothing itself: the Focus app answers for it.
        let session = if relayed {
            0
        } else {
            match (runner.session_of)(&request.requested_by) {
                Some(session) => session,
                None => continue,
            }
        };
        let running = crate::stop::begin(data_directory);
        // Taken first, so a crash does not run it again and the permission is used once.
        let _ = fs::remove_file(&path);
        if !relayed {
            if let Err(error) = (runner.forget)(&request.label) {
                tracing::warn!(
                    "could not take {} out of visible_runs: {error}",
                    request.label
                );
            }
        }
        let run = |command: &str| {
            if relayed {
                (runner.relay)(&request, command)
            } else {
                (runner.run)(session, command)
            }
        };
        mark_running(data_directory, |state| {
            state.visible_running = Some(request.action.describe());
        });
        tracing::info!("visible run: {}", request.label);
        let (outcome, message) = match &request.action {
            VisibleAction::Install {
                file_name, kind, ..
            } => match installer::check_copy(&copy_folder, file_name, *kind, runner.check) {
                Err(reason) => (VisibleOutcome::Refused, reason),
                Ok(_) => {
                    let command = install_command(&copy_folder.join(file_name), *kind);
                    let (code, notes) = run(&command);
                    install_outcome(code, notes)
                }
            },
            VisibleAction::Uninstall { program, name } => {
                match crate::uninstall::refusal(program)
                    .map(Err)
                    .unwrap_or_else(|| (runner.uninstall_command)(program, name))
                {
                    Err(reason) => (VisibleOutcome::Refused, reason),
                    Ok(command) => {
                        let (_, notes) = run(&command);
                        // A stop is over with it: the check below is not stopped.
                        drop(running);
                        let checked = uninstall_outcome((runner.still_installed)(program), notes);
                        if checked.0 == VisibleOutcome::Done {
                            if let Err(error) = (runner.leave_update_list)(program) {
                                tracing::warn!(
                                    "could not take {program} off the update list: {error}"
                                );
                            }
                        }
                        checked
                    }
                }
            }
        };
        tracing::info!("visible run {}: {outcome:?} {message}", request.label);
        let _ = fs::remove_dir_all(&copy_folder);
        change_state(data_directory, |state| state.visible_running = None);
        record(data_directory, &request, outcome, message);
        // The list the user sees: read again by the Updates job's next pass.
        let _ = fs::write(
            data_directory.join(INSTALLED_REQUEST_FILE),
            Utc::now().to_rfc3339(),
        );
    }
}

fn record(
    data_directory: &Path,
    request: &VisibleRequest,
    outcome: VisibleOutcome,
    message: String,
) {
    let run = VisibleRun {
        action: request.action.clone(),
        requested_by: request.requested_by.clone(),
        requested_at: request.requested_at,
        finished_at: Utc::now(),
        outcome,
        message,
    };
    change_state(data_directory, |state| {
        state.visible_runs.push(run);
        let extra = state.visible_runs.len().saturating_sub(KEEP_RUNS);
        state.visible_runs.drain(..extra);
    });
}

/// The command line that runs `installer` with its windows: no silent arguments.
pub fn install_command(installer: &Path, kind: InstallerKind) -> String {
    match kind {
        InstallerKind::Msi => format!(
            "\"{}\" /i \"{}\"",
            system32().join("msiexec.exe").display(),
            installer.display()
        ),
        _ => format!("\"{}\"", installer.display()),
    }
}

fn system32() -> PathBuf {
    std::env::var("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Windows"))
        .join("System32")
}

/// How a visible install ended, by its exit code. The user saw the windows, so an InstallShield
/// "abort" is most likely their "cancel".
fn install_outcome(code: Option<i32>, notes: String) -> (VisibleOutcome, String) {
    let joined = |text: &str| format!("{text} {notes}").trim().to_string();
    match code {
        Some(0) => (VisibleOutcome::Done, notes),
        Some(3010) | Some(1641) => (VisibleOutcome::RestartNeeded, notes),
        Some(installer::INSTALLSHIELD_ABORTED) => (
            VisibleOutcome::Failed,
            joined("설치를 취소했거나, 설치 프로그램이 스스로 멈췄습니다."),
        ),
        // 1602: the user cancelled a Windows Installer package.
        Some(1602) => (VisibleOutcome::Failed, joined("설치를 취소했습니다.")),
        Some(code) => (
            VisibleOutcome::Failed,
            joined(&format!("설치 프로그램이 오류 {code}로 끝났습니다.")),
        ),
        None => (VisibleOutcome::Failed, notes),
    }
}

/// How a visible uninstall ended: by the list of installed programs, not by the exit code
/// (an uninstaller may end at once and leave a copy of itself doing the work).
fn uninstall_outcome(
    still_installed: Result<bool, String>,
    notes: String,
) -> (VisibleOutcome, String) {
    match still_installed {
        Ok(false) => (VisibleOutcome::Done, notes),
        Ok(true) => (
            VisibleOutcome::Failed,
            format!(
                "창은 닫혔지만 아직 설치되어 있습니다(지우기를 취소했거나 끝나지 않았습니다). {notes}"
            )
            .trim()
            .to_string(),
        ),
        // Not known: not said to be done, and it stays on the update list.
        Err(error) => (
            VisibleOutcome::Failed,
            format!("지워졌는지 확인하지 못했습니다({error}). 목록을 다시 읽어 보세요. {notes}")
                .trim()
                .to_string(),
        ),
    }
}

/// Responsibility: Hold one program of Windows' "installed programs" list (the registry's
/// Uninstall keys) as far as an uninstall needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct UninstallEntry {
    #[serde(rename = "DisplayName")]
    pub display_name: String,
    #[serde(rename = "UninstallString")]
    pub uninstall_string: String,
    /// 1 for a Windows Installer package (then `key` is its product code).
    #[serde(rename = "WindowsInstaller")]
    pub windows_installer: i64,
    /// The registry key's name.
    #[serde(rename = "Key")]
    pub key: String,
    #[serde(rename = "DisplayVersion")]
    pub version: String,
    #[serde(rename = "Publisher")]
    pub publisher: String,
    /// 1 for a part Windows' own settings do not show.
    #[serde(rename = "SystemComponent")]
    pub system_component: i64,
    /// The program this is an update of, if it is one.
    #[serde(rename = "ParentKeyName")]
    pub parent: String,
}

impl UninstallEntry {
    /// The id the list of installed programs gives it when winget does not know it.
    fn id(&self) -> String {
        format!("{}{}", crate::WINDOWS_ID_START, self.key)
    }

    pub(crate) fn has_id(&self, program: &str) -> bool {
        self.id().eq_ignore_ascii_case(program)
    }

    /// This app itself: never uninstalled from here.
    fn is_this_app(&self) -> bool {
        let name = self.display_name.to_lowercase();
        let command = self.uninstall_string.to_lowercase();
        name.contains("digital wellbeing")
            || name.contains("digitalwellbeing")
            || command.contains("digitalwellbeing")
            || command.contains("digital-wellbeing")
    }
}

/// Is `name` what winget's table shows for a program called `display_name`? winget shortens
/// long names with "…".
fn is_shown_as(display_name: &str, name: &str) -> bool {
    let (display_name, name) = (
        display_name.trim().to_lowercase(),
        name.trim().to_lowercase(),
    );
    match name.strip_suffix('…') {
        Some(start) => display_name.starts_with(start.trim_end()),
        None => display_name == name,
    }
}

/// The programs of Windows' list `entries` that "설치된 앱" shows and `listed` (winget's
/// programs) does not hold, by name. This app is left out.
pub fn programs_winget_misses(
    entries: &[UninstallEntry],
    listed: &[crate::InstalledProgram],
) -> Vec<crate::InstalledProgram> {
    let mut programs: Vec<crate::InstalledProgram> = Vec::new();
    for entry in entries {
        let removable = entry.windows_installer == 1 || !entry.uninstall_string.trim().is_empty();
        if !removable
            || entry.system_component == 1
            || !entry.parent.trim().is_empty()
            || entry.is_this_app()
            || listed
                .iter()
                .any(|program| is_shown_as(&entry.display_name, &program.name))
            // The same program under both registry views.
            || programs.iter().any(|program| entry.has_id(&program.id))
        {
            continue;
        }
        programs.push(crate::InstalledProgram {
            id: entry.id(),
            name: entry.display_name.trim().to_string(),
            version: entry.version.trim().to_string(),
            available: String::new(),
            publisher: entry.publisher.trim().to_string(),
        });
    }
    programs.sort_by_key(|program| program.name.to_lowercase());
    programs
}

/// The command that uninstalls `program`, listed as `name`, from Windows' list `entries`: found
/// by its registry key when winget does not know it, else by its name. winget shortens long
/// names with "…", so a shortened name matches by its start.
pub fn uninstall_command_for(
    program: &str,
    name: &str,
    entries: &[UninstallEntry],
) -> Result<String, String> {
    let name = name.trim();
    let by_key: Vec<UninstallEntry>;
    let entries = if crate::is_windows_id(program) {
        by_key = entries
            .iter()
            .filter(|entry| entry.has_id(program))
            .cloned()
            .collect();
        &by_key
    } else {
        entries
    };
    let shortened = name.strip_suffix('…').map(str::trim_end);
    let mut matches: Vec<&UninstallEntry> = entries
        .iter()
        .filter(|entry| entry.display_name.trim().eq_ignore_ascii_case(name))
        .collect();
    if matches.is_empty() {
        if let Some(start) = shortened {
            let start = start.to_lowercase();
            matches = entries
                .iter()
                .filter(|entry| entry.display_name.to_lowercase().starts_with(&start))
                .collect();
        }
    }
    // The same program under both registry views counts once.
    matches.dedup_by(|left, right| left.uninstall_string == right.uninstall_string);
    let entry = match matches.as_slice() {
        [] => {
            return Err(format!(
                "Windows의 설치된 프로그램 목록에서 \"{name}\"을(를) 찾지 못했습니다"
            ))
        }
        [entry] => *entry,
        _ => {
            return Err(format!(
                "Windows의 설치된 프로그램 목록에 \"{name}\"과(와) 맞는 프로그램이 여러 개 있습니다"
            ))
        }
    };
    if entry.is_this_app() {
        return Err("이 프로그램은 여기서 지울 수 없습니다".into());
    }
    let msiexec = system32().join("msiexec.exe");
    let product_code = |text: &str| {
        let start = text.find('{')?;
        let end = start + text[start..].find('}')?;
        Some(text[start..=end].to_string())
    };
    if entry.windows_installer == 1 {
        if let Some(code) = product_code(&entry.key) {
            return Ok(format!("\"{}\" /x {code}", msiexec.display()));
        }
    }
    let command = entry.uninstall_string.trim();
    if command.is_empty() {
        return Err(format!(
            "\"{name}\"에는 지우는 명령이 등록되어 있지 않습니다"
        ));
    }
    // "MsiExec.exe /I{…}" opens the repair window; /X removes.
    if command.to_lowercase().starts_with("msiexec") {
        if let Some(code) = product_code(command) {
            return Ok(format!("\"{}\" /x {code}", msiexec.display()));
        }
    }
    Ok(command.to_string())
}

/// Windows' list of installed programs for every account (the registry's Uninstall keys,
/// 64- and 32-bit), read with PowerShell.
#[cfg(windows)]
pub fn uninstall_entries() -> Result<Vec<UninstallEntry>, String> {
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
        $keys = 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*', \
                'HKLM:\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*'; \
        $entries = @(Get-ItemProperty -Path $keys -ErrorAction SilentlyContinue | \
            Where-Object { $_.DisplayName } | ForEach-Object { [pscustomobject]@{ \
            DisplayName = [string]$_.DisplayName; UninstallString = [string]$_.UninstallString; \
            WindowsInstaller = [int]$_.WindowsInstaller; Key = [string]$_.PSChildName; \
            DisplayVersion = [string]$_.DisplayVersion; Publisher = [string]$_.Publisher; \
            SystemComponent = [int]$_.SystemComponent; \
            ParentKeyName = [string]$_.ParentKeyName } }); \
        ConvertTo-Json -InputObject $entries -Compress";
    let (_, stdout, stderr) = crate::run_powershell(script, &[])
        .map_err(|error| format!("설치된 프로그램 목록을 읽지 못했습니다: {error}"))?;
    let text = String::from_utf8_lossy(&stdout);
    serde_json::from_str(text.trim().trim_start_matches('\u{feff}')).map_err(|error| {
        format!(
            "설치된 프로그램 목록을 읽지 못했습니다: {error} {}",
            String::from_utf8_lossy(&stderr).trim()
        )
    })
}

#[cfg(not(windows))]
pub fn uninstall_entries() -> Result<Vec<UninstallEntry>, String> {
    Err("설치된 프로그램 목록은 Windows에서만 읽을 수 있습니다".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_state;
    use crate::{InstalledList, InstalledProgram, INSTALLED_FILE};
    use std::cell::RefCell;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dw_visible_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn signed(_: &Path) -> Result<SignatureCheck, String> {
        Ok(SignatureCheck {
            status: "Valid".into(),
            signature_type: "Authenticode".into(),
            is_os_binary: false,
            subject: "CN=\"CELSYS,Inc.\", O=\"CELSYS,Inc.\", C=JP".into(),
        })
    }

    fn with_installed(data_directory: &Path) {
        let list = InstalledList {
            listed_at: Some(Utc::now()),
            programs: vec![InstalledProgram {
                id: "Celsys.ClipStudioPaint".into(),
                name: "CLIP STUDIO PAINT 5.1.5".into(),
                version: "5.1.5".into(),
                ..InstalledProgram::default()
            }],
            error: String::new(),
        };
        fs::write(
            data_directory.join(INSTALLED_FILE),
            serde_json::to_vec(&list).unwrap(),
        )
        .unwrap();
    }

    /// A runner whose permissions are `allowed` and `reserved`, on session 1 for "owner".
    struct Fake {
        allowed: RefCell<Vec<String>>,
        reserved: Vec<String>,
        ran: RefCell<Vec<(u32, String)>>,
        still_installed: bool,
    }

    impl Fake {
        fn new(allowed: Vec<String>, reserved: Vec<String>, still_installed: bool) -> Fake {
            Fake {
                allowed: RefCell::new(allowed),
                reserved,
                ran: RefCell::new(Vec::new()),
                still_installed,
            }
        }

        fn pass(&self, data_directory: &Path, now: DateTime<Utc>, exit_code: Option<i32>) {
            let runner = VisibleRunner {
                allowed: &|| self.allowed.borrow().clone(),
                reserved: &|| self.reserved.clone(),
                forget: &|label| {
                    self.allowed.borrow_mut().retain(|allowed| allowed != label);
                    Ok(())
                },
                session_of: &|user| (user == "owner").then_some(1),
                check: &signed,
                uninstall_command: &|program, name| {
                    uninstall_command_for(
                        program,
                        name,
                        &[UninstallEntry {
                            display_name: "CLIP STUDIO PAINT 5.1.5".into(),
                            uninstall_string: r#""C:\Program Files (x86)\InstallShield Installation Information\{4B0AD476}\setup.exe" -runfromtemp -l0x0411 -removeonly"#.into(),
                            windows_installer: 0,
                            key: "{4B0AD476}".into(),
                            ..UninstallEntry::default()
                        }],
                    )
                },
                run: &|session, command| {
                    self.ran.borrow_mut().push((session, command.to_string()));
                    (exit_code, String::new())
                },
                still_installed: &|_| Ok(self.still_installed),
                leave_update_list: &|_| Ok(()),
                relay: &|_, command| {
                    self.ran.borrow_mut().push((0, format!("relay {command}")));
                    (exit_code, String::new())
                },
            };
            run_visible(data_directory, now, &runner);
        }
    }

    #[test]
    fn a_visible_run_waits_for_its_permission_and_uses_it_once() {
        let data_directory = folder("permission");
        let source_folder = folder("permission_source");
        let source = source_folder.join("CSP_504w_setup.exe");
        fs::write(&source, b"setup").unwrap();
        let now = Utc::now();
        let request = request_install(
            &data_directory,
            &source,
            InstallerKind::InstallShield,
            VisibleMode::Shown,
            "owner",
            now,
            &signed,
        )
        .unwrap();
        assert!(request
            .label
            .starts_with("창을 보여 주고 설치: CSP_504w_setup.exe (서명: CELSYS,Inc.)"));
        assert!(request.label.ends_with(&format!("[{}]", request.id)));
        // Scheduled in strict mode: nothing runs yet, and the request waits however long.
        let waiting = Fake::new(Vec::new(), vec![request.label.clone()], false);
        waiting.pass(&data_directory, now + chrono::Duration::hours(7), Some(0));
        assert!(waiting.ran.borrow().is_empty());
        assert_eq!(pending(&data_directory).len(), 1);
        // Confirmed: it runs once, with its windows (no silent switch), in the owner's session.
        let allowed = Fake::new(vec![request.label.clone()], Vec::new(), false);
        allowed.pass(&data_directory, now + chrono::Duration::hours(7), Some(0));
        let ran = allowed.ran.borrow().clone();
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].0, 1);
        assert!(ran[0].1.ends_with("CSP_504w_setup.exe\""));
        assert!(!ran[0].1.contains("/s"));
        // The permission is used up and the copy is gone.
        assert!(allowed.allowed.borrow().is_empty());
        assert!(pending(&data_directory).is_empty());
        assert!(!data_directory
            .join(VISIBLE_FOLDER)
            .join(&request.id)
            .exists());
        let state = read_state(&data_directory);
        assert_eq!(state.visible_runs.len(), 1);
        assert_eq!(state.visible_runs[0].outcome, VisibleOutcome::Done);
        assert!(state.visible_running.is_none());
        allowed.pass(&data_directory, now + chrono::Duration::hours(8), Some(0));
        assert_eq!(allowed.ran.borrow().len(), 1);
        let _ = fs::remove_dir_all(&data_directory);
        let _ = fs::remove_dir_all(&source_folder);
    }

    #[test]
    fn a_refused_or_withdrawn_permission_drops_the_request() {
        let data_directory = folder("refused");
        with_installed(&data_directory);
        let now = Utc::now();
        let request = request_uninstall(
            &data_directory,
            "Celsys.ClipStudioPaint",
            VisibleMode::Shown,
            "owner",
            now,
        )
        .unwrap();
        let nobody = Fake::new(Vec::new(), Vec::new(), true);
        // Right after asking, the scheduled update may not be written yet: the request stays.
        nobody.pass(&data_directory, now + chrono::Duration::minutes(1), Some(0));
        assert_eq!(pending(&data_directory).len(), 1);
        nobody.pass(
            &data_directory,
            now + chrono::Duration::minutes(11),
            Some(0),
        );
        assert!(pending(&data_directory).is_empty());
        assert!(nobody.ran.borrow().is_empty());
        let state = read_state(&data_directory);
        assert_eq!(state.visible_runs[0].outcome, VisibleOutcome::NotAllowed);
        assert!(request.label.contains("지우기: CLIP STUDIO PAINT 5.1.5"));
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_visible_uninstall_runs_the_windows_command_and_checks_the_result() {
        let data_directory = folder("uninstall");
        with_installed(&data_directory);
        let now = Utc::now();
        let request = request_uninstall(
            &data_directory,
            "Celsys.ClipStudioPaint",
            VisibleMode::Shown,
            "owner",
            now,
        )
        .unwrap();
        // Nobody on the screen yet: it waits.
        let away = Fake::new(vec![request.label.clone()], Vec::new(), false);
        let runner_for_someone_else = VisibleRequest {
            requested_by: "someone".into(),
            ..request.clone()
        };
        fs::write(
            data_directory
                .join(VISIBLE_FOLDER)
                .join(format!("{}.json", request.id)),
            serde_json::to_vec(&runner_for_someone_else).unwrap(),
        )
        .unwrap();
        away.pass(&data_directory, now, Some(0));
        assert!(away.ran.borrow().is_empty());
        assert_eq!(pending(&data_directory).len(), 1);
        fs::write(
            data_directory
                .join(VISIBLE_FOLDER)
                .join(format!("{}.json", request.id)),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        // The window closed but the program is still there (the owner pressed "cancel").
        let cancelled = Fake::new(vec![request.label.clone()], Vec::new(), true);
        cancelled.pass(&data_directory, now, Some(0));
        let ran = cancelled.ran.borrow().clone();
        assert!(ran[0].1.contains("-removeonly"));
        let state = read_state(&data_directory);
        assert_eq!(state.visible_runs[0].outcome, VisibleOutcome::Failed);
        assert!(state.visible_runs[0]
            .message
            .contains("아직 설치되어 있습니다"));
        assert!(fs::read_dir(data_directory.join(VISIBLE_FOLDER))
            .unwrap()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_relayed_run_needs_no_permission_and_no_screen() {
        let data_directory = folder("relayed");
        with_installed(&data_directory);
        let now = Utc::now();
        let request = request_uninstall(
            &data_directory,
            "Celsys.ClipStudioPaint",
            VisibleMode::Relayed,
            "someone not on the screen",
            now,
        )
        .unwrap();
        // No permission in force, none scheduled, and its user is not on the screen.
        let fake = Fake::new(Vec::new(), Vec::new(), false);
        fake.pass(&data_directory, now, Some(0));
        let ran = fake.ran.borrow().clone();
        assert_eq!(ran.len(), 1);
        assert!(ran[0].1.starts_with("relay ") && ran[0].1.contains("-removeonly"));
        let state = read_state(&data_directory);
        assert_eq!(state.visible_runs[0].outcome, VisibleOutcome::Done);
        assert!(pending(&data_directory).is_empty());
        assert_eq!(request.mode, VisibleMode::Relayed);
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_relayed_uninstall_takes_the_place_of_one_waiting_for_strict_modes_confirmations() {
        let data_directory = folder("replaced");
        with_installed(&data_directory);
        let now = Utc::now();
        let asked = std::cell::Cell::new(0);
        let ask = |mode| {
            // Each a little later: the time is in the request's id.
            asked.set(asked.get() + 1);
            let at = now + chrono::Duration::milliseconds(asked.get());
            request_uninstall(&data_directory, "Celsys.ClipStudioPaint", mode, "owner", at)
        };
        let shown = ask(VisibleMode::Shown).unwrap();
        // It waits: scheduled, not in force. Nothing runs, however often the service looks.
        let strict = Fake::new(Vec::new(), vec![shown.label.clone()], true);
        strict.pass(&data_directory, now, Some(0));
        assert!(strict.ran.borrow().is_empty());
        let again = ask(VisibleMode::Shown).unwrap_err();
        assert!(again.contains("확인 질문"), "{again}");
        // The relayed one replaces it and runs at once.
        let relayed = ask(VisibleMode::Relayed).unwrap();
        let waiting = pending(&data_directory);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].1.id, relayed.id);
        // Asked again: told what it waits for, by name.
        let again = ask(VisibleMode::Relayed).unwrap_err();
        assert!(again.contains("다른 설치·지우기는 없으니"), "{again}");
        mark_running(&data_directory, |state| {
            state.uninstalling = Some("꿀뷰".into());
        });
        let again = ask(VisibleMode::Relayed).unwrap_err();
        assert!(
            again.contains("지금 하는 작업(창 없이 지우기: 꿀뷰)"),
            "{again}"
        );
        strict.pass(&data_directory, now, Some(0));
        assert_eq!(strict.ran.borrow().len(), 1);
        assert!(strict.ran.borrow()[0].1.starts_with("relay "));
        assert!(pending(&data_directory).is_empty());
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn a_permission_without_its_request_is_taken_back() {
        let data_directory = folder("orphan");
        let orphan = Fake::new(
            vec!["창을 보여 주고 설치: x [v1]".into()],
            Vec::new(),
            false,
        );
        orphan.pass(&data_directory, Utc::now(), Some(0));
        assert!(orphan.allowed.borrow().is_empty());
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[test]
    fn the_uninstall_command_comes_from_windows_list() {
        let entries = vec![
            UninstallEntry {
                display_name: "CLIP STUDIO PAINT 5.1.5".into(),
                uninstall_string: r#""C:\IS\setup.exe" -runfromtemp -removeonly"#.into(),
                windows_installer: 0,
                key: "{4B0AD476-DE95-4293-B437-BE2511DE74B6}".into(),
                ..UninstallEntry::default()
            },
            UninstallEntry {
                display_name: "7-Zip 24.08 (x64 edition)".into(),
                uninstall_string: "MsiExec.exe /I{23170F69-40C1-2702-2408-000001000000}".into(),
                windows_installer: 1,
                key: "{23170F69-40C1-2702-2408-000001000000}".into(),
                ..UninstallEntry::default()
            },
            UninstallEntry {
                display_name: "Some Old Tool".into(),
                uninstall_string: "MsiExec.exe /I{11111111-2222-3333-4444-555555555555}".into(),
                windows_installer: 0,
                key: "SomeOldTool".into(),
                ..UninstallEntry::default()
            },
        ];
        assert_eq!(
            uninstall_command_for("Some.Id", "clip studio paint 5.1.5", &entries).unwrap(),
            r#""C:\IS\setup.exe" -runfromtemp -removeonly"#
        );
        // A Windows Installer package is removed with /x and its product code, never /i.
        let msi = uninstall_command_for("Some.Id", "7-Zip 24.08 (x64 edition)", &entries).unwrap();
        assert!(msi.ends_with(r#"msiexec.exe" /x {23170F69-40C1-2702-2408-000001000000}"#));
        let old = uninstall_command_for("Some.Id", "Some Old Tool", &entries).unwrap();
        assert!(old.ends_with("/x {11111111-2222-3333-4444-555555555555}"));
        // winget's shortened name matches by its start.
        assert!(uninstall_command_for("Some.Id", "CLIP STUDIO PAI…", &entries).is_ok());
        assert!(uninstall_command_for("Some.Id", "Nothing", &entries)
            .unwrap_err()
            .contains("찾지 못했습니다"));
    }

    /// Windows' list on the owner's PC after Clip Studio Paint was gone: winget knows Git only.
    #[test]
    fn a_program_winget_does_not_know_is_listed_and_uninstalled_by_its_registry_key() {
        let entry = |key: &str, name: &str, command: &str| UninstallEntry {
            key: key.into(),
            display_name: name.into(),
            uninstall_string: command.into(),
            ..UninstallEntry::default()
        };
        let clip_studio = UninstallEntry {
            version: "5.1.5".into(),
            publisher: "CELSYS".into(),
            ..entry(
                "{C1}",
                "CLIP STUDIO 5.1.5",
                r#""C:\IS\{C1}\setup.exe" -removeonly"#,
            )
        };
        let ours = entry(
            "{6F3C}_is1",
            "Digital Wellbeing 0.1.0",
            r#""C:\Program Files\DigitalWellbeing\unins000.exe""#,
        );
        let entries = [
            entry("Git_is1", "Git", r"C:\Git\unins000.exe"),
            entry("Long", "A Very Long Program Name", r"C:\Long\uninstall.exe"),
            clip_studio.clone(),
            // The other registry view.
            clip_studio.clone(),
            ours.clone(),
            UninstallEntry {
                system_component: 1,
                ..entry("Part", "Hidden part", r"C:\Part\uninstall.exe")
            },
            UninstallEntry {
                parent: "Office".into(),
                ..entry("KB1", "Update for Office", r"C:\KB1\uninstall.exe")
            },
            entry("NoCommand", "Cannot be removed", ""),
        ];
        let known = ["Git", "A Very Long Pro…"].map(|name| InstalledProgram {
            id: "Some.Id".into(),
            name: name.into(),
            ..InstalledProgram::default()
        });
        let others = programs_winget_misses(&entries, &known);
        assert_eq!(others.len(), 1, "{others:?}");
        assert_eq!(others[0].id, "windows:{C1}");
        assert_eq!(others[0].publisher, "CELSYS");
        assert!(crate::is_windows_id(&others[0].id) && !crate::is_program_id(&others[0].id));

        let data_directory = folder("not_in_winget");
        let list = InstalledList {
            programs: others.clone(),
            ..InstalledList::default()
        };
        fs::write(
            data_directory.join(INSTALLED_FILE),
            serde_json::to_vec(&list).unwrap(),
        )
        .unwrap();
        // winget cannot do it; the relay can, with the command under that key.
        let now = Utc::now();
        assert!(
            crate::uninstall::request_uninstall(&data_directory, &others[0].id, "owner", now)
                .unwrap_err()
                .contains("대신 눌러 주며 지우기")
        );
        let request = request_uninstall(
            &data_directory,
            &others[0].id,
            VisibleMode::Relayed,
            "owner",
            now,
        )
        .unwrap();
        assert_eq!(request.action.describe(), "지우기: CLIP STUDIO 5.1.5");
        assert_eq!(
            uninstall_command_for(&others[0].id, &others[0].name, &entries).unwrap(),
            clip_studio.uninstall_string
        );
        // This app is refused by the service, whoever names it.
        for program in [ours.id().as_str(), "Some.Id"] {
            assert!(uninstall_command_for(program, &ours.display_name, &entries)
                .unwrap_err()
                .contains("여기서 지울 수 없습니다"));
        }
        let _ = fs::remove_dir_all(&data_directory);
    }

    #[cfg(windows)]
    #[test]
    fn windows_own_list_is_read() {
        let entries = uninstall_entries().unwrap();
        let programs = programs_winget_misses(&entries, &[]);
        println!("{} entries, {} programs", entries.len(), programs.len());
        for program in &programs {
            println!(
                "{} | {} | {} | {}",
                program.id, program.name, program.version, program.publisher
            );
        }
        assert!(!programs.is_empty());
        assert!(entries.iter().any(|entry| entry.has_id(&programs[0].id)));
    }

    #[test]
    fn a_visible_installer_runs_without_silent_switches() {
        let msi = install_command(Path::new(r"C:\data\v1\tool.msi"), InstallerKind::Msi);
        assert!(msi.ends_with(r#"msiexec.exe" /i "C:\data\v1\tool.msi""#));
        assert!(!msi.contains("/qn"));
        let exe = install_command(Path::new(r"C:\data\v1\setup.exe"), InstallerKind::Nsis);
        assert_eq!(exe, r#""C:\data\v1\setup.exe""#);
        assert_eq!(
            install_outcome(Some(installer::INSTALLSHIELD_ABORTED), String::new()).0,
            VisibleOutcome::Failed
        );
        assert_eq!(
            install_outcome(Some(3010), String::new()).0,
            VisibleOutcome::RestartNeeded
        );
    }
}
