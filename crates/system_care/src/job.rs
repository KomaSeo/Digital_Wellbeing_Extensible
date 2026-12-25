//! Responsibility: Keep a started program and every program it starts in one Windows job
//! object, so the service can wait until all of them have ended, see which programs run in it,
//! and stop them together.
//!
//! An installer often starts another copy of itself and ends at once (InstallShield's
//! `-runfromtemp`, for example). Waiting for the first process alone then reports "done" while
//! the real work still runs, or still waits for a click nobody can give (the owner's Clip
//! Studio Paint: winget said "Successfully uninstalled" three times and nothing was removed).
//! Programs started inside the job stay in it, so [`Job::wait`] waits for the whole tree.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, MAX_PATH};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

/// Responsibility: Own one job object; closing it stops whatever still runs in it.
pub struct Job {
    handle: HANDLE,
}

// SAFETY: a job HANDLE is a kernel object reference, usable from any thread.
unsafe impl Send for Job {}

/// Responsibility: Say how waiting for a job ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobEnd {
    /// Every program in the job ended by itself (false: stopped at the time limit).
    pub finished: bool,
    /// The programs [`Job::wait`] stopped because their names are on the refused list.
    pub stopped: Vec<String>,
}

impl Job {
    /// A new job whose programs are all stopped when it is dropped.
    pub fn new() -> Result<Job, String> {
        // SAFETY: an unnamed job with default security; the handle is owned by the result.
        unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(format!(
                    "작업 묶음을 만들지 못했습니다: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let job = Job { handle };
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(format!(
                    "작업 묶음을 설정하지 못했습니다: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(job)
        }
    }

    /// Put the process `process` (a process handle) into the job; what it starts from now on
    /// joins too.
    ///
    /// # Safety
    /// `process` must be a valid process handle for the duration of the call.
    pub unsafe fn assign(&self, process: HANDLE) -> Result<(), String> {
        // SAFETY: our handle is valid; the caller vouches for `process`.
        if unsafe { AssignProcessToJobObject(self.handle, process) } == 0 {
            return Err(format!(
                "프로그램을 작업 묶음에 넣지 못했습니다: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// How many programs of the job still run.
    pub fn active_processes(&self) -> u32 {
        // SAFETY: the out-buffer is the size the class asks for.
        unsafe {
            let mut information: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            if QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                &mut information as *mut _ as *mut c_void,
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            ) == 0
            {
                return 0;
            }
            information.ActiveProcesses
        }
    }

    /// The process ids of the programs in the job (at most 256).
    pub fn process_ids(&self) -> Vec<u32> {
        // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then the ids (pointer-sized).
        const CAPACITY: usize = 256;
        let mut buffer = vec![0usize; 1 + CAPACITY];
        // SAFETY: the buffer is large enough for the header and CAPACITY ids.
        unsafe {
            if QueryInformationJobObject(
                self.handle,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr() as *mut c_void,
                (buffer.len() * size_of::<usize>()) as u32,
                std::ptr::null_mut(),
            ) == 0
            {
                return Vec::new();
            }
        }
        let header = buffer[0] as u64;
        // The second u32 of the header: how many ids were written.
        let listed = ((header >> 32) as usize).min(CAPACITY);
        buffer[1..=listed].iter().map(|id| *id as u32).collect()
    }

    /// The file names of the programs in the job.
    pub fn names(&self) -> Vec<String> {
        self.process_ids()
            .into_iter()
            .filter_map(|process_id| {
                // SAFETY: the handle is closed before returning.
                unsafe {
                    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id);
                    if process.is_null() {
                        return None;
                    }
                    let name = program_name(process);
                    CloseHandle(process);
                    name
                }
            })
            .collect()
    }

    /// Stop the programs of the job whose file names are in `refused`: their names.
    pub fn stop_refused(&self, refused: &[&str]) -> Vec<String> {
        self.process_ids()
            .into_iter()
            .filter_map(|process_id| stop_if_refused(process_id, refused))
            .inspect(|name| tracing::warn!("stopped {name}, started inside an installer"))
            .collect()
    }

    /// Stop every program in the job.
    pub fn terminate(&self) {
        // SAFETY: valid handle owned by self.
        unsafe {
            TerminateJobObject(self.handle, 1);
        }
    }

    /// Wait until no program of the job runs, at most `limit` (then stop them all). Every
    /// half second, a program whose file name (`cmd.exe`, ...) is in `refused` is stopped:
    /// a program shown on the user's screen with administrator rights must not open a
    /// command prompt (see `visible`). Programs that end quickly can still run before they
    /// are seen; the time limit and the strict-mode confirmations are the real guard.
    pub fn wait(&self, limit: Duration, refused: &[&str]) -> JobEnd {
        let started = Instant::now();
        let mut end = JobEnd::default();
        loop {
            if !refused.is_empty() {
                end.stopped.extend(self.stop_refused(refused));
            }
            if self.active_processes() == 0 {
                end.finished = true;
                return end;
            }
            if started.elapsed() > limit || crate::stop::asked() {
                self.terminate();
                return end;
            }
            std::thread::sleep(Duration::from_millis(if refused.is_empty() {
                500
            } else {
                200
            }));
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: we own the handle; closing it stops what still runs (KILL_ON_JOB_CLOSE).
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// The file name of the program behind an open process handle.
unsafe fn program_name(process: HANDLE) -> Option<String> {
    let mut path = vec![0u16; MAX_PATH as usize * 4];
    let mut length = path.len() as u32;
    (QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length) != 0)
        .then(|| {
            let full = String::from_utf16_lossy(&path[..length as usize]);
            full.rsplit(['\\', '/'])
                .next()
                .unwrap_or_default()
                .to_string()
        })
}

/// Stop the process `process_id` when its file name is in `refused`; the name when stopped.
fn stop_if_refused(process_id: u32, refused: &[&str]) -> Option<String> {
    // SAFETY: the handle is closed before returning.
    unsafe {
        let process = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            0,
            process_id,
        );
        if process.is_null() {
            return None;
        }
        let name = program_name(process).filter(|name| {
            refused
                .iter()
                .any(|refused_name| refused_name.eq_ignore_ascii_case(name))
        });
        if name.is_some() {
            TerminateProcess(process, 1);
        }
        CloseHandle(process);
        name
    }
}
