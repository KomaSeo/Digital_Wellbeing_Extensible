//! Responsibility: Stop the installer or uninstaller the service runs now, when the user asks
//! ("멈추기"), and say whether one runs.
//!
//! The service runs these one after the other on one thread, each for up to 30 minutes, so a
//! hung one kept everything behind it waiting (the owner's Clip Studio Paint: an uninstall
//! without windows waited for a click nobody could make, and the relayed one queued behind it).
//! The agent writes [`STOP_FILE`]; another of the service's threads sees it within seconds
//! ([`watch`]) and the waiting loops ask [`asked`].

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const STOP_FILE: &str = "stop_program_request";

static ASKED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Ask the service to stop what it runs now (agent side).
pub fn request(data_directory: &Path) -> Result<(), String> {
    fs::write(data_directory.join(STOP_FILE), "").map_err(|error| error.to_string())
}

/// Take a request in (service side, every few seconds, not on the thread that runs programs).
pub fn watch(data_directory: &Path) {
    if fs::remove_file(data_directory.join(STOP_FILE)).is_ok() {
        tracing::info!("asked to stop the running installer");
        ASKED.store(true, Ordering::SeqCst);
    }
}

/// The next program starts: a request made for the one before does not stop it.
pub fn begin(data_directory: &Path) {
    let _ = fs::remove_file(data_directory.join(STOP_FILE));
    ASKED.store(false, Ordering::SeqCst);
}

/// Was the program running now asked to stop?
pub fn asked() -> bool {
    ASKED.load(Ordering::SeqCst)
}

/// Responsibility: Mark that the service runs programs, for as long as it lives.
pub struct Busy;

impl Busy {
    pub fn start() -> Busy {
        BUSY.store(true, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Does the service run a program now? An update of this app waits then: it stops the service,
/// and the program with it.
pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_reaches_the_running_program_only() {
        let folder = std::env::temp_dir().join(format!("dw_stop_{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        begin(&folder);
        watch(&folder);
        assert!(!asked());
        request(&folder).unwrap();
        watch(&folder);
        assert!(asked());
        // The next program is not stopped, also when the request was not seen in time.
        request(&folder).unwrap();
        begin(&folder);
        watch(&folder);
        assert!(!asked());
        assert!(!busy());
        let running = Busy::start();
        assert!(busy());
        drop(running);
        assert!(!busy());
        let _ = fs::remove_dir_all(&folder);
    }
}
