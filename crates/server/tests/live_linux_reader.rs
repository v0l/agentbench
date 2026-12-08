#![cfg(unix)]

use agentbench_server::admission::Limits;
use agentbench_server::host::Reader;
use agentbench_server::pressure::Monitor;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", "pressure", "linux", name]
        .iter()
        .collect();
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn sys_tree(root: &Path) {
    use std::os::unix::fs::symlink;
    let dev = |p: &str| std::fs::create_dir_all(root.join("sys/devices").join(p)).unwrap();
    let link = |from: &str, to: &str| {
        std::fs::create_dir_all(root.join(from).parent().unwrap()).unwrap();
        symlink(root.join("sys/devices").join(to), root.join(from)).unwrap();
    };
    for disk in ["nvme0n1", "nvme1n1", "sda", "sdb"] {
        dev(disk);
        link(&format!("sys/class/block/{disk}"), disk);
    }
    for (part, disk, num) in [("nvme0n1p2", "nvme0n1", "259:2"), ("nvme1n1p1", "nvme1n1", "259:5")]
    {
        dev(&format!("{disk}/{part}"));
        std::fs::write(root.join("sys/devices").join(disk).join(part).join("partition"), "1")
            .unwrap();
        link(&format!("sys/class/block/{part}"), &format!("{disk}/{part}"));
        link(&format!("sys/dev/block/{num}"), &format!("{disk}/{part}"));
    }
}

fn rig() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    sys_tree(dir.path());
    put(dir.path(), "proc/self/mountinfo", &fixture("mountinfo.txt"));
    put(dir.path(), "proc/meminfo", &fixture("meminfo.txt"));
    put(dir.path(), "proc/swaps", &fixture("swaps.txt"));
    put(
        dir.path(),
        "zpool/core",
        "  pool: core\n config:\n\tNAME  STATE\n\tcore  ONLINE\n\t  raidz1-0  ONLINE\n\t    sda  ONLINE\n\t    sdb  ONLINE\n",
    );
    dir
}

fn feed(dir: &Path, stat: &str, disks: &str) {
    put(dir, "proc/stat", &fixture(stat));
    put(dir, "proc/diskstats", &fixture(disks));
}

#[test]
fn the_live_linux_reader_fills_cpu_and_every_disk_from_two_samples() {
    let dir = rig();
    let mut reader = Reader::at(dir.path(), 48);
    let wanted = vec!["/".to_string(), "/mnt/data".to_string()];
    feed(dir.path(), "proc_stat_a.txt", "diskstats_a.txt");
    reader.sample_at(&wanted, 0);
    feed(dir.path(), "proc_stat_b.txt", "diskstats_b.txt");
    let r = reader.sample_at(&wanted, 10_000);

    assert!(r.cpu_busy10.is_some(), "cpu busy is empty");
    let by = |name: &str| {
        r.io_devices
            .iter()
            .find(|d| d.device == name)
            .unwrap_or_else(|| panic!("no {name} in {:?}", r.io_devices))
    };
    let (root, data, core) = (by("nvme0n1"), by("nvme1n1"), by("core"));
    assert!(!root.ignored && !data.ignored && core.ignored);
    assert_eq!((root.busy10, root.busy60), (20.0, 20.0));
    assert_eq!((data.busy10, data.busy60), (70.0, 70.0));
    assert_eq!((core.busy10, core.busy60), (99.0, 99.0));
    assert_eq!(core.paths, vec!["/core".to_string()]);
}

#[test]
fn the_first_monitor_reading_after_a_start_already_has_three_numbers() {
    let dir = rig();
    feed(dir.path(), "proc_stat_a.txt", "diskstats_a.txt");
    let mut reader = Reader::at(dir.path(), 48);
    let wanted = vec!["/".to_string(), "/mnt/data".to_string()];
    let root = dir.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        feed(&root, "proc_stat_b.txt", "diskstats_b.txt");
    });
    reader.warm_up(&wanted, std::time::Duration::from_millis(120));
    writer.join().unwrap();
    let mut monitor = Monitor::default();
    let limits = Limits::default();
    monitor.observe(reader.sample(&wanted), &limits, 3, 1_000);
    let snap = monitor.snapshot(3, 0, 1_000, &limits);
    for m in &snap.measures {
        assert!(
            m.ten.is_some() && m.sixty.is_some(),
            "{} has no reading: {:?}",
            m.measure,
            snap.measures
        );
    }
}

#[test]
fn the_monitor_reports_three_numbers_after_two_samples_of_the_live_reader() {
    let dir = rig();
    let mut reader = Reader::at(dir.path(), 48);
    let mut monitor = Monitor::default();
    let limits = Limits::default();
    let wanted = vec!["/".to_string(), "/mnt/data".to_string()];
    feed(dir.path(), "proc_stat_a.txt", "diskstats_a.txt");
    monitor.observe(reader.sample_at(&wanted, 0), &limits, 3, 0);
    feed(dir.path(), "proc_stat_b.txt", "diskstats_b.txt");
    monitor.observe(reader.sample_at(&wanted, 10_000), &limits, 3, 10_000);

    let snap = monitor.snapshot(3, 0, 10_000, &limits);
    for m in &snap.measures {
        assert!(
            m.ten.is_some() && m.sixty.is_some(),
            "{} has no reading: {:?}",
            m.measure,
            snap.measures
        );
    }
    let disk = snap.measures.iter().find(|m| m.measure == "disk").unwrap();
    assert_eq!(disk.ten, Some(70.0));
    assert_eq!(disk.note, "nvme1n1, history 10 s of 60");
    let cpu = snap.measures.iter().find(|m| m.measure == "cpu").unwrap();
    assert_eq!(cpu.note, "history 10 s of 60");
}

#[test]
fn a_history_shorter_than_the_window_still_gives_both_values_and_says_so() {
    let dir = rig();
    let mut reader = Reader::at(dir.path(), 48);
    let mut monitor = Monitor::default();
    let limits = Limits::default();
    let wanted = vec!["/".to_string(), "/mnt/data".to_string()];
    feed(dir.path(), "proc_stat_a.txt", "diskstats_a.txt");
    monitor.observe(reader.sample_at(&wanted, 0), &limits, 3, 0);
    feed(dir.path(), "proc_stat_b.txt", "diskstats_b.txt");
    monitor.observe(reader.sample_at(&wanted, 10_000), &limits, 3, 10_000);
    let early = monitor.snapshot(3, 0, 10_000, &limits);
    assert!(early.measures.iter().all(|m| m.ten.is_some() && m.sixty.is_some() && m.note.contains("history 10 s of 60")), "{:?}", early.measures);
    for t in 2..=7 {
        monitor.observe(reader.sample_at(&wanted, t * 10_000), &limits, 3, t * 10_000);
    }
    let full = monitor.snapshot(3, 0, 70_000, &limits);
    assert!(full.measures.iter().all(|m| !m.note.contains("history")), "{:?}", full.measures);
}
