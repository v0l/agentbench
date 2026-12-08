#[cfg_attr(not(any(target_os = "macos", windows)), allow(unused_imports))]
use crate::loadread::{self, CpuTicks, DiskTotal};
use agentbench_core::PressureReadings;

pub struct NativeRaw {
    pub memory: PressureReadings,
    pub cpu: Option<CpuTicks>,
    pub swap_counts: Option<(u64, u64)>,
    pub disks: Vec<DiskTotal>,
}

#[cfg(target_os = "macos")]
fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "macos")]
fn mac_cpu() -> Option<CpuTicks> {
    let mut info = libc::host_cpu_load_info { cpu_ticks: [0; libc::CPU_STATE_MAX as usize] };
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    #[allow(deprecated)]
    let rc = unsafe {
        libc::host_statistics(
            libc::mach_host_self(),
            libc::HOST_CPU_LOAD_INFO,
            &mut info as *mut _ as libc::host_info_t,
            &mut count,
        )
    };
    if rc != 0 {
        return None;
    }
    let t = |i: i32| info.cpu_ticks[i as usize] as u64;
    Some(loadread::macos_cpu_ticks(
        t(libc::CPU_STATE_USER),
        t(libc::CPU_STATE_SYSTEM),
        t(libc::CPU_STATE_IDLE),
        t(libc::CPU_STATE_NICE),
    ))
}

#[cfg(target_os = "macos")]
pub fn native_raw() -> NativeRaw {
    let vm_stat = run("vm_stat", &[]).unwrap_or_default();
    let swap = run("sysctl", &["vm.swapusage"]).unwrap_or_default();
    let memsize = run("sysctl", &["-n", "hw.memsize"]).unwrap_or_default();
    let ioreg = run("ioreg", &["-r", "-c", "IOBlockStorageDriver", "-w0", "-d", "3"]).unwrap_or_default();
    NativeRaw {
        memory: loadread::macos_memory(&vm_stat, &swap, &memsize),
        cpu: mac_cpu(),
        swap_counts: loadread::macos_swap_counts(&vm_stat),
        disks: loadread::macos_disk_totals(&ioreg),
    }
}

#[cfg(windows)]
fn win_cpu() -> Option<CpuTicks> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Some(loadread::windows_cpu_ticks(loadread::WindowsTimes { idle: v(idle), kernel: v(kernel), user: v(user) }))
}

#[cfg(windows)]
fn win_disks() -> Vec<DiskTotal> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};
    let mut out = Vec::new();
    for n in 0..32u32 {
        let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{n}").encode_utf16().chain(Some(0)).collect();
        let handle = unsafe {
            CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        if handle == INVALID_HANDLE_VALUE {
            continue;
        }
        let mut perf = DISK_PERFORMANCE::default();
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_DISK_PERFORMANCE,
                std::ptr::null(),
                0,
                &mut perf as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<DISK_PERFORMANCE>() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(handle) };
        if ok != 0 {
            out.push(DiskTotal { name: format!("PhysicalDrive{n}"), busy_ms: loadread::windows_busy_ms(perf.QueryTime, perf.IdleTime) });
        }
    }
    out
}

#[cfg(windows)]
pub fn native_raw() -> NativeRaw {
    NativeRaw {
        memory: crate::host::windows_memory_readings().unwrap_or_default(),
        cpu: win_cpu(),
        swap_counts: None,
        disks: win_disks(),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn native_raw() -> NativeRaw {
    NativeRaw { memory: crate::host::sysinfo_readings(), cpu: None, swap_counts: None, disks: Vec::new() }
}
