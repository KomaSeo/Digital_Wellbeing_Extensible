//! Responsibility: Ask Windows to run a `digital-wellbeing-service` command with administrator
//! rights. Windows shows its administrator approval window (UAC); only when someone who may
//! approve does so does the command run:
//! - `settings-unlock [--pause <minutes>]` turns off (or pauses) an "administrator" protection;
//! - `sync-login --request <file>` signs up or logs in to the sync server;
//! - `safe-mode-open --result <file>` opens the ways into safe mode again.

/// Started (Windows asks for approval next), or why not.
/// With `pause_minutes`, the protection is paused for that long instead of turned off.
#[cfg(windows)]
pub(crate) fn run_settings_unlock(pause_minutes: Option<i64>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let program = std::env::current_exe()
        .map_err(|error| error.to_string())?
        .with_file_name(app_identity::SERVICE_EXE);
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let verb = wide("runas".as_ref());
    let file = wide(program.as_os_str());
    let command = match pause_minutes {
        Some(minutes) => format!("settings-unlock --pause {minutes}"),
        None => "settings-unlock".to_string(),
    };
    let arguments = wide(command.as_ref());
    // SAFETY: every pointer is a NUL-terminated wide string that lives for the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            arguments.as_ptr(),
            std::ptr::null(),
            SW_HIDE,
        )
    };
    // More than 32 means started; less means refused (e.g. the approval was declined).
    if result as isize > 32 {
        Ok(())
    } else {
        Err("관리자 승인을 받지 못했습니다".into())
    }
}

#[cfg(not(windows))]
pub(crate) fn run_settings_unlock(_pause_minutes: Option<i64>) -> Result<(), String> {
    Err("관리자 권한으로 풀기는 Windows에서만 됩니다".into())
}

/// The service program next to this one.
fn service_program() -> Result<std::path::PathBuf, String> {
    let name = if cfg!(windows) {
        app_identity::SERVICE_EXE
    } else {
        app_identity::SERVICE_EXE.trim_end_matches(".exe")
    };
    Ok(std::env::current_exe()
        .map_err(|error| error.to_string())?
        .with_file_name(name))
}

/// Sign up or log in to the sync server through `digital-wellbeing-service sync-login
/// --request <file>`, run with administrator rights (Windows asks for approval). Waits until
/// it ends (call off the UI thread) and returns its message.
///
/// The request (with the password) goes through a file in this user's temporary folder,
/// which the command deletes as soon as it read it; its outcome comes back in
/// `<file>.result`.
pub(crate) fn run_sync_login(request: &machine::login::LoginRequestFile) -> Result<String, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let request_path =
        std::env::temp_dir().join(format!("dw-sync-login-{}-{nanos}.json", std::process::id()));
    let mut result_path = request_path.clone().into_os_string();
    result_path.push(".result");
    let result_path = std::path::PathBuf::from(result_path);
    std::fs::write(
        &request_path,
        serde_json::to_string(request).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let ran = run_elevated_and_wait(
        &service_program()?,
        &[
            "sync-login".into(),
            "--request".into(),
            request_path.display().to_string(),
        ],
    );
    let _ = std::fs::remove_file(&request_path);
    let outcome = std::fs::read_to_string(&result_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let _ = std::fs::remove_file(&result_path);
    ran?;
    let outcome = outcome.ok_or("로그인 명령이 결과를 남기지 않았습니다")?;
    let message = outcome["message"].as_str().unwrap_or_default().to_string();
    if outcome["ok"].as_bool() == Some(true) {
        Ok(message)
    } else {
        Err(message)
    }
}

/// Open the ways into safe mode again through `digital-wellbeing-service safe-mode-open`, run
/// with administrator rights (Windows asks for approval; a standard user's approval window
/// asks for an administrator's password). Waits until it ends (call off the UI thread) and
/// returns its message and the lines of its commands.
pub(crate) fn run_safe_mode_open() -> Result<String, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let result_path = std::env::temp_dir().join(format!(
        "dw-safe-mode-{}-{nanos}.result",
        std::process::id()
    ));
    let ran = run_elevated_and_wait(
        &service_program()?,
        &[
            "safe-mode-open".into(),
            "--result".into(),
            result_path.display().to_string(),
        ],
    );
    let outcome = std::fs::read_to_string(&result_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let _ = std::fs::remove_file(&result_path);
    ran?;
    let outcome = outcome.ok_or("관리자 승인을 받지 못했거나, 명령이 결과를 남기지 않았습니다")?;
    let outcomes: Vec<machine::safe_mode::CommandOutcome> =
        serde_json::from_value(outcome["outcomes"].clone()).unwrap_or_default();
    let mut lines = vec![outcome["message"].as_str().unwrap_or_default().to_string()];
    lines.extend(machine::safe_mode::outcome_lines(&outcomes));
    let message = lines.join("\n");
    if outcome["ok"].as_bool() == Some(true) {
        Ok(message)
    } else {
        Err(message)
    }
}

/// Quote each argument for a Windows command line.
#[cfg(windows)]
fn command_line(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| {
            if argument.contains(' ') {
                format!("\"{argument}\"")
            } else {
                argument.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
fn run_elevated_and_wait(program: &std::path::Path, arguments: &[String]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let verb = wide("runas".as_ref());
    let file = wide(program.as_os_str());
    let arguments = wide(command_line(arguments).as_ref());
    // SAFETY: a zeroed SHELLEXECUTEINFOW is valid (all pointers null); its size is set below.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = arguments.as_ptr();
    info.nShow = SW_HIDE;
    // SAFETY: `info` and the strings it points to live for the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        return Err("관리자 승인을 받지 못했습니다".into());
    }
    // SAFETY: the process handle is ours until CloseHandle; two minutes is plenty for a login
    // or the safe mode commands.
    unsafe {
        WaitForSingleObject(info.hProcess, 120_000);
        CloseHandle(info.hProcess);
    }
    Ok(())
}

/// Elsewhere (Linux, for development) the command runs as this user.
#[cfg(not(windows))]
fn run_elevated_and_wait(program: &std::path::Path, arguments: &[String]) -> Result<(), String> {
    std::process::Command::new(program)
        .args(arguments)
        .output()
        .map(|_| ())
        .map_err(|error| format!("{}: {error}", program.display()))
}
