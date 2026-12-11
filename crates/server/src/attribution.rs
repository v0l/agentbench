use agentbench_core::{Contributor, ContributorKind, PressureArea, SessionId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const KB: u64 = 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionInfo {
    pub title: String,
    pub project: String,
    pub issue: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ranked {
    pub top: Vec<Contributor>,
    pub ours: f32,
    pub of: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Culprits {
    pub by: HashMap<PressureArea, Ranked>,
}

impl Culprits {
    pub fn get(&self, area: PressureArea) -> Option<&Ranked> {
        self.by.get(&area)
    }
}

pub fn compact_bytes(bytes: u64) -> String {
    let g = bytes as f64 / (1u64 << 30) as f64;
    if g >= 10.0 {
        format!("{g:.0}G")
    } else if g >= 1.0 {
        format!("{g:.1}G")
    } else {
        format!("{}M", bytes >> 20)
    }
}

fn rate_text(bytes_per_sec: f64) -> String {
    let mb = bytes_per_sec / (1u64 << 20) as f64;
    if mb >= 10.0 { format!("{mb:.0}MB/s") } else { format!("{mb:.1}MB/s") }
}

fn cores_text(cores: f64) -> String {
    format!("{cores:.1} cores")
}

#[derive(Clone, Copy, Debug, Default)]
struct SliceNow {
    memory: u64,
    swap: u64,
    peak: u64,
    io_bytes: Option<u64>,
    cpu_usec: u64,
    memory_psi: Option<f32>,
    io_psi: Option<f32>,
    cpu_psi: Option<f32>,
}

#[derive(Clone, Debug, Default)]
struct ProcNow {
    pid: u32,
    name: String,
    uid: u32,
    rss: u64,
    swap: u64,
    io_bytes: u64,
    ticks: u64,
    session: Option<SessionId>,
}

pub struct Attribution {
    cgroup_root: PathBuf,
    proc_root: PathBuf,
    passwd: PathBuf,
    parent: Option<PathBuf>,
    parent_fixed: bool,
    root_slice: String,
    hz: f64,
    prev_slices: HashMap<SessionId, (i64, u64, u64)>,
    prev_procs: HashMap<u32, (i64, u64, u64)>,
    prev_stat: Option<(i64, f64)>,
}

type Seen = (SessionId, SliceNow, Option<(f64, f64)>);

fn session_of(cgroup: &str, ours: &str) -> Option<SessionId> {
    let at = cgroup.find(ours)? + ours.len();
    let id: String = cgroup[at..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    uuid::Uuid::parse_str(&id).ok().map(SessionId)
}

fn psi_some10(text: &str) -> Option<f32> {
    let line = text.lines().find(|l| l.starts_with("some"))?;
    line.split_whitespace().find_map(|w| w.strip_prefix("avg10=")?.parse().ok())
}

fn io_stat_bytes(text: &str) -> u64 {
    text.lines()
        .flat_map(|l| l.split_whitespace().skip(1))
        .filter_map(|w| w.strip_prefix("rbytes=").or_else(|| w.strip_prefix("wbytes=")))
        .filter_map(|v| v.parse::<u64>().ok())
        .sum()
}

fn cpu_stat_usec(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok())
}

fn meminfo(text: &str, key: &str) -> Option<u64> {
    let rest = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(rest.split_whitespace().next()?.parse::<u64>().ok()? * KB)
}

fn status_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')).map(str::trim)
}

fn status_kb(text: &str, key: &str) -> u64 {
    status_field(text, key)
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        * KB
}

fn stat_ticks(text: &str) -> Option<u64> {
    let after = &text[text.rfind(')')? + 1..];
    let f: Vec<&str> = after.split_whitespace().collect();
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

fn host_busy_ticks(text: &str) -> Option<(f64, u32)> {
    let mut cores = 0u32;
    let mut busy = None;
    for line in text.lines() {
        let mut w = line.split_whitespace();
        match w.next() {
            Some("cpu") => {
                let v: Vec<f64> = w.filter_map(|x| x.parse().ok()).collect();
                let at = |i: usize| v.get(i).copied().unwrap_or(0.0);
                busy = Some(at(0) + at(1) + at(2) + at(5) + at(6) + at(7));
            }
            Some(n) if n.starts_with("cpu") => cores += 1,
            _ => {}
        }
    }
    Some((busy?, cores.max(1)))
}

#[cfg(unix)]
fn clock_ticks() -> f64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64
}

#[cfg(not(unix))]
fn clock_ticks() -> f64 {
    100.0
}

impl Attribution {
    pub fn system() -> Attribution {
        Attribution {
            cgroup_root: PathBuf::from("/sys/fs/cgroup"),
            proc_root: PathBuf::from("/proc"),
            passwd: PathBuf::from("/etc/passwd"),
            parent: None,
            parent_fixed: false,
            root_slice: agent_core::cap::root_slice().to_string(),
            hz: clock_ticks(),
            prev_slices: HashMap::new(),
            prev_procs: HashMap::new(),
            prev_stat: None,
        }
    }

    pub fn at(parent: &Path, proc_root: &Path, passwd: &Path, hz: f64) -> Attribution {
        Attribution {
            cgroup_root: parent.to_path_buf(),
            proc_root: proc_root.to_path_buf(),
            passwd: passwd.to_path_buf(),
            parent: Some(parent.to_path_buf()),
            parent_fixed: true,
            root_slice: agent_core::cap::root_slice().to_string(),
            hz,
            prev_slices: HashMap::new(),
            prev_procs: HashMap::new(),
            prev_stat: None,
        }
    }

    fn parent_dir(&mut self) -> Option<PathBuf> {
        if self.parent.is_none() && !self.parent_fixed {
            let unit = format!("{}.slice", self.root_slice);
            let out = std::process::Command::new("systemctl")
                .args(["--user", "show", "-p", "ControlGroup", "--value", &unit])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()?;
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !path.is_empty() {
                self.parent = Some(self.cgroup_root.join(path.trim_start_matches('/')));
            }
        }
        self.parent.clone()
    }

    fn proc_text(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.proc_root.join(rel)).ok()
    }

    fn read_slices(&mut self) -> Vec<(SessionId, SliceNow)> {
        let Some(parent) = self.parent_dir() else { return Vec::new() };
        let prefix = format!("{}-", self.root_slice);
        let Ok(entries) = std::fs::read_dir(&parent) else { return Vec::new() };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_prefix(&prefix).and_then(|n| n.strip_suffix(".slice")) else {
                continue;
            };
            let Ok(uuid) = uuid::Uuid::parse_str(id) else { continue };
            let dir = e.path();
            let num = |f: &str| {
                std::fs::read_to_string(dir.join(f)).ok().and_then(|t| t.trim().parse::<u64>().ok())
            };
            let text = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
            let Some(memory) = num("memory.current") else { continue };
            out.push((
                SessionId(uuid),
                SliceNow {
                    memory,
                    swap: num("memory.swap.current").unwrap_or(0),
                    peak: num("memory.peak").unwrap_or(0),
                    io_bytes: text("io.stat").map(|t| io_stat_bytes(&t)),
                    cpu_usec: text("cpu.stat").and_then(|t| cpu_stat_usec(&t)).unwrap_or(0),
                    memory_psi: text("memory.pressure").and_then(|t| psi_some10(&t)),
                    io_psi: text("io.pressure").and_then(|t| psi_some10(&t)),
                    cpu_psi: text("cpu.pressure").and_then(|t| psi_some10(&t)),
                },
            ));
        }
        out
    }

    fn read_procs(&self) -> Vec<ProcNow> {
        let Ok(entries) = std::fs::read_dir(&self.proc_root) else { return Vec::new() };
        let ours = format!("/{}-", self.root_slice);
        let mut out = Vec::new();
        for e in entries.flatten() {
            let Some(pid) = e.file_name().to_string_lossy().parse::<u32>().ok() else { continue };
            let dir = e.path();
            let text = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
            let cgroup = text("cgroup").unwrap_or_default();
            let session = cgroup.contains(&ours).then(|| session_of(&cgroup, &ours)).flatten();
            let Some(status) = text("status") else { continue };
            let Some(name) = text("comm").map(|c| c.trim().to_string()).filter(|c| !c.is_empty())
            else {
                continue;
            };
            let uid = status_field(&status, "Uid")
                .and_then(|v| v.split_whitespace().next()?.parse().ok())
                .unwrap_or(0);
            let io_bytes = text("io")
                .map(|t| {
                    t.lines()
                        .filter_map(|l| {
                            l.strip_prefix("read_bytes:").or_else(|| l.strip_prefix("write_bytes:"))
                        })
                        .filter_map(|v| v.trim().parse::<u64>().ok())
                        .sum()
                })
                .unwrap_or(0);
            out.push(ProcNow {
                pid,
                name,
                uid,
                rss: status_kb(&status, "VmRSS"),
                swap: status_kb(&status, "VmSwap"),
                io_bytes,
                ticks: text("stat").and_then(|t| stat_ticks(&t)).unwrap_or(0),
                session,
            });
        }
        out
    }

    fn owners(&self) -> HashMap<u32, String> {
        std::fs::read_to_string(&self.passwd)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                Some((f.get(2)?.parse().ok()?, f.first()?.to_string()))
            })
            .collect()
    }

    pub fn sample(
        &mut self,
        now: i64,
        host_io_rate: f64,
        who: &dyn Fn(SessionId) -> Option<SessionInfo>,
    ) -> Culprits {
        let info = self.proc_text("meminfo").unwrap_or_default();
        let total = meminfo(&info, "MemTotal").unwrap_or(0);
        let available = meminfo(&info, "MemAvailable").unwrap_or(0);
        let swap_total = meminfo(&info, "SwapTotal").unwrap_or(0);
        let swap_used = swap_total.saturating_sub(meminfo(&info, "SwapFree").unwrap_or(swap_total));
        let mem_used = total.saturating_sub(available);

        let stat = self.proc_text("stat").and_then(|t| host_busy_ticks(&t));
        let cores_total = stat.map_or(1, |s| s.1) as f64;
        let host_cpu_cores = match (stat, self.prev_stat) {
            (Some((busy, _)), Some((at, before))) if now > at => {
                Some(((busy - before).max(0.0) / self.hz) / ((now - at) as f64 / 1000.0))
            }
            _ => None,
        };
        if let Some((busy, _)) = stat {
            self.prev_stat = Some((now, busy));
        }

        let slices = self.read_slices();
        let procs = self.read_procs();
        let owners = self.owners();

        let mut sessions: Vec<Seen> = Vec::new();
        let mut next_slices = HashMap::new();
        for (id, s) in slices {
            let rates =
                self.prev_slices.get(&id).filter(|(at, _, _)| now > *at).map(|(at, io, cpu)| {
                    let secs = (now - at) as f64 / 1000.0;
                    (
                        s.io_bytes.unwrap_or(0).saturating_sub(*io) as f64 / secs,
                        (s.cpu_usec.saturating_sub(*cpu) as f64 / 1e6) / secs,
                    )
                });
            next_slices.insert(id, (now, s.io_bytes.unwrap_or(0), s.cpu_usec));
            sessions.push((id, s, rates));
        }
        self.prev_slices = next_slices;

        let mut proc_rates: HashMap<u32, (f64, f64)> = HashMap::new();
        let mut next_procs = HashMap::new();
        for p in &procs {
            if let Some((at, io, ticks)) =
                self.prev_procs.get(&p.pid).filter(|(at, _, _)| now > *at)
            {
                let secs = (now - at) as f64 / 1000.0;
                proc_rates.insert(
                    p.pid,
                    (
                        p.io_bytes.saturating_sub(*io) as f64 / secs,
                        (p.ticks.saturating_sub(*ticks) as f64 / self.hz) / secs,
                    ),
                );
            }
            next_procs.insert(p.pid, (now, p.io_bytes, p.ticks));
        }
        self.prev_procs = next_procs;
        for (id, s, rates) in sessions.iter_mut() {
            if s.io_bytes.is_none()
                && let Some(r) = rates.as_mut()
            {
                r.0 = procs
                    .iter()
                    .filter(|p| p.session == Some(*id))
                    .filter_map(|p| proc_rates.get(&p.pid))
                    .map(|x| x.0)
                    .sum();
            }
        }
        let procs: Vec<ProcNow> = procs.into_iter().filter(|p| p.session.is_none()).collect();

        let session_contributor = |id: SessionId, s: &SliceNow, share: f32, value: String| {
            let who = who(id);
            let short: String = id.0.simple().to_string().chars().take(8).collect();
            Contributor {
                kind: ContributorKind::Session,
                session_id: Some(id),
                title: who.as_ref().map(|w| w.title.clone()).unwrap_or_default(),
                project: who.as_ref().map(|w| w.project.clone()).unwrap_or_default(),
                issue: who.as_ref().and_then(|w| w.issue),
                name: short,
                pid: None,
                owner: String::new(),
                share,
                value_text: value,
                detail: slice_detail(s),
            }
        };
        let grouped = |f: &dyn Fn(&ProcNow) -> f64| -> Vec<(String, u32, u32, f64)> {
            let mut by: HashMap<&str, (u32, u32, f64, f64)> = HashMap::new();
            for p in &procs {
                let v = f(p);
                let e = by.entry(&p.name).or_insert((p.pid, p.uid, 0.0, f64::MIN));
                if v > e.3 {
                    e.0 = p.pid;
                    e.1 = p.uid;
                    e.3 = v;
                }
                e.2 += v;
            }
            by.into_iter().map(|(n, (pid, uid, sum, _))| (n.to_string(), pid, uid, sum)).collect()
        };
        let process_contributor =
            |name: String, pid: u32, uid: u32, share: f32, value: String| Contributor {
                kind: ContributorKind::Process,
                session_id: None,
                title: String::new(),
                project: String::new(),
                issue: None,
                name: if pid == std::process::id() { agentbench_core::areas::SERVER_PROCESS.to_string() } else { name },
                pid: Some(pid),
                owner: owners.get(&uid).cloned().unwrap_or_else(|| uid.to_string()),
                share,
                value_text: value,
                detail: String::new(),
            };
        let share =
            |v: f64, whole: f64| if whole > 0.0 { (v / whole).clamp(0.0, 1.0) as f32 } else { 0.0 };

        let mut out = Culprits::default();
        let mut add = |area: PressureArea, mut all: Vec<Contributor>, of: String| {
            let ours = all.iter().filter(|c| c.is_session()).map(|c| c.share).sum::<f32>().min(1.0);
            all.retain(|c| c.share > 0.0);
            all.sort_by(|a, b| b.share.total_cmp(&a.share));
            all.truncate(3);
            out.by.insert(area, Ranked { top: all, ours, of });
        };

        let mem_whole = (mem_used + swap_used) as f64;
        if total > 0 {
            let mut all: Vec<Contributor> = sessions
                .iter()
                .map(|(id, s, _)| {
                    session_contributor(
                        *id,
                        s,
                        share((s.memory + s.swap) as f64, mem_whole),
                        compact_bytes(s.memory + s.swap),
                    )
                })
                .collect();
            all.extend(grouped(&|p| (p.rss + p.swap) as f64).into_iter().map(
                |(n, pid, uid, v)| {
                    process_contributor(n, pid, uid, share(v, mem_whole), compact_bytes(v as u64))
                },
            ));
            add(PressureArea::Memory, all, format!("{} used", compact_bytes(mem_used + swap_used)));
        }
        if swap_used > 0 {
            let whole = swap_used as f64;
            let mut all: Vec<Contributor> = sessions
                .iter()
                .map(|(id, s, _)| {
                    session_contributor(*id, s, share(s.swap as f64, whole), compact_bytes(s.swap))
                })
                .collect();
            all.extend(grouped(&|p| p.swap as f64).into_iter().map(|(n, pid, uid, v)| {
                process_contributor(n, pid, uid, share(v, whole), compact_bytes(v as u64))
            }));
            add(PressureArea::Swap, all, format!("{} swapped", compact_bytes(swap_used)));
        }
        let session_io: f64 = sessions.iter().filter_map(|s| s.2).map(|r| r.0).sum();
        let process_io: f64 =
            procs.iter().filter_map(|p| proc_rates.get(&p.pid)).map(|r| r.0).sum();
        if sessions.iter().any(|s| s.2.is_some()) || !proc_rates.is_empty() {
            let whole = host_io_rate.max(session_io + process_io);
            let mut all: Vec<Contributor> = sessions
                .iter()
                .filter_map(|(id, s, r)| {
                    r.map(|r| session_contributor(*id, s, share(r.0, whole), rate_text(r.0)))
                })
                .collect();
            all.extend(grouped(&|p| proc_rates.get(&p.pid).map_or(0.0, |r| r.0)).into_iter().map(
                |(n, pid, uid, v)| process_contributor(n, pid, uid, share(v, whole), rate_text(v)),
            ));
            add(PressureArea::Io, all, format!("{} total", rate_text(whole)));

            let cpu_whole = cores_total;
            let busy = host_cpu_cores.unwrap_or(0.0);
            let mut all: Vec<Contributor> = sessions
                .iter()
                .filter_map(|(id, s, r)| {
                    r.map(|r| session_contributor(*id, s, share(r.1, cpu_whole), cores_text(r.1)))
                })
                .collect();
            all.extend(grouped(&|p| proc_rates.get(&p.pid).map_or(0.0, |r| r.1)).into_iter().map(
                |(n, pid, uid, v)| {
                    process_contributor(n, pid, uid, share(v, cpu_whole), cores_text(v))
                },
            ));
            add(PressureArea::Cpu, all, format!("{busy:.1} of {} cores busy", cores_total as u32));
        }
        out
    }
}

fn slice_detail(s: &SliceNow) -> String {
    let mut parts = Vec::new();
    if s.peak > 0 {
        parts.push(format!("peak {}", compact_bytes(s.peak)));
    }
    for (name, v) in [("mem", s.memory_psi), ("io", s.io_psi), ("cpu", s.cpu_psi)] {
        if let Some(v) = v {
            parts.push(format!("{name} stall {v:.0}%"));
        }
    }
    parts.join(", ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::tests::fake_proc;

    const GIB: u64 = 1 << 30;
    const IDS: [&str; 4] = [
        "00000000000040008000000000000a01",
        "00000000000040008000000000000a02",
        "00000000000040008000000000000a03",
        "00000000000040008000000000000a04",
    ];

    fn slice(dir: &Path, n: usize, memory: u64, swap: u64, io: u64, cpu_usec: u64) {
        let name = format!("{}-{}.slice", agent_core::cap::root_slice(), IDS[n]);
        fake_proc(
            dir,
            &[
                (&format!("{name}/memory.current"), &memory.to_string()),
                (&format!("{name}/memory.swap.current"), &swap.to_string()),
                (&format!("{name}/memory.peak"), &(memory * 2).to_string()),
                (
                    &format!("{name}/io.stat"),
                    &format!(
                        "8:0 rbytes={} wbytes={} rios=1 wios=1\n259:0 rbytes=0 wbytes={} rios=0 wios=0\n",
                        io / 2,
                        io / 4,
                        io / 4
                    ),
                ),
                (&format!("{name}/cpu.stat"), &format!("usage_usec {cpu_usec}\nuser_usec 1\n")),
                (
                    &format!("{name}/memory.pressure"),
                    "some avg10=4.00 avg60=1.00 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
                ),
                (
                    &format!("{name}/io.pressure"),
                    "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
                ),
                (
                    &format!("{name}/cpu.pressure"),
                    "some avg10=2.00 avg60=0.00 avg300=0.00 total=0\n",
                ),
            ],
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn proc(
        root: &Path,
        pid: u32,
        name: &str,
        uid: u32,
        rss_kb: u64,
        swap_kb: u64,
        io: u64,
        ticks: u64,
        cgroup: &str,
    ) {
        fake_proc(
            root,
            &[
                (&format!("{pid}/comm"), &format!("{name}\n")),
                (
                    &format!("{pid}/status"),
                    &format!(
                        "Name:\t{name}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nVmRSS:\t{rss_kb} kB\nVmSwap:\t{swap_kb} kB\n"
                    ),
                ),
                (
                    &format!("{pid}/io"),
                    &format!("rchar: 1\nread_bytes: {}\nwrite_bytes: {}\n", io / 2, io / 2),
                ),
                (
                    &format!("{pid}/stat"),
                    &format!(
                        "{pid} ({name}) S 1 1 1 0 -1 0 0 0 0 0 {} {} 0 0 20 0 1 0 1 1 1\n",
                        ticks / 2,
                        ticks - ticks / 2
                    ),
                ),
                (&format!("{pid}/cgroup"), &format!("0::{cgroup}\n")),
            ],
        );
    }

    pub(crate) fn host(root: &Path, busy: u64) {
        fake_proc(
            root,
            &[
                (
                    "meminfo",
                    &format!(
                        "MemTotal: {} kB\nMemAvailable: {} kB\nSwapTotal: {} kB\nSwapFree: {} kB\n",
                        64 * GIB / KB,
                        24 * GIB / KB,
                        32 * GIB / KB,
                        24 * GIB / KB
                    ),
                ),
                (
                    "stat",
                    &format!(
                        "cpu  {busy} 0 0 100000 0 0 0 0\ncpu0 1 0 0 1 0 0 0 0\ncpu1 1 0 0 1 0 0 0 0\ncpu2 1 0 0 1 0 0 0 0\ncpu3 1 0 0 1 0 0 0 0\n"
                    ),
                ),
            ],
        );
    }

    struct Rig {
        dir: tempfile::TempDir,
    }

    impl Rig {
        fn new() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            fake_proc(
                dir.path(),
                &[(
                    "etc/passwd",
                    "root:x:0:0::/root:/bin/sh\nkieran:x:1000:1000::/home/kieran:/bin/sh\n",
                )],
            );
            Rig { dir }
        }
        fn cg(&self) -> PathBuf {
            self.dir.path().join("cg")
        }
        fn proc(&self) -> PathBuf {
            self.dir.path().join("proc")
        }
        fn attribution(&self) -> Attribution {
            std::fs::create_dir_all(self.cg()).unwrap();
            Attribution::at(&self.cg(), &self.proc(), &self.dir.path().join("etc/passwd"), 100.0)
        }
    }

    fn who(s: SessionId) -> Option<SessionInfo> {
        let n = IDS.iter().position(|i| *i == s.0.simple().to_string())?;
        Some(SessionInfo {
            title: format!("Title {n}"),
            project: "proj".into(),
            issue: Some(2000 + n as i64),
        })
    }

    fn two_samples(rig: &Rig, f: impl Fn(&Rig, u64)) -> Culprits {
        let mut a = rig.attribution();
        f(rig, 0);
        a.sample(0, 0.0, &who);
        f(rig, 1);
        a.sample(10_000, 100.0 * 1_048_576.0, &who)
    }

    #[test]
    fn memory_names_the_session_with_the_largest_share_of_the_hosts_use() {
        let rig = Rig::new();
        let c = two_samples(&rig, |r, _| {
            host(&r.proc(), 0);
            slice(&r.cg(), 0, 14 * GIB, 0, 0, 0);
            slice(&r.cg(), 1, 6 * GIB, 0, 0, 0);
            slice(&r.cg(), 2, 2 * GIB, 0, 0, 0);
            proc(&r.proc(), 77, "firefox", 1000, 1024 * 1024, 0, 0, 0, "/user.slice/app.slice");
        });
        let mem = c.get(PressureArea::Memory).unwrap();
        assert_eq!(mem.of, "48G used");
        let names: Vec<_> = mem.top.iter().map(|t| (t.issue, t.value_text.clone())).collect();
        assert_eq!(
            names,
            vec![
                (Some(2000), "14G".into()),
                (Some(2001), "6.0G".into()),
                (Some(2002), "2.0G".into())
            ]
        );
        assert!((mem.top[0].share - 14.0 / 48.0).abs() < 1e-4, "{}", mem.top[0].share);
        assert_eq!(mem.top[0].title, "Title 0");
        assert!(
            mem.top[0].detail.contains("peak 28G") && mem.top[0].detail.contains("mem stall 4%"),
            "{}",
            mem.top[0].detail
        );
    }

    #[test]
    fn only_the_top_three_are_named_and_a_session_below_the_next_one_is_not() {
        let rig = Rig::new();
        let c = two_samples(&rig, |r, _| {
            host(&r.proc(), 0);
            slice(&r.cg(), 0, 5 * GIB, 0, 0, 0);
            slice(&r.cg(), 1, 4 * GIB, 0, 0, 0);
            slice(&r.cg(), 2, 3 * GIB, 0, 0, 0);
            slice(&r.cg(), 3, 2 * GIB, 0, 0, 0);
        });
        let top = &c.get(PressureArea::Memory).unwrap().top;
        assert_eq!(top.iter().filter(|t| t.is_session()).count(), 3);
        assert!(top.iter().all(|t| t.issue != Some(2003)));
        assert!(top.windows(2).all(|w| w[0].share >= w[1].share));
    }

    #[test]
    fn io_and_cpu_use_the_rate_between_two_samples() {
        let rig = Rig::new();
        let c = two_samples(&rig, |r, n| {
            host(&r.proc(), 3000 * n);
            slice(&r.cg(), 0, GIB, 0, 10 * 1_048_576 * 10 * n, 20_000_000 * n);
            slice(&r.cg(), 1, GIB, 0, 60 * 1_048_576 * 10 * n, 5_000_000 * n);
            slice(&r.cg(), 2, GIB, 0, 5 * 1_048_576 * 10 * n, 0);
        });
        let io = c.get(PressureArea::Io).unwrap();
        assert_eq!(io.top[0].issue, Some(2001));
        assert_eq!(io.top[0].value_text, "60MB/s");
        assert!((io.top[0].share - 0.6).abs() < 1e-3, "{}", io.top[0].share);
        let cpu = c.get(PressureArea::Cpu).unwrap();
        assert_eq!(cpu.top[0].issue, Some(2000));
        assert_eq!(cpu.top[0].value_text, "2.0 cores");
        assert!((cpu.top[0].share - 0.5).abs() < 1e-3);
        assert_eq!(cpu.of, "3.0 of 4 cores busy");
    }

    #[test]
    fn a_process_outside_our_slices_is_named_when_sessions_explain_little() {
        let rig = Rig::new();
        let c = two_samples(&rig, |r, _| {
            host(&r.proc(), 0);
            slice(&r.cg(), 0, GIB, 0, 0, 0);
            proc(
                &r.proc(),
                4242,
                "glm-server",
                1000,
                25 * GIB / KB,
                0,
                0,
                0,
                "/user.slice/user-1000.slice/app.slice",
            );
            proc(
                &r.proc(),
                99,
                "worker-build",
                1000,
                8 * GIB / KB,
                0,
                0,
                0,
                &format!(
                    "/user.slice/{}-{}.slice/run.scope",
                    agent_core::cap::root_slice(),
                    IDS[0]
                ),
            );
        });
        let mem = c.get(PressureArea::Memory).unwrap();
        let top = &mem.top[0];
        assert_eq!(
            (top.kind, top.name.as_str(), top.pid, top.owner.as_str()),
            (ContributorKind::Process, "glm-server", Some(4242), "kieran")
        );
        assert!(top.share > 0.5);
        assert!(mem.ours < 0.1, "{}", mem.ours);
        assert!(
            mem.top.iter().all(|t| t.name != "worker-build"),
            "a process in a session slice is the session's, not another"
        );
    }

    #[test]
    fn processes_of_one_name_add_up() {
        let rig = Rig::new();
        let c = two_samples(&rig, |r, _| {
            host(&r.proc(), 0);
            proc(&r.proc(), 10, "chrome", 1000, 4 * GIB / KB, 0, 0, 0, "/x");
            proc(&r.proc(), 11, "chrome", 1000, 3 * GIB / KB, 0, 0, 0, "/x");
        });
        let top = &c.get(PressureArea::Memory).unwrap().top[0];
        assert_eq!(
            (top.name.as_str(), top.pid, top.value_text.as_str()),
            ("chrome", Some(10), "7.0G")
        );
    }

    #[test]
    fn a_session_without_a_slice_file_or_with_no_rate_yet_is_left_out_of_io() {
        let rig = Rig::new();
        let mut a = rig.attribution();
        host(&rig.proc(), 0);
        slice(&rig.cg(), 0, GIB, 0, 1000, 0);
        let first = a.sample(0, 0.0, &who);
        assert!(first.get(PressureArea::Io).is_none());
        assert!(first.get(PressureArea::Memory).is_some());
    }

    #[test]
    fn a_slice_without_the_io_controller_takes_the_io_of_its_own_processes() {
        let rig = Rig::new();
        let cgroup = format!("/u/{}-{}.slice/run.scope", agent_core::cap::root_slice(), IDS[1]);
        let c = two_samples(&rig, |r, n| {
            host(&r.proc(), 0);
            slice(&r.cg(), 0, GIB, 0, 0, 0);
            slice(&r.cg(), 1, GIB, 0, 0, 0);
            for i in [0, 1] {
                let name = format!("{}-{}.slice", agent_core::cap::root_slice(), IDS[i]);
                std::fs::remove_file(r.cg().join(name).join("io.stat")).unwrap();
            }
            proc(&r.proc(), 50, "dd", 1000, 100, 0, 80 * 1_048_576 * 10 * n, 0, &cgroup);
            proc(&r.proc(), 51, "rsync", 1000, 100, 0, 20 * 1_048_576 * 10 * n, 0, "/x");
        });
        let io = c.get(PressureArea::Io).unwrap();
        assert_eq!(io.top[0].issue, Some(2001));
        assert_eq!(io.top[0].value_text, "80MB/s");
        assert!(io.top.iter().any(|t| t.name == "rsync" && !t.is_session()));
        assert!(io.top.iter().all(|t| t.name != "dd"));
    }
}
