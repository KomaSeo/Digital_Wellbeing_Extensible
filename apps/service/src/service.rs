//! Responsibility: Run as the Windows service and keep exactly one agent alive in every managed
//! user session.

use crate::spawn::{spawn_in_session, user_sessions, Child};
use machine::MachineConfig;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;
use tracing::{error, info, warn};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

pub const SERVICE_NAME: &str = app_identity::SERVICE_NAME;
/// The sync server's service (`sync-server-setup`), on the computer that is the server.
pub const SYNC_SERVICE_NAME: &str = "DigitalWellbeingSync";
/// How often sessions are re-scanned and dead agents restarted.
const TICK: Duration = Duration::from_secs(2);

define_windows_service!(ffi_service_main, service_main);
define_windows_service!(ffi_sync_service_main, sync_service_main);

/// Entry point when the SCM starts the sync server (`sync-service --port N`).
pub fn run_sync_dispatcher() -> anyhow::Result<()> {
    service_dispatcher::start(SYNC_SERVICE_NAME, ffi_sync_service_main)?;
    Ok(())
}

fn sync_service_main(_arguments: Vec<OsString>) {
    crate::init_logging("sync_server.log");
    let arguments: Vec<String> = std::env::args().collect();
    let port = arguments
        .iter()
        .position(|argument| argument == "--port")
        .and_then(|index| arguments.get(index + 1))
        .and_then(|port| port.parse().ok())
        .unwrap_or(crate::sync_commands::DEFAULT_PORT);
    if let Err(error) = run_sync_service(port) {
        error!("sync server failed: {error:#}");
    }
}

fn run_sync_service(port: u16) -> anyhow::Result<()> {
    let (stop_sender, stop_receiver) = mpsc::channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_sender.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SYNC_SERVICE_NAME, handler)?;
    let report = |state, accept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    status.set_service_status(report(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    ))?;
    info!("sync server running on port {port}");
    thread::spawn(move || crate::sync_commands::serve_forever(port));
    let _ = stop_receiver.recv();
    info!("sync server stopped");
    status.set_service_status(report(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    Ok(())
}

/// Entry point when the SCM starts us with `run`.
pub fn run_dispatcher() -> anyhow::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn service_main(_arguments: Vec<OsString>) {
    crate::init_logging("service.log");
    if let Err(error) = run_service() {
        error!("service failed: {error:#}");
    }
}

fn run_service() -> anyhow::Result<()> {
    let (stop_sender, stop_receiver) = mpsc::channel();
    // Only administrators may send Stop: the default service ACL gives
    // standard users query rights only.
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_sender.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE_NAME, handler)?;
    let report = |state, accept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    status.set_service_status(report(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    ))?;
    info!("service running");

    thread::spawn(|| care_loop(CareJob::TimeZone));
    thread::spawn(|| care_loop(CareJob::Updates));
    // Other devices' changes in, this device's out (only after `sync-join`).
    thread::spawn(|| crate::sync_commands::sync_loop(machine::data_dir()));
    thread::spawn(|| care_loop(CareJob::SelfUpdate));
    let mut supervisor = Supervisor::new(std::env::current_exe()?);
    loop {
        supervisor.tick();
        match stop_receiver.recv_timeout(TICK) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    supervisor.stop_all();
    info!("service stopped");
    status.set_service_status(report(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    Ok(())
}

/// Responsibility: Name the administrator jobs the service does for the user.
#[derive(Clone, Copy)]
enum CareJob {
    /// Put the time zone of the settings back when it changed.
    TimeZone,
    /// Run requested and daily program updates, and requested installers (each may take
    /// minutes).
    Updates,
    /// Check for an update of this program, or install it through the update guard, when the
    /// owner asked (`system_care::self_update`).
    SelfUpdate,
}

/// How often each care job looks again.
const CARE_INTERVAL: Duration = Duration::from_secs(5);

/// Do `job` forever (see `system_care`); the jobs run on their own threads so a long
/// update does not delay putting the time zone back.
fn care_loop(job: CareJob) {
    use system_care;
    let data_directory = machine::data_dir();
    let started = std::time::Instant::now();
    // The self-update's check after the service starts has been made (or was not due).
    let mut checked_since_start = false;
    if matches!(job, CareJob::Updates) {
        system_care::forget_interrupted(&data_directory, chrono::Utc::now());
    }
    loop {
        let config: ai_window_check::AiFocusConfig =
            std::fs::read_to_string(machine::ai_focus_path())
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
        match job {
            CareJob::TimeZone => {
                system_care::stop::watch(&data_directory);
                system_care::guard_time_zone(
                    &data_directory,
                    &config,
                    system_care::current_time_zone(),
                    &system_care::set_time_zone,
                );
            }
            CareJob::Updates => {
                let _busy = system_care::stop::Busy::start();
                system_care::list_installed_if_asked(
                    &data_directory,
                    &system_care::winget_installed,
                );
                system_care::run_updates(
                    &data_directory,
                    &config,
                    chrono::Local::now(),
                    &system_care::winget_upgrade,
                );
                system_care::installer::run_installs(
                    &data_directory,
                    &system_care::installer::check_signature,
                    &system_care::installer::run_installer,
                );
                // A program uninstalled comes off the update list too, or the daily update
                // would install it again for every account.
                let leave_update_list = |program: &str| {
                    let listed: Vec<serde_json::Value> = config
                        .updatable_programs
                        .iter()
                        .filter(|listed| listed.eq_ignore_ascii_case(program))
                        .map(|listed| serde_json::Value::String(listed.clone()))
                        .collect();
                    if listed.is_empty() {
                        return Ok(());
                    }
                    machine::settings::apply_now(
                        &data_directory,
                        "ai_focus",
                        &[machine::setting_edits::Edit::RemoveItems {
                            path: vec!["updatable_programs".into()],
                            items: listed,
                        }],
                    )
                };
                let still_installed = |program: &str| {
                    system_care::winget_installed(&data_directory).map(|installed| {
                        installed
                            .iter()
                            .any(|listed| listed.id.eq_ignore_ascii_case(program))
                    })
                };
                system_care::uninstall::run_uninstalls(
                    &data_directory,
                    &|program| {
                        config
                            .updatable_programs
                            .iter()
                            .any(|listed| listed.eq_ignore_ascii_case(program))
                    },
                    &system_care::uninstall::winget_uninstall,
                    &still_installed,
                    &leave_update_list,
                );
                run_visible_programs(&data_directory, &still_installed, &leave_update_list);
            }
            // An update stops the service, and an uninstall going on with it: it waits.
            CareJob::SelfUpdate if system_care::stop::busy() => {}
            CareJob::SelfUpdate => {
                use system_care::self_update;
                let since_start = started.elapsed();
                let update_state = self_update::read_state(&data_directory);
                // The sync server refused this PC: another PC runs a newer version.
                let behind = sync::client::SyncState::load(&data_directory)
                    .last_error
                    .as_deref()
                    .is_some_and(sync::protocol::refused_as_outdated);
                let due = self_update::automatic_due(
                    update_state.last_automatic,
                    since_start,
                    checked_since_start,
                    chrono::Local::now(),
                );
                let behind_due = self_update::behind_due(
                    behind,
                    update_state.last_behind,
                    since_start,
                    chrono::Utc::now(),
                );
                if (due || behind_due)
                    && self_update::request_automatic(&data_directory, chrono::Utc::now())
                {
                    if behind_due {
                        self_update::change_state(&data_directory, |state| {
                            state.last_behind = Some(chrono::Utc::now());
                        });
                        info!("self-update: another PC runs a newer version; updating now");
                    } else {
                        info!("automatic self-update check");
                    }
                }
                if since_start >= self_update::AFTER_START {
                    checked_since_start = true;
                }
                self_update::handle_request(
                    &data_directory,
                    &self_update::fetch_releases,
                    &|release| self_update::download_setup(&data_directory, release),
                    &crate::update_guard::start,
                )
            }
        }
        thread::sleep(CARE_INTERVAL);
    }
}

/// Installs and uninstalls with their windows on the user's screen, once their permission is in
/// force (`system_care::visible`). In strict mode, programs that open a way around the rules
/// are stopped as they appear inside the run.
fn run_visible_programs(
    data_directory: &std::path::Path,
    still_installed: &dyn Fn(&str) -> Result<bool, String>,
    leave_update_list: &dyn Fn(&str) -> Result<(), String>,
) {
    use system_care::visible;
    let field = || vec![visible::FIELD.to_string()];
    let strict = machine::settings::is_protected(data_directory);
    let refused: &[&str] = if strict {
        &visible::REFUSED_PROGRAMS
    } else {
        &[]
    };
    let runner = visible::VisibleRunner {
        allowed: &|| {
            std::fs::read_to_string(machine::ai_focus_path())
                .ok()
                .and_then(|raw| serde_json::from_str::<ai_window_check::AiFocusConfig>(&raw).ok())
                .map(|config| config.visible_runs.into_iter().collect())
                .unwrap_or_default()
        },
        reserved: &|| {
            machine::settings::scheduled_additions(data_directory, "ai_focus", &[visible::FIELD])
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        },
        forget: &|label| {
            machine::settings::apply_now(
                data_directory,
                "ai_focus",
                &[machine::setting_edits::Edit::RemoveItems {
                    path: field(),
                    items: vec![serde_json::Value::String(label.to_string())],
                }],
            )
        },
        session_of: &|user| {
            user_sessions()
                .into_iter()
                .find(|session| session.active && session.user.eq_ignore_ascii_case(user))
                .map(|session| session.id)
        },
        check: &system_care::installer::check_signature,
        uninstall_command: &|name| {
            visible::uninstall_command_for(name, &visible::uninstall_entries()?)
        },
        run: &|session, command| {
            crate::spawn::run_visible(session, command, visible::VISIBLE_TIME_LIMIT, refused)
        },
        still_installed,
        leave_update_list,
        relay: &|request, command| {
            system_care::relay_windows::run_relayed(data_directory, request, command)
        },
    };
    visible::run_visible(data_directory, chrono::Utc::now(), &runner);
}

/// Responsibility: Track the agent of each session: start missing ones, restart dead ones, stop
/// those whose session is no longer managed.
///
/// Session id -> running agent.
struct Supervisor {
    executable: PathBuf,
    agents: HashMap<u32, Child>,
}

impl Supervisor {
    fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            agents: HashMap::new(),
        }
    }

    fn tick(&mut self) {
        let config = MachineConfig::load();
        let wanted: Vec<_> = user_sessions()
            .into_iter()
            .filter(|session| config.manages(&session.user))
            .collect();

        // Drop agents whose session ended or is no longer managed.
        self.agents.retain(|id, child| {
            let keep = wanted.iter().any(|session| session.id == *id);
            if !keep && child.is_running() {
                info!("stopping agent for session {id}");
                child.kill();
            }
            keep
        });

        for session in &wanted {
            let alive = self.agents.get(&session.id).is_some_and(Child::is_running);
            if alive {
                continue;
            }
            // It ran and ended: say how, or a crash loop would look like a
            // stream of "started" lines only (the agent logs its own reason).
            if let Some(code) = self.agents.get(&session.id).and_then(Child::exit_code) {
                warn!(
                    "agent for {} (session {}) exited with code {code:#x}; see \
                     agent-session{}.log; starting it again",
                    session.user, session.id, session.id
                );
            }
            match spawn_in_session(session.id, &self.executable, "agent") {
                Ok(child) => {
                    info!(
                        "started agent pid {} for {} (session {})",
                        child.pid, session.user, session.id
                    );
                    self.agents.insert(session.id, child);
                }
                Err(error) => warn!("could not start agent for session {}: {error}", session.id),
            }
        }
    }

    fn stop_all(&mut self) {
        for (_, child) in self.agents.drain() {
            child.kill();
        }
    }
}
