//! Responsibility: Stand in for the desktop on a phone ([`ai_window_check::platform::Desktop`]):
//! what the phone app's screen reader (`ScreenReader.kt`, an accessibility service) reports is
//! the app in front, screenshots come from it on request, and what the window check does
//! (closing a tab, a block) goes back to it as actions it polls for.
//!
//! The screen reader calls [`report`] when the app in front changes and [`poll`] every 0.7 s;
//! [`deliver_screenshot`] answers a screenshot the window check asked for.

use ai_window_check::platform::{Desktop, Foreground, Screenshot};
use serde_json::{json, Value};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long the window check waits for a screenshot before judging without one.
const SCREENSHOT_WAIT: Duration = Duration::from_secs(5);

/// Responsibility: Hold what the screen reader last reported about the app in front.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Front {
    /// The Android package, e.g. `com.android.chrome` (the window check's "process").
    pub package: String,
    /// The app's name as the phone shows it, e.g. "Chrome".
    pub label: String,
    /// The active window's title (often empty on Android).
    pub title: String,
    /// A browser's address bar text; empty for other apps.
    pub address: String,
    /// This app, the keyboard, the system's bars or the home screen: never judged.
    pub ignored: bool,
}

/// Responsibility: Hold the screen reader's state, the screenshot asked for and the actions it
/// has not taken yet.
#[derive(Default)]
struct ScreenState {
    /// The screen reader (accessibility service) is on.
    service: bool,
    front: Option<Front>,
    screenshot_wanted: bool,
    screenshot: Option<Screenshot>,
    /// The time a screenshot was delivered (also an empty one), to wake the waiting check.
    delivered: Option<Instant>,
    actions: Vec<&'static str>,
}

static STATE: Mutex<Option<ScreenState>> = Mutex::new(None);
static DELIVERED: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, Option<ScreenState>> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with_state<T>(change: impl FnOnce(&mut ScreenState) -> T) -> T {
    let mut guard = state();
    change(guard.get_or_insert_with(ScreenState::default))
}

/// Take the screen reader's report (JSON: `service`, and `package`, `label`, `title`,
/// `address`, `ignored` of the app in front). Answers `{}`.
pub fn report(report_text: &str) -> String {
    let report: Value = serde_json::from_str(report_text).unwrap_or_default();
    let text = |key: &str| report[key].as_str().unwrap_or_default().trim().to_string();
    with_state(|state| {
        state.service = report["service"].as_bool().unwrap_or(false);
        if !state.service {
            state.front = None;
        } else if !text("package").is_empty() {
            // An action meant for the app that was in front does not follow to the next one.
            if state.front.as_ref().map(|front| front.package.as_str()) != Some(&text("package")) {
                state.actions.clear();
            }
            state.front = Some(Front {
                package: text("package"),
                label: text("label"),
                title: text("title"),
                address: text("address"),
                ignored: report["ignored"].as_bool().unwrap_or(false),
            });
        }
    });
    "{}".into()
}

/// What the screen reader should do now: the actions waiting (`"block"`: press Home and show
/// why), whether to cover the screen with this app (`cover`), and whether the window check
/// waits for a screenshot.
pub fn poll() -> String {
    let cover = crate::cover_now();
    let blocked_now = crate::front_blocked_now();
    with_state(|state| {
        let mut actions: Vec<&str> = std::mem::take(&mut state.actions);
        if blocked_now && !actions.contains(&"block") {
            actions.push("block");
        }
        json!({
            "actions": actions,
            "cover": cover,
            "screenshot_wanted": state.screenshot_wanted,
        })
        .to_string()
    })
}

/// The screenshot asked for, as RGBA (`width` × `height`); empty when none could be taken.
pub fn deliver_screenshot(rgba: Vec<u8>, width: u32, height: u32) {
    with_state(|state| {
        state.screenshot_wanted = false;
        state.screenshot = (width > 0 && height > 0 && rgba.len() == (width * height * 4) as usize)
            .then_some(Screenshot {
                width,
                height,
                rgba,
            });
        state.delivered = Some(Instant::now());
    });
    DELIVERED.notify_all();
}

/// Ask the screen reader to press Home and show why (a blocked app or page).
pub fn block() {
    with_state(|state| {
        if !state.actions.contains(&"block") {
            state.actions.push("block");
        }
    });
}

/// The app in front as last reported (also an ignored one), when the screen reader is on.
pub fn front() -> Option<Front> {
    with_state(|state| state.front.clone().filter(|_| state.service))
}

/// Whether the screen reader (the app check) is on.
pub fn service_on() -> bool {
    with_state(|state| state.service)
}

/// Responsibility: Answer the window check's questions about the phone's screen.
#[derive(Debug, Clone, Default)]
pub struct PhoneScreen;

impl PhoneScreen {
    /// The phone's screen (one per process; the state is shared).
    pub fn shared() -> Self {
        Self
    }
}

impl Desktop for PhoneScreen {
    fn foreground(&self) -> Option<Foreground> {
        front()
            .filter(|front| !front.ignored)
            .map(|front| foreground_of(&front))
    }

    fn screenshot(&self, _foreground: &Foreground) -> Option<Screenshot> {
        let asked_at = Instant::now();
        let mut guard = state();
        let screen = guard.get_or_insert_with(ScreenState::default);
        if !screen.service {
            return None;
        }
        screen.screenshot_wanted = true;
        screen.screenshot = None;
        let (mut guard, _) = DELIVERED
            .wait_timeout_while(guard, SCREENSHOT_WAIT, |state| {
                state
                    .as_ref()
                    .is_some_and(|state| state.delivered.is_none_or(|at| at < asked_at))
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let screen = guard.get_or_insert_with(ScreenState::default);
        screen.screenshot_wanted = false;
        screen.screenshot.take()
    }

    fn visible_processes(&self) -> Vec<String> {
        self.foreground()
            .map(|front| vec![front.process_name])
            .unwrap_or_default()
    }

    /// A page to close (an off-task tab): Android has no "close this tab", so the phone goes
    /// to the home screen and shows why.
    fn close_active_tab(&self, _foreground: &Foreground) -> bool {
        block();
        true
    }
}

/// Android browsers, judged like the PC's browser of the same kind: the process name the PC
/// uses and the name it ends its window titles with (`browser_pages::TITLE_NAMES`). So a site
/// blocked or allowed on a PC is blocked or allowed on the phone too, and the site, search and
/// YouTube handling of the window check work as on a PC.
pub const ANDROID_BROWSERS: [(&str, &str, &str); 9] = [
    ("com.android.chrome", "chrome", "Google Chrome"),
    ("com.chrome.beta", "chrome", "Google Chrome"),
    // Samsung Internet is a Chromium browser too; the PC has no browser of its name.
    ("com.sec.android.app.sbrowser", "chrome", "Google Chrome"),
    ("org.mozilla.firefox", "firefox", "Mozilla Firefox"),
    ("com.microsoft.emmx", "msedge", "Microsoft Edge"),
    ("com.naver.whale", "whale", "Whale"),
    ("com.brave.browser", "brave", "Brave"),
    ("com.opera.browser", "opera", "Opera"),
    ("com.vivaldi.browser", "vivaldi", "Vivaldi"),
];

/// The process name and title the window check judges `front` by:
/// - a browser: the PC's name for it and "<page title> - Google Chrome" (the page's address
///   when its title is unknown);
/// - any other app: its package and "<app name> (Android phone app)", which stays the same
///   while the app is in front (the window check keys apps by their title's stability).
pub fn identity(front: &Front) -> (String, String) {
    if let Some((_, process, title_name)) = ANDROID_BROWSERS
        .iter()
        .find(|(package, _, _)| *package == front.package)
    {
        let page = if !front.title.is_empty() {
            front.title.clone()
        } else if !front.address.is_empty() {
            front.address.clone()
        } else {
            "New tab".to_string()
        };
        return (process.to_string(), format!("{page} - {title_name}"));
    }
    let name = if front.label.is_empty() {
        front.package.as_str()
    } else {
        front.label.as_str()
    };
    (front.package.clone(), format!("{name} (Android phone app)"))
}

/// The window check's view of the app in front.
fn foreground_of(front: &Front) -> Foreground {
    let (process_name, title) = identity(front);
    Foreground {
        window: window_id(&front.package),
        pid: 1,
        process_name,
        title,
    }
}

/// A stable number for a package (the window check keys windows by it).
fn window_id(package: &str) -> isize {
    package
        .bytes()
        .fold(1469598103934665603u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(1099511628211)
        })
        .wrapping_shr(2) as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn front_of_app(package: &str, label: &str, title: &str, address: &str) -> Front {
        Front {
            package: package.into(),
            label: label.into(),
            title: title.into(),
            address: address.into(),
            ignored: false,
        }
    }

    #[test]
    fn browsers_are_judged_like_the_pcs_and_apps_by_their_name() {
        let chrome = front_of_app(
            "com.android.chrome",
            "Chrome",
            "Funny cats - YouTube",
            "m.youtube.com/watch?v=1",
        );
        assert_eq!(
            identity(&chrome),
            (
                "chrome".to_string(),
                "Funny cats - YouTube - Google Chrome".to_string()
            )
        );
        // The site comes out as on a PC.
        assert_eq!(
            browser_pages::site_of(browser_pages::strip_browser_noise(&identity(&chrome).1)),
            "youtube"
        );
        let untitled = front_of_app("com.sec.android.app.sbrowser", "Internet", "", "naver.com");
        assert_eq!(identity(&untitled).1, "naver.com - Google Chrome");
        let youtube = front_of_app("com.google.android.youtube", "YouTube", "", "");
        assert_eq!(
            identity(&youtube),
            (
                "com.google.android.youtube".to_string(),
                "YouTube (Android phone app)".to_string()
            )
        );
        assert_eq!(window_id("a"), window_id("a"));
        assert_ne!(window_id("a"), window_id("b"));
    }

    #[test]
    fn a_report_shows_the_app_in_front_and_ignored_ones_are_not_judged() {
        report(
            r#"{"service":true,"package":"com.kakao.talk","label":"카카오톡","title":"","address":"","ignored":false}"#,
        );
        let seen = PhoneScreen::shared().foreground().unwrap();
        assert_eq!(seen.process_name, "com.kakao.talk");
        assert_eq!(seen.title, "카카오톡 (Android phone app)");
        report(
            r#"{"service":true,"package":"io.github.komaseo.digitalwellbeing","label":"Digital Wellbeing","ignored":true}"#,
        );
        assert!(PhoneScreen::shared().foreground().is_none());
        assert!(front().is_some_and(|front| front.ignored));
        // A screenshot asked for comes from the screen reader; none when it fails.
        let asking = std::thread::spawn(|| {
            PhoneScreen::shared().screenshot(&Foreground {
                window: 0,
                pid: 1,
                process_name: String::new(),
                title: String::new(),
            })
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while !with_state(|state| state.screenshot_wanted) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(poll().contains("\"screenshot_wanted\":true"));
        deliver_screenshot(vec![1, 2, 3, 4], 1, 1);
        let shot = asking.join().unwrap().unwrap();
        assert_eq!((shot.width, shot.height, shot.rgba.len()), (1, 1, 4));
        // A tab to close becomes a "block" action, taken once.
        assert!(PhoneScreen::shared().close_active_tab(&seen));
        assert!(poll().contains("\"block\""));
        assert!(!poll().contains("\"block\""));
        report(r#"{"service":false}"#);
        assert!(front().is_none());
        assert!(!service_on());
    }
}
