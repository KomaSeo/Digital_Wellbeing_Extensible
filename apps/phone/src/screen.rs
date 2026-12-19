//! Responsibility: Stand in for the desktop on a phone: what app is in front, for the window
//! check ([`ai_window_check::platform::Desktop`]).
//!
//! The phone app's accessibility service will report the app in front (its package and the
//! screen's title) and take screenshots. Until it does, the phone sees nothing in front, so the
//! window check stays idle there, like a PC without a supported desktop.

use ai_window_check::platform::{Desktop, Foreground, Screenshot};

/// Responsibility: Answer the window check's questions about the phone's screen.
#[derive(Debug, Clone, Default)]
pub struct PhoneScreen;

impl PhoneScreen {
    /// The phone's screen (one per process).
    pub fn shared() -> Self {
        Self
    }
}

impl Desktop for PhoneScreen {
    fn foreground(&self) -> Option<Foreground> {
        None
    }

    fn screenshot(&self, _foreground: &Foreground) -> Option<Screenshot> {
        None
    }

    fn visible_processes(&self) -> Vec<String> {
        Vec::new()
    }

    fn close_active_tab(&self, _foreground: &Foreground) -> bool {
        false
    }
}
