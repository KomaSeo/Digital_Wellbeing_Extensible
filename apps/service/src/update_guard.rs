//! Responsibility: Install an update of this program without a moment in which the rules lapse.
//!
//! Installing stops the service (and with it every agent) for a few seconds. So the service
//! does not run the setup program itself: it copies its own program into the data folder and
//! starts that copy as the **update guard** (`self-update-guard <setup program>`), a process of
//! its own that the stopping service does not take down. The guard
//! 1. in strict mode only ([`system_care::self_update::covers_screen_while_installing`]), covers
//!    every screen of the managed users' sessions (`update_cover`) and closes nothing (the
//!    owner: "그래 화면만 덮도록 고쳐줘"). Only in a session that cannot be covered it closes every
//!    app every half second, but Windows' own programs and the always-allowed ones. Outside
//!    strict mode nothing is covered (the owner: "엄격 모드 아닐 때는 그냥 하고");
//! 2. runs the setup program silently (it keeps the owner's data), with this program's own
//!    windows closed too: the Focus app (where the update was asked for) and the MCP server
//!    Claude Desktop runs. The enforcer never closes them, and a program file in use makes
//!    the silent setup give up (exit code 5). The setup itself stops the service and its
//!    agents. It is told not to close other programs that hold our files open
//!    (`/NOCLOSEAPPLICATIONS`): an antivirus that is scanning them (McAfee on the owner's PC)
//!    cannot be closed, and the silent setup gave up on that alone, although a scan does not
//!    keep a file from being replaced. A failed setup is tried again twice, half a minute
//!    apart. The setup's log goes to `logs\setup.log` (the last try's);
//! 3. starts the service if the setup left it stopped, waits until the new agents run (they
//!    start the Focus app again), and only then uncovers the screens and records the outcome
//!    (`self_update.json`).
//!
//! See `system_care::self_update` for the request and the check.

use crate::update_cover::CoverKeeper;
use anyhow::Context;
use enforcer::{BlockEvent, BlockRule, Enforcer, ProcessSnapshot};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, warn};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// The longest the setup program may take.
const SETUP_TIME_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The longest the screens stay covered after the new service runs, while its agents start
/// and start the Focus app.
const AGENTS_START_TIME: Duration = Duration::from_secs(20);
/// How long the started Focus app gets to show itself before the screens are uncovered.
const FOCUS_APP_SHOW_TIME: Duration = Duration::from_secs(3);

/// The service's side: copy this program into the data folder and start it as the guard.
pub fn start(setup: &Path) -> Result<(), String> {
    let folder = machine::data_dir().join(system_care::self_update::WORK_FOLDER);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    // Under the service program's own name: the agents never judge or close a window of it
    // (`app_identity`), and the covering window is one.
    let guard = folder.join(crate::SERVICE_EXE);
    // The name of the guard's copy up to rc.155.
    let _ = std::fs::remove_file(folder.join("update-guard.exe"));
    let this_program = std::env::current_exe().map_err(|error| error.to_string())?;
    std::fs::copy(&this_program, &guard).map_err(|error| format!("copy the guard: {error}"))?;
    Command::new(&guard)
        .arg("self-update-guard")
        .arg(setup)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|error| format!("start the guard: {error}"))?;
    Ok(())
}

/// Responsibility: Close every app in the sessions that could not be covered while the update
/// installs.
struct GuardRule {
    settings: ai_window_check::AiFocusConfig,
}

impl BlockRule for GuardRule {
    fn id(&self) -> &str {
        "update_guard"
    }

    fn name(&self) -> &str {
        "update guard"
    }

    fn description(&self) -> &str {
        "While this program updates and the screen cannot be covered, every app but Windows' own \
         programs is closed."
    }

    fn evaluate(&self, processes: &[ProcessSnapshot]) -> Vec<BlockEvent> {
        processes
            .iter()
            .filter(|process| {
                !machine::lockdown::spared(process, |name| {
                    self.settings.is_always_allowed(name)
                        || machine::lockdown::is_claude_desktop(name)
                })
            })
            .map(|process| BlockEvent::new(process, "업데이트하는 동안 모든 앱을 닫는 중"))
            .collect()
    }

    fn keeps(&self, process: &ProcessSnapshot) -> bool {
        machine::lockdown::spared(process, |name| {
            self.settings.is_always_allowed(name) || machine::lockdown::is_claude_desktop(name)
        })
    }
}

/// The settings of the window check as saved (which programs are never closed).
pub fn saved_settings() -> ai_window_check::AiFocusConfig {
    std::fs::read_to_string(machine::ai_focus_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Responsibility: Keep the rules in force in strict mode while the service is down: cover the
/// screens, and close the programs of a session that cannot be covered.
struct StrictGuard {
    enforcer: Arc<Enforcer>,
    closing: std::thread::JoinHandle<()>,
    covering: std::thread::JoinHandle<()>,
    finished: Arc<AtomicBool>,
    /// The sessions the guard looks after.
    sessions: Arc<Mutex<HashSet<u32>>>,
}

impl StrictGuard {
    fn start() -> anyhow::Result<Self> {
        let uncovered = Arc::new(Mutex::new(HashSet::new()));
        let sessions = Arc::new(Mutex::new(HashSet::new()));
        let finished = Arc::new(AtomicBool::new(false));
        let mut keeper = CoverKeeper::new(Arc::clone(&uncovered))?;
        let (end, shared_sessions) = (Arc::clone(&finished), Arc::clone(&sessions));
        let covering = std::thread::spawn(move || {
            while !end.load(Ordering::SeqCst) {
                keeper.look();
                *shared_sessions.lock() = keeper.sessions();
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let enforcer = Arc::new(Enforcer::new(&app_identity::OWN_PROGRAMS));
        enforcer.set_process_filter(Arc::new(move |process_id| {
            machine::session::process_session_id(process_id)
                .is_some_and(|session| uncovered.lock().contains(&session))
        }));
        enforcer.register_rule(Arc::new(GuardRule {
            settings: saved_settings(),
        }));
        let closing = enforcer.start_background(Duration::from_millis(500));
        Ok(Self {
            enforcer,
            closing,
            covering,
            finished,
            sessions,
        })
    }

    /// The Focus app runs again in every session looked after (its agent started it), or it
    /// did not come in time.
    fn wait_for_the_focus_app(&self) {
        let deadline = Instant::now() + AGENTS_START_TIME;
        while Instant::now() < deadline {
            let shown = crate::focus_app::sessions_running(app_identity::FOCUS_EXE);
            if self.sessions.lock().is_subset(&shown) {
                std::thread::sleep(FOCUS_APP_SHOW_TIME);
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Uncover the screens and close nothing any more.
    fn finish(self) {
        self.finished.store(true, Ordering::SeqCst);
        let _ = self.covering.join();
        self.enforcer.stop();
        let _ = self.closing.join();
    }
}

/// `self-update-guard <setup program>` (run by the service, see the module comment).
pub fn run(arguments: &[String]) -> anyhow::Result<()> {
    let setup = PathBuf::from(
        arguments
            .first()
            .context("usage: self-update-guard <setup>")?,
    );
    let data_directory = machine::data_dir();
    let from = system_care::self_update::this_version().to_string();
    let started_at = chrono::Utc::now();
    // Strict mode only: covering the screens keeps the rules in force while the service is down.
    let strict = system_care::self_update::covers_screen_while_installing(&data_directory);
    info!(
        "update guard: {}; running {}",
        if strict {
            "strict mode, covering the screens"
        } else {
            "not in strict mode, nothing is covered"
        },
        setup.display()
    );
    let guard = strict.then(StrictGuard::start).transpose()?;

    let outcome = run_setup(&setup).and_then(|()| wait_for_the_new_service());
    if let Some(guard) = guard {
        guard.wait_for_the_focus_app();
        guard.finish();
    }
    let _ = std::fs::remove_file(&setup);

    let to = installed_version().unwrap_or_default();
    let (succeeded, message) = match &outcome {
        Ok(()) => (true, format!("{from}에서 {to}로 업데이트했습니다")),
        Err(error) => (false, format!("업데이트하지 못했습니다: {error:#}")),
    };
    info!("update guard: {message}");
    system_care::self_update::change_state(&data_directory, |state| {
        state.installing_since = None;
        if succeeded {
            state.available = None;
        }
        state.last_install = Some(system_care::self_update::InstallRun {
            started_at,
            finished_at: chrono::Utc::now(),
            from: from.clone(),
            to: to.clone(),
            succeeded,
            message: message.clone(),
        });
    });
    outcome
}

/// Run the setup program silently (a silent setup keeps the owner's data).
/// This program's own programs that run in the users' sessions and hold files the setup
/// replaces (the enforcer never closes them).
const OWN_USER_PROGRAMS: [&str; 3] = app_identity::USER_SESSION_PROGRAMS;

/// Close this program's own windows and servers in every session.
fn close_own_programs() {
    let mut command = Command::new("taskkill.exe");
    command.arg("/F");
    for program in OWN_USER_PROGRAMS {
        command.args(["/IM", program]);
    }
    // "Not found" is fine: nothing of ours was running.
    let _ = command.creation_flags(CREATE_NO_WINDOW).output();
}

/// How many times the setup program is run before the update counts as failed.
const SETUP_TRIES: u32 = 3;
/// The pause before the setup program is run again.
const SETUP_RETRY_PAUSE: Duration = Duration::from_secs(30);

fn run_setup(setup: &Path) -> anyhow::Result<()> {
    let mut try_number = 1;
    loop {
        match run_setup_once(setup) {
            Ok(()) => return Ok(()),
            Err(error) if try_number < SETUP_TRIES => {
                warn!("setup try {try_number} of {SETUP_TRIES} failed: {error:#}; trying again");
                // The service may be left stopped: start it again for the pause.
                let _ = start_service();
                std::thread::sleep(SETUP_RETRY_PAUSE);
                try_number += 1;
            }
            Err(error) => {
                // The service may be left stopped: start it again, the old version or the new.
                let _ = start_service();
                return Err(error.context(format!("{SETUP_TRIES}번 시도했습니다")));
            }
        }
    }
}

fn run_setup_once(setup: &Path) -> anyhow::Result<()> {
    close_own_programs();
    let log = machine::log_dir().join("setup.log");
    let mut child = Command::new(setup)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/SP-",
            "/NOCLOSEAPPLICATIONS",
        ])
        .arg(format!("/LOG={}", log.display()))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("start {}", setup.display()))?;
    let started = Instant::now();
    let mut closed_at = Instant::now();
    loop {
        // Opened again while the setup runs (the Focus app starts at logon): closed again.
        if closed_at.elapsed() > Duration::from_secs(2) {
            close_own_programs();
            closed_at = Instant::now();
        }
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            anyhow::bail!(
                "the setup program ended with {status} (its log: {})",
                log.display()
            );
        }
        if started.elapsed() > SETUP_TIME_LIMIT {
            let _ = child.kill();
            anyhow::bail!("the setup program took more than 15 minutes");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn start_service() -> anyhow::Result<()> {
    let output = Command::new("sc.exe")
        .args(["start", crate::service::SERVICE_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        warn!(
            "sc start: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    Ok(())
}

fn service_running() -> bool {
    Command::new("sc.exe")
        .args(["query", crate::service::SERVICE_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("RUNNING"))
}

/// The new service runs (started if the setup did not).
fn wait_for_the_new_service() -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !service_running() {
        if Instant::now() > deadline {
            anyhow::bail!("the service did not start after the update");
        }
        let _ = start_service();
        std::thread::sleep(Duration::from_secs(2));
    }
    Ok(())
}

/// The version of the program the setup put in place (`digital-wellbeing-service.exe
/// version`).
fn installed_version() -> Option<String> {
    let program = crate::install::install_dir().join(crate::SERVICE_EXE);
    let output = Command::new(program)
        .arg("version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!version.is_empty()).then_some(version)
}
