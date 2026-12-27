//! Responsibility: Wrap the Win32 calls that list logged-on sessions and start a process inside
//! a given session, as SYSTEM or as the user logged on there.

use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SecurityIdentification, SetTokenInformation, TokenPrimary, TokenSessionId,
    TOKEN_ALL_ACCESS,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSActive, WTSDisconnected, WTSEnumerateSessionsW, WTSFreeMemory, WTSQueryUserToken,
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

/// Responsibility: Describe one logged-on user session (id and user name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSession {
    pub id: u32,
    pub user: String,
    /// The session on the screen now (not one another user switched away from).
    pub active: bool,
}

/// Sessions with a user logged on: active (in front) or disconnected
/// (another user switched in; its programs keep running).
/// Session 0 (services) and the empty login-screen session are skipped.
pub fn user_sessions() -> Vec<UserSession> {
    let mut sessions = Vec::new();
    let mut list: *mut WTS_SESSION_INFOW = null_mut();
    let mut count = 0u32;
    // SAFETY: WTS allocates `list` (count entries); we free it with WTSFreeMemory.
    unsafe {
        if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count) == 0 {
            return sessions;
        }
        for session_info in std::slice::from_raw_parts(list, count as usize) {
            if session_info.SessionId == 0
                || (session_info.State != WTSActive && session_info.State != WTSDisconnected)
            {
                continue;
            }
            if let Some(user) = machine::session::session_user(session_info.SessionId) {
                sessions.push(UserSession {
                    id: session_info.SessionId,
                    user,
                    active: session_info.State == WTSActive,
                });
            }
        }
        WTSFreeMemory(list as *mut c_void);
    }
    sessions
}

/// Responsibility: Own the handle of a process the service started: report whether it runs,
/// terminate it, close the handle on drop.
///
/// A process we started; the handle is closed on drop (the process keeps running).
pub struct Child {
    process: HANDLE,
    pub pid: u32,
}

// SAFETY: a process HANDLE is a kernel object reference, usable from any thread.
unsafe impl Send for Child {}

impl Child {
    pub fn is_running(&self) -> bool {
        // SAFETY: valid handle owned by self.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }

    /// The exit code once the process has ended.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0u32;
        // SAFETY: valid handle owned by self; `code` is a valid out-pointer.
        let queried = unsafe { GetExitCodeProcess(self.process, &mut code) } != 0;
        (queried && !self.is_running()).then_some(code)
    }

    pub fn kill(&self) {
        // SAFETY: valid handle owned by self.
        unsafe {
            TerminateProcess(self.process, 1);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            CloseHandle(self.process);
        }
    }
}

/// Start `executable arguments` in `session` with a copy of *our* (SYSTEM) token.
///
/// The trick: duplicate the service's token, change only its session id
/// (needs SeTcbPrivilege, which SYSTEM has), and start the process on that
/// session's interactive desktop `winsta0\default`. The result runs as SYSTEM
/// but lives in the user's session, so it can see and act on their desktop.
pub fn spawn_in_session(session: u32, executable: &Path, arguments: &str) -> io::Result<Child> {
    let mut desktop = wide("winsta0\\default");
    let mut command_line = wide(&format!("\"{}\" {arguments}", executable.display()));
    // SAFETY: every handle opened here is closed before returning; pointers
    // passed to Win32 point at live, NUL-terminated buffers.
    unsafe {
        let token = session_token(session)?;
        let result = (|| {
            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop.as_mut_ptr();
            let mut process_info: PROCESS_INFORMATION = zeroed();
            if CreateProcessAsUserW(
                token,
                std::ptr::null(),
                command_line.as_mut_ptr(),
                null_mut(),
                null_mut(),
                0,
                CREATE_NO_WINDOW,
                null_mut(),
                std::ptr::null(),
                &startup,
                &mut process_info,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            CloseHandle(process_info.hThread);
            Ok(Child {
                process: process_info.hProcess,
                pid: process_info.dwProcessId,
            })
        })();
        CloseHandle(token);
        result
    }
}

/// Start `executable arguments` on `session`'s desktop as the user logged on there, with that
/// user's own rights and environment, as if they had started it. Only SYSTEM may do this.
pub fn spawn_as_user(session: u32, executable: &Path, arguments: &str) -> io::Result<Child> {
    let mut desktop = wide("winsta0\\default");
    let mut command_line = wide(&format!("\"{}\" {arguments}", executable.display()));
    let folder = executable
        .parent()
        .map(|folder| wide(&folder.display().to_string()));
    // SAFETY: the token and the environment block are released before returning; pointers
    // passed to Win32 point at live, NUL-terminated buffers.
    unsafe {
        let mut token: HANDLE = null_mut();
        // With User Account Control this is the user's everyday token, also for an
        // administrator.
        if WTSQueryUserToken(session, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut environment: *mut c_void = null_mut();
        if CreateEnvironmentBlock(&mut environment, token, 0) == 0 {
            let error = io::Error::last_os_error();
            CloseHandle(token);
            return Err(error);
        }
        let mut startup: STARTUPINFOW = zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();
        let mut process_info: PROCESS_INFORMATION = zeroed();
        let created = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            command_line.as_mut_ptr(),
            null_mut(),
            null_mut(),
            0,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment,
            folder
                .as_ref()
                .map_or(std::ptr::null(), |folder| folder.as_ptr()),
            &startup,
            &mut process_info,
        );
        let error = io::Error::last_os_error();
        DestroyEnvironmentBlock(environment);
        CloseHandle(token);
        if created == 0 {
            return Err(error);
        }
        CloseHandle(process_info.hThread);
        Ok(Child {
            process: process_info.hProcess,
            pid: process_info.dwProcessId,
        })
    }
}

/// A copy of the service's (SYSTEM) token that belongs to `session`. The caller closes it.
///
/// # Safety
/// The returned handle must be closed with `CloseHandle`.
unsafe fn session_token(session: u32) -> io::Result<HANDLE> {
    let mut own_token: HANDLE = null_mut();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own_token) == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut token: HANDLE = null_mut();
    let duplicated = DuplicateTokenEx(
        own_token,
        TOKEN_ALL_ACCESS,
        null_mut(),
        SecurityIdentification,
        TokenPrimary,
        &mut token,
    );
    CloseHandle(own_token);
    if duplicated == 0 {
        return Err(io::Error::last_os_error());
    }
    if SetTokenInformation(
        token,
        TokenSessionId,
        &session as *const u32 as *const c_void,
        size_of::<u32>() as u32,
    ) == 0
    {
        let error = io::Error::last_os_error();
        CloseHandle(token);
        return Err(error);
    }
    Ok(token)
}

/// Run `command_line` with its windows on `session`'s desktop, with the service's
/// administrator rights (SYSTEM), inside a job ([`system_care::job::Job`]): wait until it and
/// everything it started have ended, at most `limit`, stopping programs named in `refused` as
/// they appear (`system_care::visible`). Its exit code (`None`: not started, or stopped at the
/// limit) and what to tell the user.
pub fn run_visible(
    session: u32,
    command_line: &str,
    limit: std::time::Duration,
    refused: &[&str],
) -> (Option<i32>, String) {
    let job = match system_care::job::Job::new() {
        Ok(job) => job,
        Err(error) => return (None, error),
    };
    let mut desktop = wide("winsta0\\default");
    let mut command = wide(command_line);
    // SAFETY: every handle opened here is closed before returning; pointers passed to Win32
    // point at live, NUL-terminated buffers.
    let process = unsafe {
        let token = match session_token(session) {
            Ok(token) => token,
            Err(error) => return (None, format!("실행하지 못했습니다: {error}")),
        };
        let mut startup: STARTUPINFOW = zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();
        let mut process_info: PROCESS_INFORMATION = zeroed();
        // Suspended until it is in the job, so nothing it starts escapes the job.
        let created = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            command.as_mut_ptr(),
            null_mut(),
            null_mut(),
            0,
            CREATE_SUSPENDED,
            null_mut(),
            std::ptr::null(),
            &startup,
            &mut process_info,
        );
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if created == 0 {
            return (None, format!("실행하지 못했습니다: {error}"));
        }
        // The process handle is open until closed below.
        if let Err(error) = job.assign(process_info.hProcess) {
            TerminateProcess(process_info.hProcess, 1);
            CloseHandle(process_info.hThread);
            CloseHandle(process_info.hProcess);
            return (None, error);
        }
        ResumeThread(process_info.hThread);
        CloseHandle(process_info.hThread);
        Child {
            process: process_info.hProcess,
            pid: process_info.dwProcessId,
        }
    };
    let end = job.wait(limit, refused);
    let mut notes = Vec::new();
    if !end.stopped.is_empty() {
        notes.push(format!(
            "엄격 모드라서 설치 프로그램 안에서 열린 {}을(를) 껐습니다.",
            end.stopped.join(", ")
        ));
    }
    if !end.finished && system_care::stop::asked() {
        notes.push("멈추기를 눌러 멈췄습니다.".into());
    } else if !end.finished {
        notes.push(format!(
            "{}분 안에 끝나지 않아 멈췄습니다.",
            limit.as_secs() / 60
        ));
    }
    let code = end
        .finished
        .then(|| process.exit_code())
        .flatten()
        .map(|code| code as i32);
    (code, notes.join(" "))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run as SYSTEM in session 0, as the service runs (`scripts/run_test_as_system.ps1`): the
    /// program gets the user's name, session, folders and desktop, so it can show a window.
    #[test]
    #[ignore = "needs SYSTEM and a logged-on user (CI)"]
    fn a_program_started_as_the_user_shows_a_window_on_their_desktop() {
        let session = user_sessions()
            .into_iter()
            .find(|session| session.active)
            .expect("no user is logged on");
        let answer = Path::new("C:\\Users\\Public\\dw-started-as-user.txt");
        let _ = std::fs::remove_file(answer);
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $form = New-Object System.Windows.Forms.Form; $form.Show(); \
             [System.Windows.Forms.Application]::DoEvents(); \
             $me = Get-Process -Id $PID; \
             @($env:USERNAME, [Security.Principal.WindowsIdentity]::GetCurrent().Name, \
             $me.SessionId, ($form.Visible -and $form.Handle -ne 0), \
             (Test-Path $env:LOCALAPPDATA), $env:LOCALAPPDATA) -join '|' | \
             Set-Content -Encoding utf8 '{}'",
            answer.display()
        );
        let powershell =
            Path::new("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        let child = spawn_as_user(
            session.id,
            powershell,
            &format!("-NoProfile -ExecutionPolicy Bypass -Command \"{script}\""),
        )
        .expect("could not start a program as the user");
        for _ in 0..120 {
            if !child.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let text = std::fs::read_to_string(answer).expect("the program wrote no answer");
        let _ = std::fs::remove_file(answer);
        println!("{} (code {:?})", text.trim(), child.exit_code());
        let parts: Vec<&str> = text
            .trim()
            .trim_start_matches('\u{feff}')
            .split('|')
            .collect();
        assert_eq!(parts[0].to_lowercase(), session.user.to_lowercase());
        assert!(parts[1]
            .to_lowercase()
            .ends_with(&format!("\\{}", session.user.to_lowercase())));
        assert_eq!(parts[2], session.id.to_string());
        assert_eq!(parts[3], "True", "no window");
        assert_eq!(parts[4], "True", "no folder of the user");
    }
}
