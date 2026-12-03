//! Process launching for external tools.
//!
//! `StdSpawner` is the dev / test implementation: a plain `std::process` child, in the caller's own session and
//! rights, with no window. Every tool is placed in a kill-on-close Windows Job Object (a process group on Unix), so
//! `kill_tree` ends the tool AND everything it started. The service uses `winsession::UserSessionSpawner` instead.

use crate::backends::{ChildProcess, Spawner};
use cb_types::Launch;
use std::io;
use std::process::{Command, Stdio};

#[cfg(windows)]
pub use job::Job;

#[cfg(windows)]
mod job {
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// A Job Object that kills every process in it when terminated or when its last handle closes.
    pub struct Job(HANDLE);

    unsafe impl Send for Job {}

    impl Job {
        pub fn new_kill_on_close() -> io::Result<Job> {
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let e = io::Error::last_os_error();
                    CloseHandle(h);
                    return Err(e);
                }
                Ok(Job(h))
            }
        }

        /// # Safety
        /// `process` must be a valid process handle with PROCESS_SET_QUOTA and PROCESS_TERMINATE access.
        pub unsafe fn assign(&self, process: HANDLE) -> io::Result<()> {
            if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub struct StdSpawner;

pub(crate) struct StdChild {
    child: std::process::Child,
    #[cfg(windows)]
    job: Option<Job>,
}

#[cfg(unix)]
impl StdChild {
    /// Wrap a child that was started in its own process group (`kill_tree` kills the group).
    pub(crate) fn new(child: std::process::Child) -> Self {
        StdChild { child }
    }
}

impl Spawner for StdSpawner {
    fn spawn(&self, launch: &Launch) -> io::Result<Box<dyn ChildProcess>> {
        let mut cmd = Command::new(&launch.exe);
        cmd.args(&launch.args).envs(&launch.env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if !launch.cwd.is_empty() {
            cmd.current_dir(&launch.cwd);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd.spawn()?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let job = Job::new_kill_on_close().and_then(|j| unsafe { j.assign(child.as_raw_handle() as _) }.map(|_| j));
            match job {
                Ok(j) => Ok(Box::new(StdChild { child, job: Some(j) })),
                Err(e) => {
                    // never run a tool we cannot kill as a tree
                    let mut c = child;
                    let _ = c.kill();
                    let _ = c.wait();
                    Err(io::Error::new(e.kind(), format!("could not place the tool in a job object: {e}")))
                }
            }
        }
        #[cfg(not(windows))]
        Ok(Box::new(StdChild { child }))
    }
}

impl ChildProcess for StdChild {
    fn id(&self) -> u32 {
        self.child.id()
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.child.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }

    fn kill_tree(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        if let Some(j) = &self.job {
            j.terminate();
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill(); // no-op if already gone
        self.child.wait()?;
        Ok(())
    }
}

/// Is a process with this pid still running? (test and diagnostics helper)
#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}
