use std::collections::BTreeMap;
use std::path::Path;

pub const EMFILE_TEXT: &str = "Too many open files (os error 24)";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Breakdown {
    pub total: usize,
    pub soft: Option<u64>,
    pub hard: Option<u64>,
    pub by_type: BTreeMap<String, usize>,
}

impl Breakdown {
    pub fn top(&self) -> Option<(&str, usize)> {
        self.by_type.iter().max_by_key(|(_, n)| **n).map(|(k, n)| (k.as_str(), *n))
    }

    pub fn line(&self) -> String {
        let mut kinds: Vec<_> = self.by_type.iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        format!("{} open of soft {} hard {}: {}", self.total, show(self.soft), show(self.hard), kinds.join(" "))
    }

    pub fn exhausted_text(&self) -> String {
        let limit = show(self.soft);
        match self.top() {
            Some((kind, _)) => format!("the server is out of file descriptors ({} of {limit}, mostly {kind})", self.total),
            None => format!("the server is out of file descriptors (? of {limit})"),
        }
    }
}

fn show(v: Option<u64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_else(|| "unknown".into())
}

pub fn classify(target: &str) -> String {
    if let Some(rest) = target.strip_prefix("anon_inode:") {
        return format!("anon_inode:{}", rest.trim_matches(|c| c == '[' || c == ']'));
    }
    if target.starts_with("socket:") {
        return "socket".into();
    }
    if target.starts_with("pipe:") {
        return "pipe".into();
    }
    let (target, deleted) = match target.strip_suffix(" (deleted)") {
        Some(t) => (t, true),
        None => (target, false),
    };
    let kind = if target.starts_with("/dev/") {
        let name = target.trim_start_matches("/dev/");
        format!("/dev/{}", name.trim_end_matches(|c: char| c.is_ascii_digit()))
    } else if target.starts_with('/') {
        let path = Path::new(target);
        let dir = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let stem = name.split(".db").next().filter(|_| name.contains(".db")).map(|s| format!("{s}.db"));
        match stem {
            Some(db) => format!("db:{db}{}", name.strip_prefix(&db).unwrap_or("")),
            None => format!("file:{dir}"),
        }
    } else {
        target.to_string()
    };
    if deleted { format!("{kind} (deleted)") } else { kind }
}

pub fn tally(targets: impl IntoIterator<Item = String>, soft: Option<u64>, hard: Option<u64>) -> Breakdown {
    let mut b = Breakdown { soft, hard, ..Breakdown::default() };
    for t in targets {
        b.total += 1;
        *b.by_type.entry(classify(&t)).or_insert(0) += 1;
    }
    b
}

pub fn parse_limit(limits: &str) -> (Option<u64>, Option<u64>) {
    for line in limits.lines() {
        if let Some(rest) = line.strip_prefix("Max open files") {
            let mut f = rest.split_whitespace();
            let parse = |s: Option<&str>| s.and_then(|s| if s == "unlimited" { Some(u64::MAX) } else { s.parse().ok() });
            return (parse(f.next()), parse(f.next()));
        }
    }
    (None, None)
}

pub fn read_pid(pid: u32) -> Result<Breakdown, String> {
    let root = format!("/proc/{pid}");
    let targets = fd_targets(pid)?;
    let (soft, hard) = std::fs::read_to_string(format!("{root}/limits")).map(|s| parse_limit(&s)).unwrap_or((None, None));
    Ok(tally(targets, soft, hard))
}

fn fd_targets(pid: u32) -> Result<Vec<String>, String> {
    let root = format!("/proc/{pid}");
    let dir = std::fs::read_dir(format!("{root}/fd")).map_err(|e| format!("{root}/fd: {e}"))?;
    Ok(dir
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .map(|t| t.to_string_lossy().into_owned())
        .collect())
}

static RESERVE: std::sync::Mutex<Vec<std::fs::File>> = std::sync::Mutex::new(Vec::new());

pub fn reserve() {
    if let Ok(mut r) = RESERVE.lock()
        && r.is_empty()
    {
        r.extend((0..2).filter_map(|_| std::fs::File::open("/dev/null").ok()));
    }
}

fn with_reserve_released<T>(read: impl FnOnce() -> T) -> T {
    let held = RESERVE.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
    drop(held);
    let out = read();
    reserve();
    out
}

pub fn read_self() -> Result<Breakdown, String> {
    let targets = with_reserve_released(|| fd_targets(std::process::id()))?;
    #[cfg(unix)]
    let mut b = tally(targets, None, None);
    #[cfg(not(unix))]
    let b = tally(targets, None, None);
    #[cfg(unix)]
    {
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } == 0 {
            b.soft = Some(l.rlim_cur);
            b.hard = Some(l.rlim_max);
        }
    }
    Ok(b)
}

pub fn listener_pid(port: u16) -> Result<u32, String> {
    let inode = listening_inode(port)?;
    let want = format!("socket:[{inode}]");
    for entry in std::fs::read_dir("/proc").map_err(|e| e.to_string())?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
        for fd in fds.flatten() {
            if std::fs::read_link(fd.path()).map(|t| t.to_string_lossy() == want).unwrap_or(false) {
                return Ok(pid);
            }
        }
    }
    Err(format!("no process of this user listens on port {port}"))
}

fn listening_inode(port: u16) -> Result<u64, String> {
    for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        if let Some(inode) = inode_in(&text, port) {
            return Ok(inode);
        }
    }
    Err(format!("nothing listens on port {port}"))
}

pub fn inode_in(table: &str, port: u16) -> Option<u64> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let local_port = f.get(1)?.rsplit(':').next()?;
        (u16::from_str_radix(local_port, 16).ok()? == port && *f.get(3)? == "0A").then(|| f.get(9)?.parse().ok())?
    })
}

#[derive(Debug, Default)]
pub struct Trend {
    baseline: Option<usize>,
    previous: Option<usize>,
    biggest_step: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Warning {
    pub headroom: u64,
    pub biggest_step: usize,
}

impl Trend {
    pub fn baseline(&self) -> Option<usize> {
        self.baseline
    }

    pub fn observe(&mut self, now: &Breakdown) -> Option<Warning> {
        let count = now.total;
        let step = count.saturating_sub(self.previous.unwrap_or(0));
        if self.baseline.is_none() && self.previous.is_some() {
            self.baseline = Some(count);
        }
        if self.previous.is_some() {
            self.biggest_step = self.biggest_step.max(step);
        } else {
            self.biggest_step = count;
        }
        self.previous = Some(count);
        let limit = now.soft?;
        let headroom = limit.saturating_sub(count as u64);
        (headroom < self.biggest_step as u64).then_some(Warning { headroom, biggest_step: self.biggest_step })
    }
}

pub fn explain(error: &str) -> String {
    if !error.contains(EMFILE_TEXT) {
        return error.to_string();
    }
    match read_self() {
        Ok(b) => {
            tracing::warn!("a tool call hit EMFILE: {}", b.line());
            format!("{}\n({})", b.exhausted_text(), error.lines().next().unwrap_or(error))
        }
        Err(e) => {
            tracing::warn!("a tool call hit EMFILE and the descriptor table could not be read: {e}");
            error.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(total: usize, soft: u64) -> Breakdown {
        Breakdown { total, soft: Some(soft), hard: Some(soft), by_type: BTreeMap::new() }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_process_is_read_by_pid() {
        let b = read_pid(std::process::id()).unwrap();
        assert!(b.total > 0 && b.soft.is_some() && b.hard.is_some());
        assert_eq!(b.by_type.values().sum::<usize>(), b.total);
    }

    #[test]
    fn targets_are_grouped_by_type() {
        let cases = [
            ("socket:[123]", "socket"),
            ("pipe:[9]", "pipe"),
            ("anon_inode:[eventpoll]", "anon_inode:eventpoll"),
            ("anon_inode:inotify", "anon_inode:inotify"),
            ("/home/u/.local/share/agentbench/agentbench.db-wal", "db:agentbench.db-wal"),
            ("/home/u/.local/share/agentbench/agentbench.db", "db:agentbench.db"),
            ("/home/u/x/server.log", "file:/home/u/x"),
            ("/tmp/gone (deleted)", "file:/tmp (deleted)"),
            ("/dev/nvidia3", "/dev/nvidia"),
            ("/dev/null", "/dev/null"),
        ];
        for (target, kind) in cases {
            assert_eq!(classify(target), kind, "{target}");
        }
    }

    #[test]
    fn the_limit_line_is_read_from_proc_limits() {
        let text = "Max cpu time  unlimited unlimited seconds\nMax open files            1024                 524288               files     \n";
        assert_eq!(parse_limit(text), (Some(1024), Some(524288)));
        assert_eq!(parse_limit("nothing"), (None, None));
    }

    #[test]
    fn the_exhausted_text_names_count_limit_and_the_biggest_type() {
        let t = tally((0..9).map(|_| "socket:[1]".to_string()).chain(["pipe:[2]".to_string()]), Some(10), Some(20));
        assert_eq!(t.exhausted_text(), "the server is out of file descriptors (10 of 10, mostly socket)");
        assert!(t.line().starts_with("10 open of soft 10 hard 20: socket=9 pipe=1"));
    }

    #[test]
    fn the_listening_inode_is_found_by_port() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1CFC 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0\n   1: 0100007F:1CFC 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 777 1 0 100 0 0 10 0\n";
        assert_eq!(inode_in(table, 7420), Some(4242));
        assert_eq!(inode_in(table, 80), None);
    }

    #[test]
    fn the_warning_rule_table() {
        let rows: [(&[(usize, u64)], bool); 5] = [
            (&[(138, 1024), (140, 1024), (142, 1024)], false),
            (&[(138, 1024), (140, 1024), (1043, 1024)], true),
            (&[(138, 1024), (140, 1024), (950, 1024)], true),
            (&[(138, 524288), (140, 524288), (1043, 524288)], false),
            (&[(138, 150), (140, 150)], true),
        ];
        for (samples, warns) in rows {
            let mut t = Trend::default();
            let mut warned = false;
            for (n, limit) in samples {
                warned = t.observe(&b(*n, *limit)).is_some();
            }
            assert_eq!(warned, warns, "{samples:?}");
        }
    }

    #[test]
    fn the_baseline_is_the_count_after_the_first_minute() {
        let mut t = Trend::default();
        t.observe(&b(100, 1000));
        assert_eq!(t.baseline(), None);
        t.observe(&b(120, 1000));
        assert_eq!(t.baseline(), Some(120));
        t.observe(&b(500, 1000));
        assert_eq!(t.baseline(), Some(120));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_raw_emfile_error_is_rewritten_with_the_breakdown() {
        let text = explain(&format!("bash: {EMFILE_TEXT}"));
        assert!(text.starts_with("the server is out of file descriptors ("), "{text}");
        assert_eq!(explain("bash: exit 1"), "bash: exit 1");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_with_a_low_limit_that_leaks_one_type_is_named() {
        const CHILD: &str = "AGENTBENCH_FDS_CHILD";
        if std::env::var(CHILD).is_ok() {
            let low = libc::rlimit { rlim_cur: 64, rlim_max: 64 };
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
            reserve();
            let mut held = Vec::new();
            let hit = loop {
                match std::net::TcpListener::bind("127.0.0.1:0") {
                    Ok(l) => held.push(l),
                    Err(e) => break e,
                }
            };
            assert_eq!(hit.raw_os_error(), Some(libc::EMFILE));
            let text = explain(&hit.to_string());
            println!("TEXT:{text}");
            let b = read_self().unwrap();
            assert_eq!(b.soft, Some(64));
            assert_eq!(b.top().map(|t| t.0), Some("socket"));
            drop(held);
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "fds::tests::a_child_with_a_low_limit_that_leaks_one_type_is_named", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("TEXT:the server is out of file descriptors (") && stdout.contains(" of 64, mostly socket)"), "{stdout}");
    }
}
