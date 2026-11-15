//! Windows process containment through Job Objects.
//!
//! Each engine process starts suspended, is placed in its own job, then
//! resumed, so no descendant can escape before the limits apply. The job:
//! - kills every process in it when the handle closes (`KILL_ON_JOB_CLOSE`),
//!   which makes cancellation, timeouts, and aborted futures reliable;
//! - caps committed memory per process and total CPU time;
//! - suppresses the crash dialog (`DIE_ON_UNHANDLED_EXCEPTION`) so a crashing
//!   engine fails the job instead of blocking on a hidden window.
//!
//! Windows has no unprivileged equivalent of the Linux seccomp network filter;
//! engine network confinement is therefore not enforced on Windows.

use std::io;
use std::os::windows::io::RawHandle;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_JOB_TIME, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};

/// `CREATE_SUSPENDED | CREATE_NO_WINDOW`: the engine is placed in its job
/// before running, and console engines never flash a window.
pub const CREATION_FLAGS: u32 = 0x0000_0004 | 0x0800_0000;

#[link(name = "ntdll")]
unsafe extern "system" {
    /// Resumes every thread of a process; stable since Windows XP.
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// Limits applied to one engine process tree.
pub struct JobLimits {
    pub process_memory_bytes: usize,
    pub cpu_seconds: u64,
}

/// Owned job handle. Dropping it terminates every process in the job.
pub struct Job(HANDLE);

// The handle is an opaque kernel object usable from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new(limits: &JobLimits) -> io::Result<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_TIME;
        // 100-nanosecond units.
        info.BasicLimitInformation.PerJobUserTimeLimit =
            i64::try_from(limits.cpu_seconds.saturating_mul(10_000_000)).unwrap_or(i64::MAX);
        info.ProcessMemoryLimit = limits.process_memory_bytes;
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Place a process created with [`CREATION_FLAGS`] into the job, then
    /// let it run. On failure the caller must drop the job (killing nothing
    /// yet) and terminate the suspended process itself.
    pub fn adopt_and_resume(&self, process: RawHandle) -> io::Result<()> {
        let process = process as HANDLE;
        if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let status = unsafe { NtResumeProcess(process) };
        if status < 0 {
            return Err(io::Error::other(format!(
                "NtResumeProcess failed with NTSTATUS {status:#x}"
            )));
        }
        Ok(())
    }

    /// Kill every process in the job now.
    pub fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            TerminateJobObject(self.0, 1);
            CloseHandle(self.0);
        }
    }
}
