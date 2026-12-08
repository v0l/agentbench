use agentbench_core::{PressureReadings, PressureState};
use agentbench_server::admission::{DiskLoad, History, Limits, Readings, admission};
use agentbench_server::loadread::*;
use agentbench_server::pressure::Monitor;
use serde_json::Value;
use std::path::PathBuf;

fn fixture(path: &str) -> String {
    let p: PathBuf =
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", "pressure", path].iter().collect();
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn linux_cpu_busy_from_two_proc_stat_reads() {
    let a = linux_cpu_ticks(&fixture("linux/proc_stat_a.txt")).unwrap();
    let b = linux_cpu_ticks(&fixture("linux/proc_stat_b.txt")).unwrap();
    assert!(b.total > a.total);
    let busy = busy_between(a, b).unwrap();
    assert!((0.0..=100.0).contains(&busy), "{busy}");
    let fixed =
        linux_cpu_ticks("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 1 1 1 1 1 1 1 1 1\n").unwrap();
    assert_eq!((fixed.busy, fixed.total), (200, 1000));
    let later = linux_cpu_ticks("cpu  150 0 150 750 150 0 0 0 0 0\n").unwrap();
    assert_eq!(busy_between(fixed, later), Some(50.0));
    assert_eq!(busy_between(later, later), None);
    assert_eq!(linux_cpu_ticks("nonsense"), None);
}

#[test]
fn linux_meminfo_total() {
    assert_eq!(proc_meminfo_total(&fixture("linux/meminfo.txt")), Some(65177340 * 1024));
    assert_eq!(proc_meminfo_total("MemFree: 1 kB"), None);
}

#[test]
fn macos_available_memory_counts_free_inactive_and_speculative_pages() {
    let text = fixture("macos/vm_stat.txt");
    assert_eq!(macos_available_bytes(&text), Some((94261 + 152690 + 473) * 16384));
    assert_eq!(macos_available_bytes("garbage"), None);
}

#[test]
fn macos_swap_usage_parses_megabytes() {
    let (total, used) = macos_swap_usage(&fixture("macos/swapusage.txt")).unwrap();
    assert_eq!(total, 10240 * 1024 * 1024);
    assert_eq!(used, (8621.12 * 1024.0 * 1024.0) as u64);
    assert_eq!(
        macos_swap_usage("vm.swapusage: total = 2.00G  used = 0.50G  free = 1.50G"),
        Some((2 << 30, 1 << 29))
    );
    assert_eq!(macos_swap_usage("nothing"), None);
}

#[test]
fn windows_cpu_and_disk_busy_from_counter_values() {
    let v: Value = serde_json::from_str(&fixture("windows/counters.json")).unwrap();
    let t = |k: &str| {
        let o = &v["system_times"][k];
        WindowsTimes {
            idle: o["idle"].as_u64().unwrap(),
            kernel: o["kernel"].as_u64().unwrap(),
            user: o["user"].as_u64().unwrap(),
        }
    };
    let busy = busy_between(windows_cpu_ticks(t("before")), windows_cpu_ticks(t("after"))).unwrap();
    assert!((busy - 50.0).abs() < 0.01, "{busy}");
    let disk = windows_disk_busy(
        v["disk_idle_before"].as_u64().unwrap(),
        v["disk_idle_after"].as_u64().unwrap(),
        v["system_times"]["elapsed_100ns"].as_u64().unwrap(),
    )
    .unwrap();
    assert!((disk - 5.0).abs() < 0.01, "{disk}");
    assert_eq!(windows_disk_busy(10, 5, 100), None);
    assert_eq!(windows_disk_busy(1, 2, 0), None);
}

fn golden(name: &str) {
    let v: Value = serde_json::from_str(&fixture(name)).unwrap();
    let readings: PressureReadings = serde_json::from_value(v["readings"].clone()).unwrap();
    let configured = v["configured_cap"].as_u64().unwrap() as u32;
    let running = v["running"].as_u64().unwrap() as u32;
    let limits = Limits::default();
    let mut m = Monitor::default();
    let mut t = 0;
    while t <= 600_000 {
        m.observe(readings.clone(), &limits, configured, t);
        t += 10_000;
    }
    let d = m.decision(configured, running, 600_000, &limits);
    let want = &v["expect"];
    assert_eq!(m.state() == PressureState::Pressure, want["pressure"].as_bool().unwrap_or(false), "{name}: {}", d.reason.text);
    assert_eq!(d.admit, want["admit"].as_bool().unwrap(), "{name}");
    assert_eq!(d.effective_cap, want["effective_cap"].as_u64().unwrap() as u32, "{name}");
}

#[test]
fn the_real_primary_reading_that_blocked_work_admits_at_the_full_cap() {
    golden("primary-2025-12-10.json");
}

#[test]
fn the_real_i9_reading_that_blocked_work_admits_at_the_full_cap() {
    golden("i9-2025-12-10.json");
}

#[test]
fn the_live_macos_reading_is_ram_pressure_and_halves_the_cap() {
    golden("macos/live-2025-12-10.json");
}

#[test]
fn the_live_windows_reading_admits_at_the_full_cap() {
    golden("windows/live-2025-12-10.json");
}

#[test]
fn a_host_that_reports_only_memory_still_admits_and_says_what_it_cannot_measure() {
    let r = Readings { ram: Some((40.0, 40.0)), ..Readings::default() };
    let l = Limits::default();
    let mut h = History::default();
    h.observe(&r, &l, 8, 0);
    let d = admission(&r, &l, 0, 8, &h);
    assert!(d.admit && d.effective_cap == 8);
    assert!(
        d.reason
            .notes
            .iter()
            .any(|n| n.contains("disk: no reading, not measured on this platform")),
        "{:?}",
        d.reason.notes
    );
    assert!(d.reason.notes.iter().any(|n| n.contains("cpu: no reading")), "{:?}", d.reason.notes);
    let counted = DiskLoad { device: "d".into(), paths: vec![], counted: true, busy: None };
    let r = Readings { disks: vec![counted], ..r };
    assert!(admission(&r, &l, 0, 8, &h).admit);
}

#[test]
fn macos_disk_totals_come_from_ioreg_block_storage_statistics() {
    let disks = macos_disk_totals(&fixture("macos/ioreg.txt"));
    assert_eq!(disks.len(), 1, "{disks:?}");
    let main = &disks[0];
    assert_eq!(main.name, "APPLE SSD AP1024R Media");
    assert_eq!(main.busy_ms, (419572898206164u64 + 9697967725913) / 1_000_000);
    assert!(macos_disk_totals("nothing").is_empty());
}

#[test]
fn macos_cpu_ticks_and_swap_counts() {
    let a = macos_cpu_ticks(100, 50, 800, 50);
    let b = macos_cpu_ticks(150, 100, 900, 50);
    assert_eq!(busy_between(a, b), Some(50.0));
    assert_eq!(macos_swap_counts(&fixture("macos/vm_stat.txt")), Some((70784770, 76116863)));
    assert_eq!(macos_swap_counts("x"), None);
}

#[test]
fn macos_memory_reading_fills_ram_and_swap_and_leaves_the_rest_none() {
    let r = macos_memory(&fixture("macos/vm_stat.txt"), &fixture("macos/swapusage.txt"), "17179869184\n");
    assert_eq!(r.mem_total, Some(17179869184));
    assert_eq!(r.mem_available, Some((94261 + 152690 + 473) * 16384));
    assert_eq!(r.swap_total, Some(10240 << 20));
    assert!(r.known);
    assert!(r.cpu_busy10.is_none() && r.io_devices.is_empty());
    let empty = macos_memory("", "", "");
    assert!(!empty.known && empty.mem_total.is_none() && empty.swap_used.is_none());
}

#[test]
fn windows_disk_busy_from_ioctl_disk_performance_times() {
    assert_eq!(windows_busy_ms(10_000_000, 9_500_000), 50);
    assert_eq!(windows_busy_ms(10_000_000, 10_000_000), 0);
    assert_eq!(windows_busy_ms(5, 10), 0);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn live_native_readings_on_this_machine() {
    let mut reader = agentbench_server::host::Reader::system();
    let _ = reader.sample(&[]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let r = reader.sample(&[]);
    println!("LIVE {}", serde_json::to_string(&r).unwrap());
    assert!(r.known);
    assert!(r.mem_total.unwrap_or(0) > 0);
    assert!(r.mem_available.unwrap_or(0) > 0);
    let cpu = r.cpu_busy10.expect("cpu busy");
    assert!((0.0..=100.0).contains(&cpu));
    assert!(!r.io_devices.is_empty(), "no disk readings");
    assert!(r.io_devices.iter().all(|d| (0.0..=100.0).contains(&d.busy10)));
}
