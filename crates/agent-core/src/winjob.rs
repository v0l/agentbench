use std::collections::HashMap;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};

struct Job(HANDLE);

unsafe impl Send for Job {}

static JOBS: Mutex<Option<HashMap<u32, Job>>> = Mutex::new(None);

fn limit(job: HANDLE, flags: u32, memory_bytes: usize) -> bool {
    unsafe {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = flags;
        info.JobMemoryLimit = memory_bytes;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
    }
}

pub fn adopt(pid: u32, process: usize, memory_mb: Option<u64>) -> bool {
    let process = process as HANDLE;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return false;
        }
        let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let mut bytes = 0usize;
        if let Some(mb) = memory_mb {
            flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            bytes = (mb as usize).saturating_mul(1 << 20);
        }
        if !limit(job, flags, bytes) || AssignProcessToJobObject(job, process) == 0 {
            CloseHandle(job);
            return false;
        }
        JOBS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(pid, Job(job));
        true
    }
}

pub fn terminate(pid: u32) -> bool {
    let jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Job(job)) = jobs.as_ref().and_then(|m| m.get(&pid)) else { return false };
    unsafe { TerminateJobObject(*job, 1) != 0 }
}

pub fn release(pid: u32) {
    let job = JOBS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&pid));
    if let Some(Job(job)) = job {
        limit(job, 0, 0);
        unsafe { CloseHandle(job) };
    }
}

pub fn oem_text(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let len = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
        if len <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; len as usize];
        MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), len);
        String::from_utf16_lossy(&wide)
    }
}
