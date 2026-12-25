//! Responsibility: Stop the installer or uninstaller the service runs now, when the user asks
//! ("멈추기"), and say whether one runs.
//!
//! The service runs these one after the other on one thread, each for up to 30 minutes, so a
//! hung one kept everything behind it waiting (the owner's Clip Studio Paint: an uninstall
//! without windows waited for a click nobody could make, and the relayed one queued behind it).
//! The agent writes [`STOP_FILE`]; another of the service's threads sees it within seconds
//! ([`watch`]) and the waiting loops ask [`asked`].

//!
//! A stop belongs to the program running when it is asked: it is dropped when nothing runs, and
//! over when that program has ended ([`Running`]). Otherwise it would also stop what the
//! service runs next (in rc.150 it stopped reading the list of installed programs).

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const STOP_FILE: &str = "stop_program_request";

/// Responsibility: Know how many programs run now and whether the user asked to stop them.
struct StopSwitch {
    running: AtomicU32,
    asked: AtomicBool,
}

impl StopSwitch {
    const fn new() -> StopSwitch {
        StopSwitch {
            running: AtomicU32::new(0),
            asked: AtomicBool::new(false),
        }
    }

    fn begin(&'static self, data_directory: &Path) -> Running {
        let _ = fs::remove_file(data_directory.join(STOP_FILE));
        self.asked.store(false, Ordering::SeqCst);
        self.running.fetch_add(1, Ordering::SeqCst);
        Running { switch: self }
    }

    fn watch(&self, data_directory: &Path) {
        if fs::remove_file(data_directory.join(STOP_FILE)).is_err() {
            return;
        }
        if self.running.load(Ordering::SeqCst) == 0 {
            tracing::info!("asked to stop the running installer, but none runs");
            return;
        }
        tracing::info!("asked to stop the running installer");
        self.asked.store(true, Ordering::SeqCst);
    }

    fn asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }
}

static SWITCH: StopSwitch = StopSwitch::new();
/// Since when the program jobs are at work.
static BUSY_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// Every job has a limit well below this. Work that goes on longer is stuck, and must not keep
/// an update of this program (which restarts the service) away.
const STUCK_AFTER: Duration = Duration::from_secs(3 * 60 * 60);

/// Responsibility: Mark one program as running, from [`begin`] until it is dropped.
#[must_use]
pub struct Running {
    switch: &'static StopSwitch,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.switch.running.fetch_sub(1, Ordering::SeqCst);
        self.switch.asked.store(false, Ordering::SeqCst);
    }
}

/// Ask the service to stop what it runs now (agent side).
pub fn request(data_directory: &Path) -> Result<(), String> {
    fs::write(data_directory.join(STOP_FILE), "").map_err(|error| error.to_string())
}

/// Take a request in (one of the service's threads that never waits long).
pub fn watch(data_directory: &Path) {
    SWITCH.watch(data_directory);
}

/// A program starts: an earlier request was not meant for it. Keep the result while it runs.
pub fn begin(data_directory: &Path) -> Running {
    SWITCH.begin(data_directory)
}

/// Must the running program be stopped?
pub fn asked() -> bool {
    SWITCH.asked()
}

fn busy_since() -> MutexGuard<'static, Option<Instant>> {
    BUSY_SINCE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Responsibility: Say that the service's program jobs are at work, until dropped.
pub struct Busy;

impl Busy {
    pub fn start() -> Busy {
        *busy_since() = Some(Instant::now());
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *busy_since() = None;
    }
}

/// Does an installation, update or uninstall go on?
pub fn busy() -> bool {
    busy_since().is_some_and(|since| since.elapsed() < STUCK_AFTER)
}

/// Held by a test that runs a real program: a stop asked by one would stop the other's too (the
/// service runs one at a time).
#[cfg(all(test, windows))]
pub(crate) static ONE_REAL_PROGRAM: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_reaches_the_running_program_only() {
        // Its own switch: other tests run programs at the same time.
        static TEST: StopSwitch = StopSwitch::new();
        let folder = std::env::temp_dir().join(format!("dw_stop_{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        // Nothing runs: the request is dropped, also for what starts later.
        request(&folder).unwrap();
        TEST.watch(&folder);
        assert!(!TEST.asked());
        let running = TEST.begin(&folder);
        TEST.watch(&folder);
        assert!(!TEST.asked());
        request(&folder).unwrap();
        TEST.watch(&folder);
        assert!(TEST.asked());
        // Over with the program: reading the list afterwards is not stopped.
        drop(running);
        assert!(!TEST.asked());
        // A request not seen in time does not stop the next program.
        request(&folder).unwrap();
        let running = TEST.begin(&folder);
        TEST.watch(&folder);
        assert!(!TEST.asked());
        drop(running);
        assert!(!busy());
        let working = Busy::start();
        assert!(busy());
        drop(working);
        assert!(!busy());
        let _ = fs::remove_dir_all(&folder);
    }
}
