//! Responsibility: Start the Focus app in the agent's session, as the user logged on there.
//!
//! The Focus app starts at logon by itself (the Run key `install` writes), but nothing started
//! it again after an update had closed it, and at logon it may come late. A lock covers the
//! screen with the Focus app and closes no program, so the agent starts it
//! - once after the agent itself started (the PC was turned on, an update just finished), and
//! - whenever a lock needs it and it does not run (`machine::lockdown::LockdownRule`).
//!
//! Two of them never show: a second Focus app shows the first one's window and ends.

use crate::spawn::spawn_as_user;
use machine::session::process_session_id;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{ProcessesToUpdate, System};
use tracing::{info, warn};

/// The pause between two tries: a Focus app that ends at once is not started in a tight loop.
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(10);
/// The longest wait for the user's desktop after logon; then the Focus app starts without it.
const DESKTOP_WAIT: Duration = Duration::from_secs(60);
/// How long the Run key's own start gets once the desktop is there.
const RUN_KEY_TIME: Duration = Duration::from_secs(3);
/// A Focus app that has ended by then did not stay open; the log says so.
const SETTLE_TIME: Duration = Duration::from_secs(8);

/// The sessions in which the program `executable_name` (lower case) runs.
pub fn sessions_running(executable_name: &str) -> HashSet<u32> {
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    system
        .processes()
        .iter()
        .filter(|(_, process)| {
            process
                .name()
                .to_string_lossy()
                .eq_ignore_ascii_case(executable_name)
        })
        .filter_map(|(process_id, _)| process_session_id(process_id.as_u32()))
        .collect()
}

/// Responsibility: Start the Focus app of one session when it does not run, not too often.
pub struct FocusAppStarter {
    session: u32,
    agent_started: Instant,
    last_try: Mutex<Option<Instant>>,
}

impl FocusAppStarter {
    pub fn new(session: u32) -> Arc<Self> {
        Arc::new(Self {
            session,
            agent_started: Instant::now(),
            last_try: Mutex::new(None),
        })
    }

    /// Start it once the user's desktop is there, on a thread of its own.
    pub fn start_after_logon(self: &Arc<Self>) {
        let starter = Arc::clone(self);
        thread::spawn(move || {
            while !starter.desktop_is_ready() {
                thread::sleep(Duration::from_millis(500));
            }
            thread::sleep(RUN_KEY_TIME);
            starter.start_if_missing();
        });
    }

    /// The user's desktop (Explorer) runs, or it has not come for a long time.
    fn desktop_is_ready(&self) -> bool {
        self.agent_started.elapsed() >= DESKTOP_WAIT
            || sessions_running("explorer.exe").contains(&self.session)
    }

    /// Start the Focus app unless it runs, the desktop is not there yet, or the last try was
    /// a moment ago.
    pub fn start_if_missing(&self) {
        {
            let mut last_try = self.last_try.lock();
            if last_try.is_some_and(|at| at.elapsed() < TRY_AGAIN_AFTER) || !self.desktop_is_ready()
            {
                return;
            }
            *last_try = Some(Instant::now());
        }
        if sessions_running(app_identity::FOCUS_EXE).contains(&self.session) {
            return;
        }
        let program = crate::install::install_dir().join(app_identity::FOCUS_EXE);
        match spawn_as_user(self.session, &program, "") {
            Ok(child) => {
                info!("started the Focus app (pid {})", child.pid);
                thread::spawn(move || {
                    thread::sleep(SETTLE_TIME);
                    if let Some(code) = child.exit_code() {
                        warn!(
                            "the Focus app (pid {}) did not stay open (code {code})",
                            child.pid
                        );
                    }
                });
            }
            Err(error) => warn!("could not start the Focus app: {error}"),
        }
    }
}
