use std::{mem::size_of, os::windows::io::RawHandle, ptr::null};

use anyhow::{Context, Result};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    },
};

pub struct ChildJob {
    handle: HANDLE,
}

unsafe impl Send for ChildJob {}
unsafe impl Sync for ChildJob {}

impl ChildJob {
    pub fn create_and_assign(process: RawHandle) -> Result<Self> {
        let job = Self::create()?;
        job.assign(process)?;
        Ok(job)
    }

    fn create() -> Result<Self> {
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("create job object");
        }

        let job = Self { handle };
        job.enable_kill_on_close()?;
        Ok(job)
    }

    fn enable_kill_on_close(&self) -> Result<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let ok = unsafe {
            SetInformationJobObject(
                self.handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };

        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("enable job kill-on-close");
        }

        Ok(())
    }

    fn assign(&self, process: RawHandle) -> Result<()> {
        let ok = unsafe { AssignProcessToJobObject(self.handle, process as HANDLE) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("assign pty child to job");
        }

        Ok(())
    }

    pub fn terminate(&self, exit_code: u32) {
        let _ = unsafe { TerminateJobObject(self.handle, exit_code) };
    }
}

impl Drop for ChildJob {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}
