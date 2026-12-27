//! Responsibility: Start this session's agent as the service's child (`digital-wellbeing-service
//! agent`): its log, its session and user, and the PC's desktop.
//!
//! The agent itself (rules, window check, planner, user API) is in the `agent_runtime` crate,
//! which the phone app runs too.

use machine::session::current_session_id;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tracing::info;

pub fn run() -> anyhow::Result<()> {
    let session = current_session_id();
    crate::init_logging(&format!("agent-session{session}.log"));
    info!(
        "agent starting in session {session} (version {}, user API port {})",
        env!("CARGO_PKG_VERSION"),
        agent_api::user_api::port_for_session(session)
    );
    // Nobody sees the agent's stderr: put a panic or a start-up error in its log.
    std::panic::set_hook(Box::new(|panic| {
        tracing::error!("agent panicked: {panic}");
    }));
    let user =
        machine::session::session_user(session).unwrap_or_else(|| format!("session{session}"));
    #[cfg(windows)]
    let start_focus_app: Arc<dyn Fn() + Send + Sync> = {
        let starter = crate::focus_app::FocusAppStarter::new(session);
        starter.start_after_logon();
        Arc::new(move || starter.start_if_missing())
    };
    // On Linux (development) the Focus app is started by hand.
    #[cfg(not(windows))]
    let start_focus_app: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let started = agent_runtime::start(agent_runtime::AgentSetup {
        session,
        user,
        desktop: ai_window_check::platform::native(),
        closes_programs: true,
        serves_tcp: true,
        // The service starts the agent again, with the new login's files.
        on_login_change: Box::new(|| {
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(500));
                info!("the login changed; starting again with its files");
                std::process::exit(0);
            });
        }),
        start_focus_app,
    });
    let running = match started {
        Ok(running) => running,
        Err(error) => {
            tracing::error!("agent stopped: {error:#}");
            return Err(error);
        }
    };
    match running.enforcer_thread {
        Some(enforcer_thread) => {
            enforcer_thread.join().ok();
        }
        None => loop {
            thread::park();
        },
    }
    Ok(())
}
