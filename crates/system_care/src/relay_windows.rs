//! Responsibility: Do a relay's Windows side (`relay`): run the program on a desktop of its
//! own that nobody sees, read its windows' standard controls, and press what the user picked.
//!
//! - **Its own desktop.** The service (SYSTEM, session 0) makes a desktop in its own window
//!   station and starts the program there, inside a job ([`crate::job::Job`]). Window
//!   messages only go between programs on the same desktop, so the whole relay runs on a
//!   thread of its own that moves onto that desktop first.
//! - **Reading.** Each standard control (labels, buttons, check boxes, radio buttons, text
//!   fields, drop-downs, lists, read-only texts) is read with the messages Windows passes
//!   between programs (`WM_GETTEXT`, `BM_GETCHECK`, `CB_GETLBTEXT`, ...), always with a time
//!   limit, so a hung program cannot hang the service.
//! - **File and folder choosers** (a window holding Windows' file list or folder tree) are
//!   reduced to their name field and their OK and Cancel buttons.
//! - **Pressing.** Texts are set with `WM_SETTEXT`, check states with `BM_SETCHECK`, and a
//!   click is the `WM_COMMAND` a real click sends to the button's window.
//! - A window without any readable control for [`BLANK_LIMIT`] is "unreadable" (a splash
//!   screen is allowed that long).
//! - Programs that open a way around the rules ([`crate::visible::REFUSED_PROGRAMS`]) are
//!   stopped as soon as they are seen: nobody could use them here anyway.

use crate::job::Job;
use crate::relay::{
    is_blocked_button, run_relay, RelayAnswer, RelayDriver, RelayItem, RelayLimits, RelayScreen,
};
use crate::visible::{RunEnd, VisibleRequest, REFUSED_PROGRAMS};
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, BOOL, GENERIC_ALL, HANDLE, HWND, LPARAM, RECT, WAIT_TIMEOUT, WPARAM,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, EnumDesktopWindows, GetProcessWindowStation,
    GetUserObjectInformationW, SetThreadDesktop, HDESK, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetDlgCtrlID, GetParent, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SendMessageTimeoutW, GWL_STYLE,
    SMTO_ABORTIFHUNG,
};

/// A window with nothing readable for this long is reported as unreadable.
const BLANK_LIMIT: Duration = Duration::from_secs(20);
/// The longest a single message to the program may take.
const MESSAGE_TIMEOUT_MILLISECONDS: u32 = 2000;

const WM_SETTEXT: u32 = 0x000C;
const WM_GETTEXT: u32 = 0x000D;
const WM_GETTEXTLENGTH: u32 = 0x000E;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BN_CLICKED: usize = 0;
const CB_GETCOUNT: u32 = 0x0146;
const CB_GETCURSEL: u32 = 0x0147;
const CB_GETLBTEXT: u32 = 0x0148;
const CB_GETLBTEXTLEN: u32 = 0x0149;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: usize = 1;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_GETTEXT: u32 = 0x0189;
const LB_GETTEXTLEN: u32 = 0x018A;
const LB_GETCOUNT: u32 = 0x018B;
const LBN_SELCHANGE: usize = 1;
const ES_PASSWORD: isize = 0x0020;
const ES_READONLY: isize = 0x0800;
const LBS_MULTIPLESEL: isize = 0x0008;
const LBS_EXTENDEDSEL: isize = 0x0800;
const IDOK: i32 = 1;
const IDCANCEL: i32 = 2;
/// Parts of Windows' file and folder choosers: a window holding one is a chooser.
const CHOOSER_PARTS: [&str; 4] = [
    "SHELLDLL_DefView",
    "DUIViewWndClassName",
    "DirectUIHWND",
    "SysTreeView32",
];
/// Buttons that cancel a window, for [`RelayDriver::cancel`].
const CANCEL_WORDS: [&str; 6] = ["취소", "cancel", "아니요", "no", "닫기", "close"];

/// Run `command_line` relayed (service side): on a desktop of its own, with the user answering
/// its windows through the Focus app. Its exit code and what to tell the user.
pub fn run_relayed(data_directory: &Path, request: &VisibleRequest, command_line: &str) -> RunEnd {
    let data_directory = data_directory.to_path_buf();
    let request = request.clone();
    let command_line = command_line.to_string();
    // A thread of its own: it moves onto the program's desktop, which a thread with windows
    // of its own could not.
    std::thread::spawn(move || relay_on_own_desktop(&data_directory, &request, &command_line))
        .join()
        .unwrap_or_else(|_| (None, "대신 눌러 주기가 오류로 멈췄습니다.".into()))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn relay_on_own_desktop(
    data_directory: &Path,
    request: &VisibleRequest,
    command_line: &str,
) -> RunEnd {
    let job = match Job::new() {
        Ok(job) => job,
        Err(error) => return (None, error),
    };
    let desktop_name = format!("dw-relay-{}", request.id);
    // SAFETY: every handle opened here is closed before returning; strings passed to Win32
    // are NUL-terminated and live through each call.
    unsafe {
        let desktop: HDESK = CreateDesktopW(
            wide(&desktop_name).as_ptr(),
            null(),
            null(),
            0,
            GENERIC_ALL,
            null(),
        );
        if desktop.is_null() {
            return (
                None,
                format!(
                    "보이지 않는 화면을 만들지 못했습니다: {}",
                    std::io::Error::last_os_error()
                ),
            );
        }
        let result = (|| {
            if SetThreadDesktop(desktop) == 0 {
                return (
                    None,
                    format!(
                        "보이지 않는 화면으로 옮기지 못했습니다: {}",
                        std::io::Error::last_os_error()
                    ),
                );
            }
            let station = station_name();
            let mut desktop_path = wide(&format!("{station}\\{desktop_name}"));
            let mut command = wide(command_line);
            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop_path.as_mut_ptr();
            let mut process_info: PROCESS_INFORMATION = zeroed();
            if CreateProcessW(
                null(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_SUSPENDED,
                null(),
                null(),
                &startup,
                &mut process_info,
            ) == 0
            {
                return (
                    None,
                    format!("실행하지 못했습니다: {}", std::io::Error::last_os_error()),
                );
            }
            if let Err(error) = job.assign(process_info.hProcess) {
                TerminateProcess(process_info.hProcess, 1);
                CloseHandle(process_info.hThread);
                CloseHandle(process_info.hProcess);
                return (None, error);
            }
            ResumeThread(process_info.hThread);
            CloseHandle(process_info.hThread);
            let mut driver = WindowsDriver {
                job: &job,
                desktop,
                process: process_info.hProcess,
                window: null_mut(),
                controls: Vec::new(),
                blank_since: None,
                stopped: Vec::new(),
            };
            let (code, mut message) = run_relay(
                data_directory,
                request,
                &mut driver,
                RelayLimits::default(),
                &Instant::now,
                &std::thread::sleep,
            );
            driver.stop_all();
            if !driver.stopped.is_empty() {
                message = format!(
                    "{message} 설치 프로그램 안에서 열린 {}을(를) 껐습니다.",
                    driver.stopped.join(", ")
                )
                .trim()
                .to_string();
            }
            CloseHandle(process_info.hProcess);
            (code, message)
        })();
        CloseDesktop(desktop);
        result
    }
}

/// The name of the service's window station (`Service-0x0-3e7$` for SYSTEM).
unsafe fn station_name() -> String {
    let mut buffer = [0u16; 256];
    let mut needed = 0u32;
    if GetUserObjectInformationW(
        GetProcessWindowStation() as HANDLE,
        UOI_NAME,
        buffer.as_mut_ptr().cast(),
        (buffer.len() * 2) as u32,
        &mut needed,
    ) == 0
    {
        return "WinSta0".into();
    }
    let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    String::from_utf16_lossy(&buffer[..length])
}

/// Responsibility: Remember which control each part of the last screen came from, and how to
/// work it.
#[derive(Clone, Copy)]
enum Control {
    /// A part with no control behind it (a line the relay added).
    None,
    Button(HWND),
    Check(HWND),
    Radio(HWND),
    Field(HWND),
    ComboBox(HWND),
    ListBox(HWND),
}

struct WindowsDriver<'a> {
    job: &'a Job,
    desktop: HDESK,
    process: HANDLE,
    /// The window last read.
    window: HWND,
    /// The control behind each part of the last screen.
    controls: Vec<Control>,
    /// A window with nothing readable, and since when.
    blank_since: Option<(HWND, Instant)>,
    /// Programs stopped because they were refused.
    stopped: Vec<String>,
}

/// Responsibility: Hold what was read from one control.
struct ReadControl {
    window: HWND,
    class: String,
    style: isize,
    text: String,
    rect: RECT,
    enabled: bool,
}

unsafe fn send(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<usize> {
    let mut result = 0usize;
    (SendMessageTimeoutW(
        window,
        message,
        wparam,
        lparam,
        SMTO_ABORTIFHUNG,
        MESSAGE_TIMEOUT_MILLISECONDS,
        &mut result,
    ) != 0)
        .then_some(result)
}

/// A window's text, read with time limits.
unsafe fn text_of(window: HWND) -> String {
    let length = send(window, WM_GETTEXTLENGTH, 0, 0)
        .unwrap_or(0)
        .min(65_536);
    if length == 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length + 1];
    let copied = send(
        window,
        WM_GETTEXT,
        buffer.len(),
        buffer.as_mut_ptr() as LPARAM,
    )
    .unwrap_or(0)
    .min(length);
    String::from_utf16_lossy(&buffer[..copied])
}

unsafe fn class_of(window: HWND) -> String {
    let mut buffer = [0u16; 128];
    let length = GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&buffer[..length])
}

/// The entries of a drop-down (`combo`) or a list, with the one chosen.
unsafe fn entries_of(window: HWND, combo: bool) -> (Vec<String>, Option<usize>) {
    let (count_message, length_message, text_message, selected_message) = if combo {
        (CB_GETCOUNT, CB_GETLBTEXTLEN, CB_GETLBTEXT, CB_GETCURSEL)
    } else {
        (LB_GETCOUNT, LB_GETTEXTLEN, LB_GETTEXT, LB_GETCURSEL)
    };
    let count = send(window, count_message, 0, 0).unwrap_or(0).min(200);
    let entries = (0..count)
        .map(|index| {
            let length = send(window, length_message, index, 0)
                .unwrap_or(0)
                .min(1024);
            let mut buffer = vec![0u16; length + 1];
            send(window, text_message, index, buffer.as_mut_ptr() as LPARAM);
            String::from_utf16_lossy(&buffer[..length])
        })
        .collect();
    let selected = send(window, selected_message, 0, 0)
        .map(|selected| selected as isize)
        .filter(|selected| *selected >= 0 && (*selected as usize) < count)
        .map(|selected| selected as usize);
    (entries, selected)
}

unsafe extern "system" fn collect_window(window: HWND, list: LPARAM) -> BOOL {
    let list = &mut *(list as *mut Vec<HWND>);
    list.push(window);
    1
}

impl WindowsDriver<'_> {
    /// The window to answer: the first visible, enabled top-level window of the run's
    /// programs on its desktop (a modal window disables its owner).
    unsafe fn front_window(&self) -> Option<HWND> {
        let mut windows: Vec<HWND> = Vec::new();
        EnumDesktopWindows(
            self.desktop,
            Some(collect_window),
            &mut windows as *mut Vec<HWND> as LPARAM,
        );
        let ours = self.job.process_ids();
        windows.into_iter().find(|window| {
            let mut process_id = 0u32;
            GetWindowThreadProcessId(*window, &mut process_id);
            let mut rect: RECT = zeroed();
            GetWindowRect(*window, &mut rect);
            ours.contains(&process_id)
                && IsWindowVisible(*window) != 0
                && IsWindowEnabled(*window) != 0
                && rect.right > rect.left
                && rect.bottom > rect.top
        })
    }

    /// Every visible control inside `window`, top to bottom, left to right.
    unsafe fn controls_of(window: HWND) -> Vec<ReadControl> {
        let mut children: Vec<HWND> = Vec::new();
        EnumChildWindows(
            window,
            Some(collect_window),
            &mut children as *mut Vec<HWND> as LPARAM,
        );
        let mut controls: Vec<ReadControl> = children
            .into_iter()
            .filter(|child| IsWindowVisible(*child) != 0)
            .map(|child| {
                let mut rect: RECT = zeroed();
                GetWindowRect(child, &mut rect);
                ReadControl {
                    window: child,
                    class: class_of(child),
                    style: GetWindowLongPtrW(child, GWL_STYLE),
                    text: String::new(),
                    rect,
                    enabled: IsWindowEnabled(child) != 0,
                }
            })
            .collect();
        // Rows a few pixels apart are one row.
        controls.sort_by_key(|control| (control.rect.top / 8, control.rect.left));
        for control in &mut controls {
            control.text = text_of(control.window);
        }
        controls
    }

    /// The parts of a normal window.
    unsafe fn read_window(&self, controls: &[ReadControl]) -> (Vec<RelayItem>, Vec<Control>) {
        let mut items = Vec::new();
        let mut kinds = Vec::new();
        for control in controls {
            let parent_class = class_of(GetParent(control.window));
            let text = control.text.trim().to_string();
            let (item, kind) = match control.class.as_str() {
                "Button" => match control.style & 0xF {
                    // Check boxes (2, 3), three-state boxes (5, 6).
                    2 | 3 | 5 | 6 => (
                        RelayItem::Check {
                            checked: send(control.window, BM_GETCHECK, 0, 0) == Some(1),
                            text,
                            enabled: control.enabled,
                        },
                        Control::Check(control.window),
                    ),
                    // Radio buttons (4, 9).
                    4 | 9 => (
                        RelayItem::Radio {
                            checked: send(control.window, BM_GETCHECK, 0, 0) == Some(1),
                            text,
                            enabled: control.enabled,
                        },
                        Control::Radio(control.window),
                    ),
                    // A group box: its title is a label.
                    7 if !text.is_empty() => (RelayItem::Text { text }, Control::None),
                    7 => continue,
                    _ => (
                        RelayItem::Button {
                            blocked: is_blocked_button(&text),
                            text,
                            enabled: control.enabled,
                        },
                        Control::Button(control.window),
                    ),
                },
                "Static" | "SysLink" if !text.is_empty() => {
                    (RelayItem::Text { text }, Control::None)
                }
                // The text part of a drop-down is read with the drop-down.
                "Edit" if parent_class == "ComboBox" => continue,
                "Edit" if control.style & ES_READONLY != 0 => {
                    if text.is_empty() {
                        continue;
                    }
                    (RelayItem::LongText { text }, Control::None)
                }
                "Edit" => (
                    RelayItem::Field {
                        password: control.style & ES_PASSWORD != 0,
                        text: if control.style & ES_PASSWORD != 0 {
                            String::new()
                        } else {
                            control.text.clone()
                        },
                        enabled: control.enabled,
                    },
                    Control::Field(control.window),
                ),
                class if class.to_lowercase().starts_with("richedit") && !text.is_empty() => {
                    (RelayItem::LongText { text }, Control::None)
                }
                "ComboBox" => {
                    let (options, selected) = entries_of(control.window, true);
                    (
                        RelayItem::Choice {
                            options,
                            selected,
                            enabled: control.enabled,
                        },
                        Control::ComboBox(control.window),
                    )
                }
                "ListBox" if control.style & (LBS_MULTIPLESEL | LBS_EXTENDEDSEL) == 0 => {
                    let (options, selected) = entries_of(control.window, false);
                    (
                        RelayItem::Choice {
                            options,
                            selected,
                            enabled: control.enabled,
                        },
                        Control::ListBox(control.window),
                    )
                }
                _ => continue,
            };
            items.push(item);
            kinds.push(kind);
        }
        (items, kinds)
    }

    /// The parts of a Windows file or folder chooser: a line saying what it is, its name field
    /// and its OK and Cancel buttons. Nothing else of it (its file list, its address bar) is
    /// copied.
    unsafe fn read_chooser(&self, controls: &[ReadControl]) -> (Vec<RelayItem>, Vec<Control>) {
        let mut items = vec![RelayItem::Text {
            text: "설치 프로그램이 파일이나 폴더를 고르라고 합니다. 경로를 적거나 \"고르기\"로 \
                   골라 주세요."
                .into(),
        }];
        let mut kinds = vec![Control::None];
        // The name field: inside the "file name" drop-down when there is one.
        let field = controls
            .iter()
            .filter(|control| control.class == "Edit" && control.enabled)
            .find(|control| {
                let parent = class_of(GetParent(control.window));
                parent == "ComboBox" || parent == "ComboBoxEx32"
            })
            .or_else(|| {
                controls
                    .iter()
                    .find(|control| control.class == "Edit" && control.enabled)
            });
        if let Some(field) = field {
            items.push(RelayItem::Field {
                text: field.text.clone(),
                password: false,
                enabled: true,
            });
            kinds.push(Control::Field(field.window));
        }
        for control in controls.iter().filter(|control| control.class == "Button") {
            let id = GetDlgCtrlID(control.window);
            if id == IDOK || id == IDCANCEL {
                items.push(RelayItem::Button {
                    text: control.text.trim().to_string(),
                    enabled: control.enabled,
                    blocked: false,
                });
                kinds.push(Control::Button(control.window));
            }
        }
        (items, kinds)
    }

    /// What a real click on `button` sends to its window.
    unsafe fn click(button: HWND, notification: usize) {
        let id = GetDlgCtrlID(button) as usize & 0xFFFF;
        PostMessageW(
            GetParent(button),
            WM_COMMAND,
            id | (notification << 16),
            button as LPARAM,
        );
    }
}

impl RelayDriver for WindowsDriver<'_> {
    fn screen(&mut self) -> Option<RelayScreen> {
        // SAFETY: window handles may vanish at any time; every call on them tolerates that.
        unsafe {
            let Some(window) = self.front_window() else {
                self.blank_since = None;
                return None;
            };
            let controls = Self::controls_of(window);
            let chooser = controls
                .iter()
                .any(|control| CHOOSER_PARTS.contains(&control.class.as_str()));
            let (items, kinds) = if chooser {
                self.read_chooser(&controls)
            } else {
                self.read_window(&controls)
            };
            self.window = window;
            self.controls = kinds;
            let readable = items
                .iter()
                .any(|item| !matches!(item, RelayItem::Text { .. } | RelayItem::LongText { .. }));
            if !readable {
                // A splash screen, or a window drawn by the program itself.
                let since = match self.blank_since {
                    Some((blank, since)) if blank == window => since,
                    _ => {
                        self.blank_since = Some((window, Instant::now()));
                        Instant::now()
                    }
                };
                if since.elapsed() < BLANK_LIMIT {
                    return None;
                }
                return Some(RelayScreen {
                    title: text_of(window),
                    unreadable: true,
                    ..RelayScreen::default()
                });
            }
            self.blank_since = None;
            Some(RelayScreen {
                title: text_of(window),
                items,
                path_prompt: chooser,
                unreadable: false,
            })
        }
    }

    fn answer(&mut self, screen: &RelayScreen, answer: &RelayAnswer) -> Result<(), String> {
        if screen.items.len() != self.controls.len() {
            return Err("창이 바뀌었습니다".into());
        }
        // SAFETY: as in `screen`; strings sent with WM_SETTEXT live through the call.
        unsafe {
            for (index, text) in &answer.fields {
                if let Some(Control::Field(field)) = self.controls.get(*index) {
                    let text = wide(text);
                    send(*field, WM_SETTEXT, 0, text.as_ptr() as LPARAM);
                }
            }
            for (index, checked) in &answer.checks {
                if let Some(Control::Check(check)) = self.controls.get(*index) {
                    if (send(*check, BM_GETCHECK, 0, 0) == Some(1)) != *checked {
                        send(*check, BM_SETCHECK, usize::from(*checked), 0);
                        Self::click(*check, BN_CLICKED);
                    }
                }
            }
            if let Some(chosen) = answer.radio {
                if let Some(Control::Radio(radio)) = self.controls.get(chosen) {
                    for control in &self.controls {
                        if let Control::Radio(other) = control {
                            if GetParent(*other) == GetParent(*radio) {
                                send(*other, BM_SETCHECK, usize::from(*other == *radio), 0);
                            }
                        }
                    }
                    Self::click(*radio, BN_CLICKED);
                }
            }
            for (index, choice) in &answer.choices {
                match self.controls.get(*index) {
                    Some(Control::ComboBox(combo)) => {
                        send(*combo, CB_SETCURSEL, *choice, 0);
                        Self::click(*combo, CBN_SELCHANGE);
                    }
                    Some(Control::ListBox(list)) => {
                        send(*list, LB_SETCURSEL, *choice, 0);
                        Self::click(*list, LBN_SELCHANGE);
                    }
                    _ => {}
                }
            }
            // Let the window take in the changes before the button.
            std::thread::sleep(Duration::from_millis(150));
            match self.controls.get(answer.button) {
                Some(Control::Button(button)) => {
                    Self::click(*button, BN_CLICKED);
                    Ok(())
                }
                _ => Err("누를 수 있는 단추가 아닙니다".into()),
            }
        }
    }

    fn cancel(&mut self) {
        // SAFETY: as in `screen`.
        unsafe {
            let button = self.controls.iter().find_map(|control| match control {
                Control::Button(button) => {
                    let text = text_of(*button).replace('&', "").to_lowercase();
                    CANCEL_WORDS
                        .iter()
                        .any(|word| text.trim().starts_with(word))
                        .then_some(*button)
                }
                _ => None,
            });
            match button {
                Some(button) => Self::click(button, BN_CLICKED),
                None if !self.window.is_null() => {
                    PostMessageW(self.window, WM_CLOSE, 0, 0);
                }
                None => {}
            }
        }
    }

    fn running(&mut self) -> bool {
        self.stopped
            .extend(self.job.stop_refused(&REFUSED_PROGRAMS));
        self.job.active_processes() > 0
    }

    fn main_exited(&mut self) -> bool {
        // SAFETY: the process handle is open until the relay ends.
        unsafe { WaitForSingleObject(self.process, 0) != WAIT_TIMEOUT }
    }

    fn stop_all(&mut self) {
        self.job.terminate();
    }

    fn exit_code(&mut self) -> Option<i32> {
        let mut code = 0u32;
        // SAFETY: as in `main_exited`.
        unsafe {
            (self.main_exited() && GetExitCodeProcess(self.process, &mut code) != 0)
                .then_some(code as i32)
        }
    }
}
