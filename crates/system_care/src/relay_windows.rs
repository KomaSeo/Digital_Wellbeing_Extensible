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
//! - **File and folder choosers** (a window holding Windows' file list or folder tree, or
//!   the window a "변경…" button opened when it holds a path) are reduced to their path field
//!   and their OK and Cancel buttons. A folder tree without a field gets one here; the folder
//!   typed is chosen in the tree ([`choose_in_tree`]).
//! - **Pressing.** Texts are set with `WM_SETTEXT`, check states with `BM_SETCHECK`, and a
//!   click is the `WM_COMMAND` a real click sends to the button's window.
//! - A window without any readable control for [`BLANK_LIMIT`] is "unreadable" (a splash
//!   screen is allowed that long).
//! - Programs that open a way around the rules ([`crate::visible::REFUSED_PROGRAMS`]) are
//!   stopped as soon as they are seen: nobody could use them here anyway.

use crate::job::Job;
use crate::relay::{
    closes_chooser, is_blocked_button, opens_chooser, run_relay, turns_pages, valid_path,
    RelayAnswer, RelayDriver, RelayItem, RelayLimits, RelayScreen,
};
use crate::visible::{RunEnd, VisibleRequest, REFUSED_PROGRAMS};
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, BOOL, GENERIC_ALL, HANDLE, HWND, LPARAM, RECT, WAIT_TIMEOUT, WPARAM,
};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Memory::{VirtualAllocEx, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, EnumDesktopWindows, GetProcessWindowStation,
    GetUserObjectInformationW, SetThreadDesktop, HDESK, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, PROCESS_VM_OPERATION,
    PROCESS_VM_WRITE, STARTUPINFOW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetDlgCtrlID, GetParent, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, PostMessageW, SendMessageTimeoutW, GWL_STYLE, SMTO_ABORTIFHUNG,
    WS_CHILD, WS_VISIBLE,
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
/// `BFFM_SETSELECTIONW`: choose a folder in the tree of `SHBrowseForFolder`'s window.
const BFFM_SETSELECTIONW: u32 = 0x0400 + 103;
/// The part only `SHBrowseForFolder`'s window has.
const BROWSE_PART: &str = "SHBrowseForFolder";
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
    // Only the folder choosers need it: without it, everything else still works.
    let without_choosers = make_desktop_folders().err();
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
                chooser_from: None,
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
            if let Some(error) = &without_choosers {
                message = format!("{message} 폴더를 고르는 창이 열리지 않을 수 있습니다. {error}")
                    .trim()
                    .to_string();
            }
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

/// Give SYSTEM's profile the "Desktop" folder that Windows' folder choosers start from.
///
/// Windows does not make it, and without it `SHBrowseForFolder` ends at once without opening a
/// window, so an installer's "변경…" did nothing when the service ran it. A 32-bit program
/// sees another profile folder (in `SysWOW64`), so both get one.
fn make_desktop_folders() -> Result<(), String> {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    if !profile.to_lowercase().ends_with(r"\config\systemprofile") {
        // A user's session (a test): the user has a desktop.
        return Ok(());
    }
    let windows_folder = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    for system_folder in ["System32", "SysWOW64"] {
        let profile = Path::new(&windows_folder)
            .join(system_folder)
            .join(r"config\systemprofile");
        if !profile.is_dir() {
            continue;
        }
        let desktop = profile.join("Desktop");
        std::fs::create_dir_all(&desktop)
            .map_err(|error| format!("{} 폴더를 만들지 못했습니다: {error}", desktop.display()))?;
    }
    Ok(())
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
    /// The path of `SHBrowseForFolder`'s window, with its field when it has one.
    FolderTree {
        dialog: HWND,
        field: Option<HWND>,
    },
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
    /// The window whose "변경…" was pressed, until another question is answered: a window that
    /// opens next with a path in it is a chooser too (Windows Installer draws its own).
    chooser_from: Option<HWND>,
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

/// Does `window` show, as far as it and the windows it lies in say?
///
/// Not `IsWindowVisible`: that also asks the desktop itself, and the desktops of a service's
/// window station are never visible. There it calls every window hidden, so the relay found
/// nothing to answer when the service ran it (the owner's Clip Studio Paint), and everything
/// when a test ran it in a user's session.
unsafe fn is_shown(window: HWND) -> bool {
    let mut window = window;
    loop {
        let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
        if style & WS_VISIBLE == 0 {
            return false;
        }
        if style & WS_CHILD == 0 {
            return true;
        }
        window = GetParent(window);
        if window.is_null() {
            return true;
        }
    }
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

/// Choose the folder `path` in the tree of `SHBrowseForFolder`'s window `dialog`. The message
/// takes the address of a text in the program's own memory, so the text is put there first.
unsafe fn choose_in_tree(dialog: HWND, path: &str) -> Result<(), String> {
    let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    let mut process_id = 0u32;
    GetWindowThreadProcessId(dialog, &mut process_id);
    let process = OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_WRITE, 0, process_id);
    if process.is_null() {
        return Err(failed("설치 프로그램에 경로를 넘기지 못했습니다"));
    }
    let text = wide(path);
    let size = text.len() * size_of::<u16>();
    let place = VirtualAllocEx(
        process,
        null(),
        size,
        MEM_COMMIT | MEM_RESERVE,
        PAGE_READWRITE,
    );
    let written = !place.is_null()
        && WriteProcessMemory(process, place, text.as_ptr().cast(), size, null_mut()) != 0;
    // The text stays there (it is a few bytes, and gone with the program): the window may
    // look for the folder after the message returned.
    let result = if written && send(dialog, BFFM_SETSELECTIONW, 1, place as LPARAM).is_some() {
        Ok(())
    } else {
        Err(failed("설치 프로그램에 경로를 넘기지 못했습니다"))
    };
    CloseHandle(process);
    result
}

/// A text field the user can write in: a plain one, or a rich one that is not read-only.
fn writable(control: &ReadControl) -> bool {
    let class = control.class.to_lowercase();
    (class == "edit" || class.starts_with("richedit"))
        && control.enabled
        && control.style & ES_READONLY == 0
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
    /// Every top-level window on the run's desktop, front to back.
    unsafe fn top_windows(&self) -> Vec<HWND> {
        let mut windows: Vec<HWND> = Vec::new();
        EnumDesktopWindows(
            self.desktop,
            Some(collect_window),
            &mut windows as *mut Vec<HWND> as LPARAM,
        );
        windows
    }

    /// The window to answer: the first visible, enabled top-level window of the run's
    /// programs on its desktop (a modal window disables its owner).
    unsafe fn front_window(&self) -> Option<HWND> {
        let ours = self.job.process_ids();
        self.top_windows().into_iter().find(|window| {
            let mut process_id = 0u32;
            GetWindowThreadProcessId(*window, &mut process_id);
            let mut rect: RECT = zeroed();
            GetWindowRect(*window, &mut rect);
            ours.contains(&process_id)
                && is_shown(*window)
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
            .filter(|child| is_shown(*child))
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
                            opens_chooser: opens_chooser(&text),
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
                class if class.to_lowercase().starts_with("richedit") && writable(control) => (
                    RelayItem::Field {
                        text: control.text.clone(),
                        password: false,
                        enabled: true,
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
        // The path: a field that holds one, else the one inside the "file name" drop-down,
        // else any.
        let fields = || controls.iter().filter(|control| writable(control));
        let field = fields()
            .find(|control| valid_path(&control.text).is_ok())
            .or_else(|| {
                fields().find(|control| {
                    let parent = class_of(GetParent(control.window));
                    parent == "ComboBox" || parent == "ComboBoxEx32"
                })
            })
            .or_else(|| fields().next());
        // `SHBrowseForFolder`'s window, known by its part or as a tree without a field. Its
        // tree takes only folders that exist, also when it has a field.
        let has = |class: &str| {
            controls
                .iter()
                .any(|control| control.class.starts_with(class))
        };
        let tree = has(BROWSE_PART) || (field.is_none() && has("SysTreeView32"));
        let mut items = vec![RelayItem::Text {
            text: if tree {
                "설치 프로그램이 폴더를 고르라고 합니다. 이미 있는 폴더의 경로를 적거나 \
                 \"폴더 고르기\"로 골라 주세요. 다음 창에 그 폴더가 맞게 나오는지 꼭 확인하세요."
            } else {
                "설치 프로그램이 파일이나 폴더를 고르라고 합니다. 경로를 적거나 \"고르기\"로 \
                 골라 주세요."
            }
            .into(),
        }];
        let mut kinds = vec![Control::None];
        if tree || field.is_some() {
            items.push(RelayItem::Field {
                text: field.map(|field| field.text.clone()).unwrap_or_default(),
                password: false,
                enabled: true,
            });
            let field = field.map(|field| field.window);
            kinds.push(match (tree, field) {
                (false, Some(field)) => Control::Field(field),
                _ => Control::FolderTree {
                    dialog: self.window,
                    field,
                },
            });
        }
        let buttons = || controls.iter().filter(|control| control.class == "Button");
        let numbered = |control: &&ReadControl| {
            let id = GetDlgCtrlID(control.window);
            id == IDOK || id == IDCANCEL
        };
        let by_number = buttons().any(|control| numbered(&control));
        for control in buttons().filter(|control| {
            if by_number {
                numbered(control)
            } else {
                closes_chooser(&control.text)
            }
        }) {
            items.push(RelayItem::Button {
                text: control.text.trim().to_string(),
                // OK is off until a folder is chosen in the tree, which the answer does.
                enabled: control.enabled || tree,
                blocked: false,
                opens_chooser: false,
            });
            kinds.push(Control::Button(control.window));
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
            let has_part = controls
                .iter()
                .any(|control| CHOOSER_PARTS.contains(&control.class.as_str()));
            let is_page = controls
                .iter()
                .any(|control| control.class == "Button" && turns_pages(&control.text));
            let opened_by_change = self.chooser_from.is_some_and(|from| from != window)
                && controls
                    .iter()
                    .any(|control| writable(control) && valid_path(&control.text).is_ok());
            let chooser = !is_page && (has_part || opened_by_change);
            self.window = window;
            let (items, kinds) = if chooser {
                self.read_chooser(&controls)
            } else {
                self.read_window(&controls)
            };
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
                window: window as usize,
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
                let field = match self.controls.get(*index) {
                    Some(Control::Field(field)) => Some(*field),
                    Some(Control::FolderTree { dialog, field }) => {
                        // Giving up needs no folder.
                        let pressed = answer.button.and_then(|button| self.controls.get(button));
                        let cancels = matches!(pressed, Some(Control::Button(button))
                            if GetDlgCtrlID(*button) == IDCANCEL);
                        if cancels {
                            continue;
                        }
                        if !Path::new(text.trim()).is_dir() {
                            return Err(format!(
                                "\"{}\" 폴더가 없습니다. 이미 있는 폴더를 적어 주세요.",
                                text.trim()
                            ));
                        }
                        choose_in_tree(*dialog, text.trim())?;
                        *field
                    }
                    _ => None,
                };
                if let Some(field) = field {
                    let text = wide(text);
                    send(field, WM_SETTEXT, 0, text.as_ptr() as LPARAM);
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
            let Some(pressed) = answer.button else {
                return Ok(());
            };
            match self.controls.get(pressed) {
                Some(Control::Button(button)) => {
                    // The tree turns OK on once it has the folder.
                    let since = Instant::now();
                    while IsWindowEnabled(*button) == 0 {
                        if since.elapsed() > Duration::from_secs(5) {
                            return Err("설치 프로그램의 폴더 창이 그 폴더를 고르지 못했습니다. \
                                        숨겨진 폴더가 아닌 다른 폴더를 적어 주세요."
                                .into());
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let opens = screen.button_text(pressed).is_some_and(opens_chooser);
                    self.chooser_from = (opens && !screen.path_prompt).then_some(self.window);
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

    fn stop_asked(&mut self) -> bool {
        crate::stop::asked()
    }

    fn around(&mut self) -> String {
        // SAFETY: as in `screen`.
        let windows: Vec<String> = unsafe {
            let ours = self.job.process_ids();
            self.top_windows()
                .into_iter()
                .filter_map(|window| {
                    let mut process_id = 0u32;
                    GetWindowThreadProcessId(window, &mut process_id);
                    let mut rect: RECT = zeroed();
                    GetWindowRect(window, &mut rect);
                    let title = text_of(window);
                    let shown = is_shown(window);
                    (shown || !title.trim().is_empty()).then(|| {
                        format!(
                            "\"{}\" [{}] {}x{}{}{}{}",
                            title.trim(),
                            class_of(window),
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                            if shown { "" } else { " 숨음" },
                            if IsWindowEnabled(window) != 0 {
                                ""
                            } else {
                                " 막힘"
                            },
                            if ours.contains(&process_id) {
                                ""
                            } else {
                                " 다른 프로그램"
                            },
                        )
                    })
                })
                .take(8)
                .collect()
        };
        format!(
            "답할 창을 찾지 못하고 있습니다. 돌고 있는 프로그램: {}. 창: {}.",
            self.job.names().join(", "),
            if windows.is_empty() {
                "없음".to_string()
            } else {
                windows.join(", ")
            }
        )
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

/// A small installer with Windows' real windows, relayed for real.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::{read_state, send_answer, RelayPhase};
    use crate::visible::{VisibleAction, VisibleMode};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_EDITBOX, BIF_NEWDIALOGSTYLE,
        BIF_RETURNONLYFSDIRS, BROWSEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetDesktopWindow,
        GetDlgItem, GetMessageW, IsWindowVisible, MessageBoxW, PostQuitMessage, RegisterClassW,
        SetWindowTextW, TranslateMessage, MB_OK, MSG, WM_DESTROY, WNDCLASSW, WS_CHILD,
        WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    /// Which window the small installer's "변경" opens, and where it writes the folder it ends
    /// with (it is this test program, started again).
    const OPENS: &str = "DW_TEST_INSTALLER_OPENS";
    const RESULT: &str = "DW_TEST_INSTALLER_RESULT";
    const START_PATH: &str = r"C:\Program Files\Small";
    const PATH_ID: i32 = 10;
    const CHANGE_ID: i32 = 11;
    const NEXT_ID: i32 = 12;
    const OWN_PATH_ID: i32 = 20;

    unsafe fn child(parent: HWND, class: &str, text: &str, id: i32, top: i32) {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE,
            10,
            top,
            360,
            24,
            parent,
            id as isize as _,
            GetModuleHandleW(null()),
            null(),
        );
    }

    /// The folder the user picks in the window `opens` names.
    unsafe fn pick(owner: HWND, opens: &str) -> Option<String> {
        let mut path = [0u16; 1024];
        let text = |path: &[u16]| {
            let length = path.iter().position(|unit| *unit == 0).unwrap_or(0);
            String::from_utf16_lossy(&path[..length])
        };
        match opens {
            "message" => {
                MessageBoxW(
                    owner,
                    wide("다른 창입니다").as_ptr(),
                    wide("다른 창").as_ptr(),
                    MB_OK,
                );
                None
            }
            "file" => {
                let mut choice: OPENFILENAMEW = zeroed();
                choice.lStructSize = size_of::<OPENFILENAMEW>() as u32;
                choice.hwndOwner = owner;
                choice.lpstrFile = path.as_mut_ptr();
                choice.nMaxFile = path.len() as u32;
                choice.Flags = OFN_EXPLORER;
                (GetOpenFileNameW(&mut choice) != 0).then(|| text(&path))
            }
            _ => {
                let title = wide("폴더를 고르세요");
                let mut choice: BROWSEINFOW = zeroed();
                choice.hwndOwner = owner;
                choice.lpszTitle = title.as_ptr();
                choice.ulFlags = BIF_RETURNONLYFSDIRS
                    | match opens {
                        "tree with a field" => BIF_EDITBOX,
                        "new tree" => BIF_NEWDIALOGSTYLE,
                        _ => 0,
                    };
                let folder = SHBrowseForFolderW(&choice);
                if folder.is_null() {
                    return None;
                }
                let found = SHGetPathFromIDListW(folder, path.as_mut_ptr()) != 0;
                CoTaskMemFree(folder.cast());
                found.then(|| text(&path))
            }
        }
    }

    unsafe extern "system" fn page(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        match message {
            WM_COMMAND => {
                match (wparam & 0xFFFF) as i32 {
                    CHANGE_ID => {
                        let opens = std::env::var(OPENS).unwrap_or_default();
                        if opens == "own window" {
                            // Like Windows Installer's: a path, OK and Cancel, no tree.
                            let own = CreateWindowExW(
                                0,
                                wide("SmallInstaller").as_ptr(),
                                wide("현재 대상 폴더 변경").as_ptr(),
                                WS_POPUP | WS_VISIBLE,
                                60,
                                60,
                                400,
                                200,
                                window,
                                null_mut(),
                                GetModuleHandleW(null()),
                                null(),
                            );
                            child(own, "Edit", START_PATH, OWN_PATH_ID, 10);
                            child(own, "Button", "확인", 30, 50);
                            child(own, "Button", "취소", 31, 90);
                        } else if let Some(path) = pick(window, &opens) {
                            SetWindowTextW(GetDlgItem(window, PATH_ID), wide(&path).as_ptr());
                        }
                    }
                    // The own window's OK.
                    30 => {
                        let owner = windows_sys::Win32::UI::WindowsAndMessaging::GetWindow(
                            window,
                            windows_sys::Win32::UI::WindowsAndMessaging::GW_OWNER,
                        );
                        let path = text_of(GetDlgItem(window, OWN_PATH_ID));
                        SetWindowTextW(GetDlgItem(owner, PATH_ID), wide(&path).as_ptr());
                        DestroyWindow(window);
                    }
                    NEXT_ID => {
                        let path = text_of(GetDlgItem(window, PATH_ID));
                        let _ = std::fs::write(std::env::var(RESULT).unwrap(), path);
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                0
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }

    /// Not a test of its own: the installer `the_folder_of_a_real_installer_can_be_changed`
    /// starts.
    #[test]
    #[ignore = "the installer another test starts"]
    fn small_installer() {
        if std::env::var(RESULT).is_err() {
            return;
        }
        unsafe {
            CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
            let class = wide("SmallInstaller");
            let mut window_class: WNDCLASSW = zeroed();
            window_class.lpfnWndProc = Some(page);
            window_class.hInstance = GetModuleHandleW(null());
            window_class.lpszClassName = class.as_ptr();
            RegisterClassW(&window_class);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("Small Setup").as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                420,
                260,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            child(window, "Static", START_PATH, PATH_ID, 10);
            child(window, "Button", "변경(&C)...", CHANGE_ID, 50);
            child(window, "Button", "다음(&N) >", NEXT_ID, 90);
            let mut message: MSG = zeroed();
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// Relay the small installer whose "변경" opens `opens`, answering `path` in its chooser:
    /// the windows asked about, the folder it ended with, and the message.
    fn relay_small_installer(
        opens: &str,
        path: &Path,
        folder: &Path,
    ) -> (Vec<String>, String, String) {
        let data_directory = folder.join(opens.replace(' ', "_"));
        std::fs::create_dir_all(&data_directory).unwrap();
        let result = data_directory.join("result.txt");
        std::env::set_var(OPENS, opens);
        std::env::set_var(RESULT, &result);
        let request = VisibleRequest {
            // A desktop's name comes from it, so no two may be alike.
            id: opens.replace(' ', "-"),
            action: VisibleAction::Uninstall {
                program: "Small".into(),
                name: "Small".into(),
            },
            label: String::new(),
            requested_at: chrono::Utc::now(),
            requested_by: "owner".into(),
            mode: VisibleMode::Relayed,
        };
        let command = format!(
            "\"{}\" --exact relay_windows::tests::small_installer --ignored --nocapture",
            std::env::current_exe().unwrap().display()
        );
        let relay = {
            let data_directory = data_directory.clone();
            let request = request.clone();
            std::thread::spawn(move || run_relayed(&data_directory, &request, &command))
        };
        let started = Instant::now();
        let mut asked: Vec<String> = Vec::new();
        while !relay.is_finished() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{opens}: still going on after {asked:?}, {:?}",
                read_state(&data_directory)
            );
            std::thread::sleep(Duration::from_millis(100));
            let Some(RelayPhase::Asking { number, screen, .. }) =
                read_state(&data_directory).map(|state| state.phase)
            else {
                continue;
            };
            if number as usize <= asked.len() {
                continue;
            }
            println!("{opens}, window {number}: {screen:?}");
            let find = |wanted: &dyn Fn(&str) -> bool| {
                (0..screen.items.len())
                    .find(|index| screen.button_text(*index).is_some_and(wanted))
                    .unwrap_or_else(|| panic!("no such button: {screen:?}"))
            };
            let mut answer = RelayAnswer {
                request_id: request.id.clone(),
                number,
                ..RelayAnswer::default()
            };
            if screen.path_prompt {
                let field = screen
                    .items
                    .iter()
                    .position(|item| matches!(item, RelayItem::Field { .. }))
                    .expect("a path field");
                answer.fields = BTreeMap::from([(field, path.display().to_string())]);
                // Not "취소": the other one.
                answer.button = Some(find(&|text| {
                    let text = text.to_lowercase();
                    !text.contains("취소") && !text.contains("cancel")
                }));
                asked.push("chooser".into());
            } else {
                answer.button = Some(if number == 1 {
                    find(&|text| text.starts_with("변경"))
                } else {
                    find(&|text| text.starts_with("다음"))
                });
                asked.push(screen.title.clone());
            }
            send_answer(&data_directory, &answer).unwrap();
        }
        let (_, message) = relay.join().unwrap();
        let ended_with = std::fs::read_to_string(&result).unwrap_or_default();
        println!("{opens}: {ended_with} ({message})");
        (asked, ended_with, message)
    }

    #[test]
    fn the_folder_of_a_real_installer_can_be_changed() {
        // SAFETY: plain questions about this thread's own desktop.
        unsafe {
            println!(
                "window station {}, its desktop visible: {}",
                station_name(),
                IsWindowVisible(GetDesktopWindow()) != 0
            );
        }
        let _alone = crate::stop::ONE_REAL_PROGRAM
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Not in the temp folder: that is in a hidden one, which the tree does not show.
        let folder: PathBuf = std::path::absolute("../../target")
            .unwrap()
            .join(format!("dw_relay_real_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("새 폴더 (Apps)")).unwrap();
        // The long form: a chooser never answers with "RUNNER~1".
        let folder = std::fs::canonicalize(&folder).unwrap();
        let folder = PathBuf::from(folder.display().to_string().trim_start_matches(r"\\?\"));
        let target = folder.join("새 폴더 (Apps)");
        let file = target.join("a file.txt");
        std::fs::write(&file, "x").unwrap();
        for (opens, path) in [
            ("tree", &target),
            ("tree with a field", &target),
            ("new tree", &target),
            ("own window", &target),
            ("file", &file),
        ] {
            let (asked, ended_with, message) = relay_small_installer(opens, path, &folder);
            assert_eq!(asked, ["Small Setup", "chooser", "Small Setup"], "{opens}");
            assert_eq!(ended_with, path.display().to_string(), "{opens}: {message}");
        }
        // Another window is closed without being shown, and nothing changes.
        let (asked, ended_with, message) = relay_small_installer("message", &target, &folder);
        assert_eq!(asked, ["Small Setup", "Small Setup"]);
        assert_eq!(ended_with, START_PATH);
        assert!(message.contains("폴더를 고르는 창이 아니어서"), "{message}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// By hand (`--ignored`): relay the command in `DW_RELAY_COMMAND`, or the uninstall of the
    /// installed program whose name starts with `DW_RELAY_UNINSTALL`, saying yes to every
    /// window, and print what the user would see. With `DW_RELAY_FOLDER`, the first "변경…" is
    /// pressed and answered with that folder. For trying a real installer or uninstaller.
    #[test]
    #[ignore = "relays the command in DW_RELAY_COMMAND"]
    fn relay_a_command() {
        let command = match (
            std::env::var("DW_RELAY_COMMAND"),
            std::env::var("DW_RELAY_UNINSTALL"),
        ) {
            (Ok(command), _) => command,
            // The way the service finds it for a program winget does not know.
            (_, Ok(start)) => {
                let entries = crate::visible::uninstall_entries().unwrap();
                let program = crate::visible::programs_winget_misses(&entries, &[])
                    .into_iter()
                    .find(|program| program.name.starts_with(&start))
                    .expect("the program is on Windows' list");
                println!("uninstalling {program:?}");
                crate::visible::uninstall_command_for(&program.id, &program.name, &entries).unwrap()
            }
            _ => return,
        };
        let data_directory =
            std::env::temp_dir().join(format!("dw_relay_by_hand_{}", std::process::id()));
        std::fs::create_dir_all(&data_directory).unwrap();
        let request = VisibleRequest {
            id: "by-hand".into(),
            action: VisibleAction::Uninstall {
                program: "by hand".into(),
                name: command.clone(),
            },
            label: String::new(),
            requested_at: chrono::Utc::now(),
            requested_by: "owner".into(),
            mode: VisibleMode::Relayed,
        };
        let started = Instant::now();
        let relay = {
            let (data_directory, request) = (data_directory.clone(), request.clone());
            std::thread::spawn(move || run_relayed(&data_directory, &request, &command))
        };
        let mut folder = std::env::var("DW_RELAY_FOLDER").ok();
        let mut answered = 0;
        let mut problem = None;
        while !relay.is_finished() {
            std::thread::sleep(Duration::from_millis(500));
            let Some(state) = read_state(&data_directory) else {
                continue;
            };
            if state.problem != problem {
                problem = state.problem.clone();
                println!("{:>4}s {problem:?}", started.elapsed().as_secs());
            }
            let RelayPhase::Asking { number, screen, .. } = state.phase else {
                continue;
            };
            if number <= answered {
                continue;
            }
            answered = number;
            println!(
                "{:>4}s window {number}: {screen:#?}",
                started.elapsed().as_secs()
            );
            let wanted = [
                "예",
                "yes",
                "제거",
                "remove",
                "uninstall",
                "확인",
                "ok",
                "다음",
                "next",
                "마침",
                "finish",
                "완료",
                "설치",
                "install",
            ];
            let pressable = |index: usize| {
                matches!(
                    screen.items[index],
                    RelayItem::Button {
                        enabled: true,
                        blocked: false,
                        ..
                    }
                )
            };
            let starts = |index: usize, word: &str| {
                screen.button_text(index).is_some_and(|text| {
                    let text = text.replace('&', "").to_lowercase();
                    text.trim().starts_with(word)
                })
            };
            let all = || 0..screen.items.len();
            let mut fields = BTreeMap::new();
            if screen.path_prompt {
                let field =
                    all().find(|index| matches!(screen.items[*index], RelayItem::Field { .. }));
                if let (Some(field), Some(folder)) = (field, folder.take()) {
                    fields.insert(field, folder);
                }
            }
            let change = all().find(|index| {
                folder.is_some()
                    && pressable(*index)
                    && screen.button_text(*index).is_some_and(opens_chooser)
            });
            // A licence: "I accept", not "I do not accept".
            let radio = all().find(|index| {
                matches!(&screen.items[*index], RelayItem::Radio { text, enabled: true, .. }
                    if text.to_lowercase().contains("accept")
                        && !text.to_lowercase().contains("not"))
            });
            let accepted = radio.is_none_or(|radio| {
                matches!(screen.items[radio], RelayItem::Radio { checked: true, .. })
            });
            if !accepted {
                println!("      choosing {:?}", screen.items[radio.unwrap()]);
                let answer = RelayAnswer {
                    request_id: request.id.clone(),
                    number,
                    radio,
                    ..RelayAnswer::default()
                };
                send_answer(&data_directory, &answer).unwrap();
                // Look at the same question again, with "다음" on.
                answered = number - 1;
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            let button = change.or_else(|| {
                wanted
                    .iter()
                    .find_map(|word| all().find(|index| pressable(*index) && starts(*index, word)))
            });
            match button {
                Some(button) => {
                    println!("      pressing {:?}", screen.button_text(button));
                    let answer = RelayAnswer {
                        request_id: request.id.clone(),
                        number,
                        button: Some(button),
                        fields,
                        ..RelayAnswer::default()
                    };
                    if let Err(error) = send_answer(&data_directory, &answer) {
                        println!("      {error}");
                    }
                }
                None => println!("      nothing to press"),
            }
        }
        println!(
            "{:>4}s ended: {:?}",
            started.elapsed().as_secs(),
            relay.join().unwrap()
        );
        let _ = std::fs::remove_dir_all(&data_directory);
    }
}
