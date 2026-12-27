//! Responsibility: Cover every screen of one user's session while an update installs in strict
//! mode, instead of closing every program (the owner: "그래 화면만 덮도록 고쳐줘").
//!
//! Two sides:
//! - [`CoverKeeper`], in the update guard (session 0): keeps one covering process alive in every
//!   managed session and says in which sessions that did not work. The guard closes the programs
//!   there, so a missing cover is never a way around the rules.
//! - [`run`], the covering process itself (`update-cover <guard pid>`, the guard's own copy of
//!   this program, started as SYSTEM on the user's desktop, so the user cannot end it): a plain
//!   Win32 window over every monitor, put back on top and in front once a second. A program kept
//!   in front of it for a few seconds is closed alone, as when the Focus app covers the screen
//!   (`machine::lockdown::HeldInFront`). It ends with the guard.

use crate::spawn::{spawn_in_session, user_sessions, Child};
use anyhow::Context;
use enforcer::{BlockEvent, BlockRule, Enforcer, ProcessSnapshot};
use machine::lockdown::HeldInFront;
use machine::MachineConfig;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::mem::zeroed;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, InvalidateRect,
    SelectObject, SetBkColor, SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER,
    DT_NOPREFIX, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HDC, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetSystemMetrics, LoadCursorW,
    RegisterClassW, SetTimer, TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MSG,
    SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WM_CLOSE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE,
};

/// The first argument of the covering process.
pub const COMMAND: &str = "update-cover";
/// How often a session's cover may fail to start, or end, before the guard closes the programs
/// of that session instead.
const FAILURES_ALLOWED: u32 = 5;
/// How long a cover must live to count as working.
const SETTLED: Duration = Duration::from_secs(10);
/// How often the window is put back over the screen and in front.
const HOLD_EVERY_MILLISECONDS: u32 = 1000;

/// Responsibility: Hold the covering process of one session and count how often it failed.
#[derive(Default)]
struct SessionCover {
    child: Option<(Child, Instant)>,
    failures: u32,
}

/// Responsibility: Keep every managed session covered while the guard works; end the covers
/// when dropped.
pub struct CoverKeeper {
    executable: PathBuf,
    config: MachineConfig,
    covers: HashMap<u32, SessionCover>,
    /// The sessions that could not be covered, shared with the guard's rule.
    uncovered: Arc<Mutex<HashSet<u32>>>,
}

impl CoverKeeper {
    pub fn new(uncovered: Arc<Mutex<HashSet<u32>>>) -> anyhow::Result<Self> {
        Ok(Self {
            executable: std::env::current_exe()?,
            config: MachineConfig::load(),
            covers: HashMap::new(),
            uncovered,
        })
    }

    /// Start the covers that are missing (also of a user who has just logged on).
    pub fn look(&mut self) {
        let sessions: Vec<u32> = user_sessions()
            .into_iter()
            .filter(|session| self.config.manages(&session.user))
            .map(|session| session.id)
            .collect();
        self.covers.retain(|id, _| sessions.contains(id));
        for session in sessions {
            let cover = self.covers.entry(session).or_default();
            if let Some((child, started)) = &cover.child {
                if child.is_running() {
                    if started.elapsed() >= SETTLED && cover.failures > 0 {
                        cover.failures = 0;
                        self.uncovered.lock().remove(&session);
                    }
                    continue;
                }
                warn!(
                    "the cover of session {session} ended (code {:?})",
                    child.exit_code()
                );
                cover.child = None;
                cover.failures += 1;
            }
            let arguments = format!("{COMMAND} {}", std::process::id());
            match spawn_in_session(session, &self.executable, &arguments) {
                Ok(child) => {
                    info!("covering session {session} (pid {})", child.pid);
                    cover.child = Some((child, Instant::now()));
                }
                Err(error) => {
                    warn!("could not cover session {session}: {error}");
                    cover.failures += 1;
                }
            }
            if cover.failures >= FAILURES_ALLOWED && self.uncovered.lock().insert(session) {
                warn!("session {session} cannot be covered: closing its programs instead");
            }
        }
    }

    /// The sessions looked after now.
    pub fn sessions(&self) -> HashSet<u32> {
        self.covers.keys().copied().collect()
    }
}

impl Drop for CoverKeeper {
    fn drop(&mut self) {
        for (child, _) in self
            .covers
            .values()
            .filter_map(|cover| cover.child.as_ref())
        {
            child.kill();
        }
    }
}

/// Responsibility: Close the one program that stays in front of the covering window.
struct InFrontRule {
    settings: ai_window_check::AiFocusConfig,
    held_in_front: HeldInFront,
}

impl InFrontRule {
    fn kept(&self, name: &str) -> bool {
        self.settings.is_always_allowed(name) || machine::lockdown::is_claude_desktop(name)
    }
}

impl BlockRule for InFrontRule {
    fn id(&self) -> &str {
        "update_cover"
    }

    fn name(&self) -> &str {
        "update cover"
    }

    fn description(&self) -> &str {
        "While an update covers the screen, a program kept in front of it is closed."
    }

    fn evaluate(&self, processes: &[ProcessSnapshot]) -> Vec<BlockEvent> {
        self.held_in_front
            .to_close(processes, |name| self.kept(name))
            .map(|process| {
                BlockEvent::new(
                    process,
                    "업데이트하는 동안 덮은 화면을 가리고 앞에 있어서 닫음",
                )
            })
            .into_iter()
            .collect()
    }

    fn keeps(&self, process: &ProcessSnapshot) -> bool {
        machine::lockdown::spared(process, |name| self.kept(name))
    }
}

/// The desktop's answers, for the window procedure.
static DESKTOP: OnceLock<Box<dyn ai_window_check::platform::Desktop>> = OnceLock::new();
/// When the window came up, for the time it shows.
static SHOWN_AT: OnceLock<Instant> = OnceLock::new();

/// `update-cover <guard pid>`: cover the screens until the guard ends this process or ends
/// itself.
pub fn run(arguments: &[String]) -> anyhow::Result<()> {
    let guard: u32 = arguments
        .first()
        .and_then(|argument| argument.parse().ok())
        .context("usage: update-cover <guard pid>")?;
    end_with_the_guard(guard)?;
    let session = machine::session::current_session_id();
    let settings = crate::update_guard::saved_settings();
    let _ = DESKTOP.set(ai_window_check::platform::native());
    let _ = SHOWN_AT.set(Instant::now());

    let enforcer = Arc::new(Enforcer::new(&app_identity::OWN_PROGRAMS));
    enforcer.set_process_filter(Arc::new(move |process_id| {
        machine::session::process_session_id(process_id) == Some(session)
    }));
    enforcer.register_rule(Arc::new(InFrontRule {
        settings,
        held_in_front: HeldInFront::new(Arc::new(|| {
            DESKTOP
                .get()?
                .foreground()
                .map(|front| (front.pid, front.process_name))
        })),
    }));
    let _worker = enforcer.start_background(Duration::from_millis(800));
    // SAFETY: a plain Win32 window and message loop owned by this thread.
    unsafe { show_window() }
}

/// End this process as soon as the guard has ended, however that happened.
fn end_with_the_guard(guard: u32) -> anyhow::Result<()> {
    // SAFETY: the handle is only waited on, by the thread it moves to (as a plain number).
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, guard) } as usize;
    anyhow::ensure!(handle != 0, "the update guard (pid {guard}) does not run");
    std::thread::spawn(move || {
        unsafe { WaitForSingleObject(handle as _, INFINITE) };
        std::process::exit(0);
    });
    Ok(())
}

/// The window's background (dark) and its text, as Windows color numbers (0x00BBGGRR).
const BACKGROUND: u32 = 0x0028_221E;
const TITLE_COLOR: u32 = 0x00F5_F5F5;
const TEXT_COLOR: u32 = 0x00C8_C0B8;

unsafe fn show_window() -> anyhow::Result<()> {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let instance = GetModuleHandleW(null());
    let class = wide("DigitalWellbeingUpdateCover");
    let window_class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_procedure),
        hInstance: instance,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hbrBackground: CreateSolidBrush(BACKGROUND),
        lpszClassName: class.as_ptr(),
        ..zeroed()
    };
    RegisterClassW(&window_class);
    let title = wide("Digital Wellbeing 업데이트");
    let window_handle = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_VISIBLE,
        GetSystemMetrics(SM_XVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN),
        GetSystemMetrics(SM_CXVIRTUALSCREEN),
        GetSystemMetrics(SM_CYVIRTUALSCREEN),
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    anyhow::ensure!(
        !window_handle.is_null(),
        "the covering window could not be made: {}",
        std::io::Error::last_os_error()
    );
    info!("covering the screens");
    hold(window_handle);
    SetTimer(window_handle, 1, HOLD_EVERY_MILLISECONDS, None);
    let mut message: MSG = zeroed();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    Ok(())
}

/// Over the desktop and in front again, unless the Focus app is in front: the new agent has
/// started it, and it covers the screen itself when a lock asks for it.
unsafe fn hold(window_handle: HWND) {
    let focus_app_in_front = DESKTOP
        .get()
        .and_then(|desktop| desktop.foreground())
        .is_some_and(|front| {
            front
                .process_name
                .eq_ignore_ascii_case(app_identity::FOCUS_EXE)
        });
    if !focus_app_in_front {
        machine::covering_window::hold_over_desktop(window_handle);
    }
}

unsafe extern "system" fn window_procedure(
    window_handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_TIMER => {
            hold(window_handle);
            // Only the time changes: painted over the old text without clearing the window.
            InvalidateRect(window_handle, null(), 0);
            0
        }
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = zeroed();
            let device = BeginPaint(window_handle, &mut paint);
            draw(device);
            EndPaint(window_handle, &paint);
            0
        }
        // Alt+F4 does not uncover the screen.
        WM_CLOSE => 0,
        _ => DefWindowProcW(window_handle, message, wparam, lparam),
    }
}

/// How long the update has been going on, for the user.
fn time_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("시작한 지 {seconds}초")
    } else {
        format!("시작한 지 {}분 {}초", seconds / 60, seconds % 60)
    }
}

/// The text, in the middle of the main monitor (whose corner is the desktop's 0, 0).
unsafe fn draw(device: HDC) {
    let width = GetSystemMetrics(SM_CXSCREEN);
    let height = GetSystemMetrics(SM_CYSCREEN);
    let left = -GetSystemMetrics(SM_XVIRTUALSCREEN);
    let top = -GetSystemMetrics(SM_YVIRTUALSCREEN);
    let unit = height / 40;
    SetBkColor(device, BACKGROUND);
    let elapsed = SHOWN_AT.get().map_or(Duration::ZERO, Instant::elapsed);
    let lines = [
        (
            14,
            4,
            unit * 3 / 2,
            FW_SEMIBOLD,
            TITLE_COLOR,
            "Digital Wellbeing을 업데이트하고 있습니다".to_string(),
        ),
        (
            18,
            6,
            unit * 9 / 10,
            FW_NORMAL,
            TEXT_COLOR,
            "열려 있는 프로그램은 끄지 않았습니다. 엄격 모드라서 설치하는 동안 화면만 덮습니다.\n\
             보통 1분 안에 끝나고, 끝나면 이 화면은 저절로 사라집니다."
                .to_string(),
        ),
        (
            24,
            2,
            unit * 9 / 10,
            FW_NORMAL,
            TEXT_COLOR,
            format!("      {}      ", time_text(elapsed)),
        ),
    ];
    for (row, rows, size, weight, color, text) in lines {
        let face = wide("Malgun Gothic");
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        );
        let before = SelectObject(device, font);
        SetTextColor(device, color);
        let mut area = RECT {
            left: left + width / 10,
            top: top + unit * row,
            right: left + width - width / 10,
            bottom: top + unit * (row + rows),
        };
        let text = wide(&text);
        DrawTextW(
            device,
            text.as_ptr(),
            -1,
            &mut area,
            DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(device, before);
        DeleteObject(font);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
