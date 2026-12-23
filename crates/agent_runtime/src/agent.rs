//! Responsibility: Start the rule engine (list rule, AI focus monitor, task planner, access
//! requests, temporary states) for one user session, and reload the admin's settings when they
//! change.
//!
//! On a PC the service starts the agent *inside* a user's session but with the service's
//! SYSTEM token (`digital-wellbeing-service agent`). Consequences:
//! - it sees that session's desktop (foreground window, screenshots, Ctrl+W);
//! - the user cannot end it (Task Manager: "Access is denied");
//! - it can terminate any process, so the enforcer is restricted to processes
//!   of its own session.
//!
//! It reads config from `%ProgramData%\DigitalWellbeing` and writes it only
//! for the Focus app's Settings tab and Claude Desktop (`settings_put`: at once
//! during setup; once protected, after three confirmations, see
//! `machine::settings`); every agent reloads changed files within a few seconds. The files it
//! writes are `planner_state.json` (task assignment, change requests),
//! `grants\<user>.json` (this user's access requests), `states\<user>.json` (this user's
//! temporary states, `ai_client::states`) and `blocks\<user>.json` (blocks in force, so logging
//! out and back in does not lift them).
//!
//! On a phone the app's native library starts the same agent in its own process
//! ([`AgentSetup`]): the phone's screen reader stands in for the desktop, no process is closed
//! (Android does not let an app close others), and the app calls the user API directly
//! instead of over TCP.

use agent_api::user_api::AgentApi;
use ai_client::claude::ClaudeClient;
use ai_client::connection::{self, Connection, KeyProblem};
use ai_client::states::{self as temporary_states, AiCall, StateBook};
use ai_client::usage::UsageRecorder;
use ai_client::JudgeError;
use ai_window_check::access_review::{purpose_state, AccessDecision};
use ai_window_check::grants::{GrantDuration, GrantEvent, GrantLogEntry, GrantState, GrantTarget};
use ai_window_check::platform::Desktop;
use ai_window_check::{
    claude_judge_provider, AiFocusStore, AiWindowCheckHandle, FocusMonitor, SavedBlocks,
};
use enforcer::Enforcer;
use list_based_rule::{FileListPersistence, ListBasedRuleHandle, ListStore};
use machine::lockdown::LockdownRule;
use machine::session::process_session_id;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use task_planner::{claude_advisor_provider, JsonStore, PlannerConfig, PlannerState, TaskPlanner};
use tracing::{info, warn};

const RELOAD_INTERVAL: Duration = Duration::from_secs(3);
/// How often the planner loop looks for a missing session or an assignment whose time is
/// up, and how long it waits after a failed AI call before trying again.
const PLANNER_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// How often the AI connection is checked while it works, and while it is broken.
const PROBE_WHILE_WORKING: Duration = Duration::from_secs(300);
const PROBE_WHILE_BROKEN: Duration = Duration::from_secs(30);

/// Responsibility: Say how to start an agent: for which session and user, on which desktop,
/// and which of the PC's parts to run.
pub struct AgentSetup {
    /// The Windows session (0 on a phone); names the TCP port of the user API.
    pub session: u32,
    /// The account of the session (Windows) or the phone's user name; picks the login's files.
    pub user: String,
    /// What the window check sees and does ([`ai_window_check::platform::native`] on a PC).
    pub desktop: Box<dyn Desktop>,
    /// Run the enforcer, which closes programs by the list rule and the window check's blocks
    /// (and, on Windows, the lockdown's): PCs only, since Android lets no app close another.
    pub closes_programs: bool,
    /// Serve the user API on its TCP port (the Focus app); a phone calls it directly.
    pub serves_tcp: bool,
    /// What to do when the login of the session changes: the PC agent ends (the service starts
    /// it again with the new login's files).
    pub on_login_change: Box<dyn Fn() + Send + Sync>,
}

/// Responsibility: Hold a started agent: its user API and the thread that keeps it running.
pub struct RunningAgent {
    pub api: Arc<AgentApi>,
    /// The enforcer's thread (PCs); `None` when no program is closed.
    pub enforcer_thread: Option<JoinHandle<()>>,
}

/// Start an agent with `setup` and return at once; its loops run in their own threads.
pub fn start(setup: AgentSetup) -> anyhow::Result<RunningAgent> {
    let AgentSetup {
        session,
        user,
        desktop,
        closes_programs,
        serves_tcp,
        on_login_change,
    } = setup;
    let list_store =
        ListStore::with_persistence(Arc::new(FileListPersistence::new(machine::policy_path())))?;
    let list_rule = ListBasedRuleHandle::new(list_store.clone());

    let ai_store = AiFocusStore::open_read_only(machine::ai_focus_path())?;
    // With sync logins, the files of the login this account used (the same on every PC);
    // after logging in or out the agent starts again to switch.
    machine::login::set_session_user(&user);
    machine::login::on_change(on_login_change);
    let profile = machine::login::profile_for(&machine::data_dir(), &user);
    let access_log = JsonStore::<GrantState>::open(machine::grants_path_for(&profile), true)?;
    // Every AI call of this agent reads the person's temporary states and may change them.
    let state_book = JsonStore::<StateBook>::open(machine::states_path_for(&profile), true)?;
    temporary_states::install(state_book.clone());
    follow_state_limit(&ai_store);
    follow_ended_states(&ai_store);
    states_from_old_grants(&access_log, &state_book, chrono::Utc::now());
    let blocks = JsonStore::<SavedBlocks>::open(machine::blocks_path_for(&profile), true)?;
    // Every Claude call of this agent (focus checks, planner, access reviews) is counted;
    // the daily budget adds up every user's file.
    let usage = Arc::new(UsageRecorder::new(
        JsonStore::open(machine::usage_path_for(&profile), true)?,
        Some(machine::usage_dir()),
    ));
    ai_client::usage::install(Arc::clone(&usage));
    // The planner is made after the monitor (it drives it); the lockdown asks it whether a
    // task is assigned.
    let planner_cell: Arc<OnceLock<Arc<TaskPlanner>>> = Arc::new(OnceLock::new());
    let lockdown_planner = Arc::clone(&planner_cell);
    let lockdown_now: Arc<dyn Fn() -> Option<machine::lockdown::Lockdown> + Send + Sync> =
        Arc::new(move || {
            agent_api::user_api::lockdown_now(
                lockdown_planner.get().map(|planner| planner.as_ref()),
            )
        });
    let monitor = Arc::new(
        FocusMonitor::new(ai_store.clone(), desktop, claude_judge_provider())
            .with_access_log(access_log)
            .with_block_store(blocks)
            .with_usage(Arc::clone(&usage))
            .with_lockdown({
                let lockdown_now = Arc::clone(&lockdown_now);
                Arc::new(move || lockdown_now().is_some_and(|lockdown| lockdown.browsers_allowed))
            }),
    );
    let window_check = AiWindowCheckHandle::new(Arc::clone(&monitor));

    let enforcer = closes_programs.then(|| Arc::new(Enforcer::new(&app_identity::OWN_PROGRAMS)));
    if let Some(enforcer) = &enforcer {
        enforcer.set_process_filter(Arc::new(move |process_id| {
            process_session_id(process_id) == Some(session)
        }));
        enforcer.register_rule(list_rule.rule());
        enforcer.register_rule(window_check.rule());
        // Protected settings and a broken AI connection: every app but the browsers (Claude pages
        // only, see the monitor) is closed until the key works again. The other locks close
        // nothing while the Focus app covers the screen, but a program kept in front of it.
        let front_monitor = Arc::clone(&monitor);
        enforcer.register_rule(Arc::new(LockdownRule::new(
            Arc::clone(&lockdown_now),
            ai_store.clone(),
            cfg!(windows),
            Arc::new(move || {
                front_monitor
                    .foreground_window()
                    .map(|front| (front.pid, front.process_name))
            }),
        )));
    }
    let probe_store = ai_store.clone();
    thread::spawn(move || connection_probe_loop(probe_store));

    let enforcer_thread = enforcer
        .as_ref()
        .map(|enforcer| enforcer.start_background(Duration::from_millis(800)));
    let _monitor = monitor.start_background();

    let planner_config = JsonStore::<PlannerConfig>::open(machine::planner_path(), false)?;
    let planner_state = JsonStore::<PlannerState>::open(machine::planner_state_path(), true)?;
    let planner = Arc::new(TaskPlanner::new(
        planner_config.clone(),
        planner_state,
        Arc::new(agent_api::focus_link::MonitorLink(Arc::clone(&monitor))),
        claude_advisor_provider(),
    ));

    let _ = planner_cell.set(Arc::clone(&planner));
    let auto_planner = Arc::clone(&planner);
    thread::spawn(move || planner_loop(auto_planner));

    let api = Arc::new(AgentApi {
        enforcer: enforcer.clone(),
        monitor: Arc::clone(&monitor),
        planner: Some(planner),
    });
    if serves_tcp {
        let served = Arc::clone(&api);
        thread::spawn(move || {
            if let Err(error) = agent_api::user_api::serve(served, session) {
                warn!("user api failed: {error}");
            }
        });
    }

    let access_log = monitor.access_log().clone();
    let reload_monitor = Arc::clone(&monitor);
    let login = (user.clone(), profile.clone());
    thread::spawn(move || {
        reload_loop(
            list_store,
            ai_store,
            planner_config,
            access_log,
            reload_monitor,
            login,
        )
    });

    Ok(RunningAgent {
        api,
        enforcer_thread,
    })
}

/// After logon the assignment there is goes on (no AI call). Nothing is ever picked here:
/// the user asks for their next task ("할 일 받기"), and until then every app is locked
/// (see `machine::lockdown`). When an assignment's time is up it stays until the user
/// reports whether it is finished.
fn planner_loop(planner: Arc<TaskPlanner>) {
    loop {
        if let Err(error) = planner.resume(chrono::Utc::now()) {
            warn!("planner: {error}");
        }
        // The temporary states that end with a task end when it does (a pause keeps it).
        let task = planner.status().assignment.map(|assignment| {
            temporary_states::task_key(assignment.todo_id.as_deref(), assignment.at)
        });
        temporary_states::follow_task(task);
        thread::sleep(PLANNER_CHECK_INTERVAL);
    }
}

/// Keep [`connection`] current even when no AI call happens: check the key and the model
/// (the Models API, free) every few minutes, at once when either changes, and every 30
/// seconds while the connection is broken or the API is out of reach (no network). An account without credit is checked with the
/// smallest message, since the Models API answers without credit.
fn connection_probe_loop(ai_store: AiFocusStore) {
    let mut last_checked: Option<(String, String)> = None;
    let mut next_check = Instant::now();
    loop {
        let config = ai_store.get();
        let key = config.resolve_api_key();
        let checked = (key.clone().unwrap_or_default(), config.model.clone());
        if last_checked.as_ref() != Some(&checked) || Instant::now() >= next_check {
            last_checked = Some(checked);
            match key {
                None => connection::report_error(&JudgeError::NoApiKey),
                Some(key) => {
                    // The model choice of the Settings tab: refreshed once a week.
                    machine::model_catalog::refresh_if_due(
                        &machine::data_dir(),
                        &key,
                        chrono::Utc::now(),
                    );
                    let client = ClaudeClient::new(key, config.model.clone());
                    let billing = matches!(
                        connection::current().0,
                        Connection::Broken {
                            problem: KeyProblem::Billing,
                            ..
                        }
                    );
                    let mut result = if billing {
                        client.ping()
                    } else {
                        client.check()
                    };
                    // The recheck model must exist too: every recheck would fail without it.
                    let recheck_model = config.recheck_model.trim();
                    if result.is_ok() && !recheck_model.is_empty() && recheck_model != config.model
                    {
                        result = ClaudeClient::new(
                            config.resolve_api_key().unwrap_or_default(),
                            recheck_model.to_string(),
                        )
                        .check();
                    }
                    if let Err(error) = result {
                        tracing::debug!("connection check: {error}");
                    }
                }
            }
            // Out of reach is checked as often as broken: the lock ends soon after it answers.
            let broken = matches!(connection::current().0, Connection::Broken { .. })
                || connection::unreachable().is_some();
            // Tests check every few seconds (DW_CONNECTION_CHECK_SECONDS); on Windows only an
            // administrator can set the service's environment.
            let test_interval = std::env::var("DW_CONNECTION_CHECK_SECONDS")
                .ok()
                .and_then(|seconds| seconds.parse().ok())
                .map(Duration::from_secs);
            next_check = Instant::now()
                + test_interval.unwrap_or(if broken {
                    PROBE_WHILE_BROKEN
                } else {
                    PROBE_WHILE_WORKING
                });
        }
        thread::sleep(RELOAD_INTERVAL);
    }
}

/// Hand the settings' limit on how long a temporary state may hold to the states module, and
/// cut the states in force to it when it was lowered.
/// End the temporary states ended in the Settings tab (`ended_states`), also while no task
/// runs (the window check ends them too, but only during a task).
fn follow_ended_states(ai_store: &AiFocusStore) {
    let ended = ai_store.get().ended_states;
    let now = chrono::Utc::now();
    let due = temporary_states::active(now)
        .iter()
        .any(|state| ended.contains(&state.id));
    if due {
        temporary_states::update(|book| {
            for id in &ended {
                book.end(id, None, "", now);
            }
        });
    }
}

fn follow_state_limit(ai_store: &AiFocusStore) {
    if temporary_states::set_max_minutes(ai_store.get().max_state_minutes) {
        let limit = temporary_states::max_minutes();
        info!("temporary states last at most {limit} minutes");
        temporary_states::update(|book| book.cap_lengths(limit));
    }
}

/// Before rc.132 an approved access request was a grant on the app or site, kept in the
/// access-request file; the grants still in force become temporary states once (at most a
/// day), and the file is written again without them.
fn states_from_old_grants(
    access_log: &JsonStore<GrantState>,
    state_book: &JsonStore<StateBook>,
    now: chrono::DateTime<chrono::Utc>,
) {
    let Some(path) = access_log.path() else {
        return;
    };
    let Some(old_grants) = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|file| {
            file.get("grants")
                .and_then(|grants| grants.as_array().cloned())
        })
        .filter(|grants| !grants.is_empty())
    else {
        return;
    };
    let mut migrated = Vec::new();
    for grant in &old_grants {
        let Ok(target) = serde_json::from_value::<GrantTarget>(grant["target"].clone()) else {
            continue;
        };
        let until = grant["until"]
            .as_str()
            .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok());
        let minutes = match until {
            // Once "until revoked": now a day at most.
            None => temporary_states::max_minutes(),
            Some(until) if until > now => u32::try_from(
                (until.with_timezone(&chrono::Utc) - now)
                    .num_minutes()
                    .max(1),
            )
            .unwrap_or(temporary_states::max_minutes()),
            Some(_) => continue,
        };
        let decision = AccessDecision {
            approved: true,
            minutes,
            reply: String::new(),
            window_check_rule: String::new(),
            state_description: String::new(),
        };
        let purpose = grant["purpose"].as_str().unwrap_or_default();
        let new_state = purpose_state(&target, purpose, &decision, minutes);
        match state_book.update(|book| book.add(&new_state, AiCall::AccessReview, minutes, now)) {
            // Logged like an approved request, so the state is tied to its app (an approved
            // app is not closed as another program's helper, `AiWindowCheck::keeps`).
            Ok(Some(state)) => migrated.push(GrantLogEntry {
                at: now,
                target,
                purpose: purpose.to_string(),
                event: GrantEvent::Requested {
                    duration: GrantDuration::AiDecides,
                    approved: true,
                    granted_minutes: Some(minutes),
                },
                message: "rc.131까지의 접근 허용을 임시 상태로 옮겼습니다.".to_string(),
                state_id: state.id,
            }),
            Ok(None) => {}
            Err(error) => warn!("could not keep an old grant as a temporary state: {error}"),
        }
    }
    // Written again without the old list (it is no longer read).
    match access_log.update(|access_requests| {
        for entry in migrated {
            access_requests.push_log(entry);
        }
    }) {
        Ok(()) => info!(
            "{} old access grants became temporary states",
            old_grants.len()
        ),
        Err(error) => warn!("could not rewrite the access-request file: {error}"),
    }
}

/// Pick up edits to the config files (made through any agent's `settings_put`).
fn reload_loop(
    list_store: ListStore,
    ai_store: AiFocusStore,
    planner_config: JsonStore<PlannerConfig>,
    access_log: JsonStore<GrantState>,
    monitor: Arc<FocusMonitor>,
    (windows_user, profile): (String, String),
) {
    let data_directory = machine::data_dir();
    let mut was_protected = machine::settings::is_protected(&data_directory);
    let policy_path = machine::policy_path();
    let ai_focus_path = machine::ai_focus_path();
    let planner_path = machine::planner_path();
    let mut seen = (
        modified(&policy_path),
        modified(&ai_focus_path),
        modified(&planner_path),
    );
    loop {
        thread::sleep(RELOAD_INTERVAL);
        // The share of questions compared across model sizes (planner, assistant and window
        // checks alike).
        ai_client::comparison::set_percent(ai_store.get().comparison_percent);
        // The protection was turned off (here, in another session, or by an administrator):
        // without it a block means nothing, so every block of this session is lifted.
        let protected = machine::settings::is_protected(&data_directory);
        if was_protected && !protected {
            monitor.lift_all_blocks();
            info!("settings protection turned off; every block lifted");
        }
        was_protected = protected;
        // Logged in or out outside this agent (the elevated `sync-login`, or the logins arriving
        // by sync): start again with the login's files.
        if machine::login::profile_for(&data_directory, &windows_user) != profile {
            machine::login::changed();
        }
        let now = (
            modified(&policy_path),
            modified(&ai_focus_path),
            modified(&planner_path),
        );
        // A change counts as seen only once its reload worked; a file that was
        // locked or half-written (e.g. saved in place by an editor) is retried.
        if now.0 != seen.0 {
            match list_store.reload() {
                Ok(()) => {
                    info!("reloaded {}", policy_path.display());
                    seen.0 = now.0;
                }
                Err(error) => warn!("reload {}: {error}; retrying", policy_path.display()),
            }
        }
        if now.1 != seen.1 {
            match ai_store.reload_keeping_session() {
                Ok(()) => {
                    info!("reloaded {}", ai_focus_path.display());
                    seen.1 = now.1;
                    follow_state_limit(&ai_store);
                    follow_ended_states(&ai_store);
                }
                Err(error) => warn!("reload {}: {error}; retrying", ai_focus_path.display()),
            }
        }
        // Access requests and temporary states another device made (taken in by sync); the
        // planner state and the blocks take theirs in on their own (`TaskPlanner::resume`,
        // `FocusMonitor::save_blocks`).
        if access_log.changed_on_disk() {
            match access_log.reload() {
                Ok(()) => info!("took in changed access requests"),
                Err(error) => warn!("reload access requests: {error}; retrying"),
            }
        }
        if temporary_states::reload_if_changed() {
            info!("took in changed temporary states");
        }
        if now.2 != seen.2 {
            match planner_config.reload() {
                Ok(()) => {
                    info!("reloaded {}", planner_path.display());
                    seen.2 = now.2;
                }
                Err(error) => warn!("reload {}: {error}; retrying", planner_path.display()),
            }
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_grants_in_force_become_states_tied_to_their_app() {
        let folder = std::env::temp_dir().join(format!("dw-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let now = chrono::Utc::now();
        let grants_path = folder.join("grants.json");
        std::fs::write(
            &grants_path,
            serde_json::json!({
                "grants": [
                    { "id": "g1", "target": { "kind": "app", "process": "spotify.exe" },
                      "purpose": "집중용 음악", "until": (now + chrono::Duration::minutes(30)).to_rfc3339(),
                      "granted_at": now.to_rfc3339(), "task": "thesis" },
                    { "id": "g2", "target": { "kind": "site", "keyword": "youtube" },
                      "purpose": "지난 강의", "until": (now - chrono::Duration::minutes(5)).to_rfc3339(),
                      "granted_at": now.to_rfc3339(), "task": "thesis" }
                ],
                "log": []
            })
            .to_string(),
        )
        .unwrap();
        let access_log = JsonStore::<GrantState>::open(grants_path.clone(), true).unwrap();
        let state_book = JsonStore::<StateBook>::open(folder.join("states.json"), true).unwrap();
        states_from_old_grants(&access_log, &state_book, now);
        let states = state_book.get().states;
        assert_eq!(states.len(), 1, "the expired grant is not kept");
        assert!(states[0].until <= now + chrono::Duration::minutes(30));
        let log = access_log.get().log;
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].state_id, states[0].id);
        // The old list is gone from the file, so the next start migrates nothing.
        let rewritten = std::fs::read_to_string(&grants_path).unwrap();
        assert!(!rewritten.contains("\"grants\""));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
