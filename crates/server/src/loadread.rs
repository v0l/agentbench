#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTicks {
    pub busy: u64,
    pub total: u64,
}

pub fn linux_cpu_ticks(text: &str) -> Option<CpuTicks> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let f: Vec<u64> = line.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    if f.len() < 4 {
        return None;
    }
    let total: u64 = f.iter().take(8).sum();
    let idle = f[3] + f.get(4).copied().unwrap_or(0);
    Some(CpuTicks { busy: total.saturating_sub(idle), total })
}

pub fn busy_between(prev: CpuTicks, now: CpuTicks) -> Option<f32> {
    let total = now.total.checked_sub(prev.total).filter(|t| *t > 0)?;
    let busy = now.busy.saturating_sub(prev.busy);
    Some((busy as f32 * 100.0 / total as f32).clamp(0.0, 100.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

pub fn windows_cpu_ticks(t: WindowsTimes) -> CpuTicks {
    let total = t.kernel + t.user;
    CpuTicks { busy: total.saturating_sub(t.idle), total }
}

pub fn windows_disk_busy(idle_before: u64, idle_after: u64, elapsed_100ns: u64) -> Option<f32> {
    if elapsed_100ns == 0 {
        return None;
    }
    let idle = idle_after.checked_sub(idle_before)?;
    Some((100.0 - idle as f32 * 100.0 / elapsed_100ns as f32).clamp(0.0, 100.0))
}

pub fn macos_available_bytes(vm_stat: &str) -> Option<u64> {
    let first = vm_stat.lines().next()?;
    let page: u64 = first.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
    let pages = |key: &str| -> Option<u64> {
        let line = vm_stat.lines().find(|l| l.starts_with(key))?;
        line.split(':').nth(1)?.trim().trim_end_matches('.').parse().ok()
    };
    let free = pages("Pages free")?;
    let inactive = pages("Pages inactive")?;
    let speculative = pages("Pages speculative").unwrap_or(0);
    Some((free + inactive + speculative) * page)
}

pub fn macos_swap_usage(text: &str) -> Option<(u64, u64)> {
    let value = |key: &str| -> Option<u64> {
        let rest = text.split(key).nth(1)?.trim_start_matches([' ', '=']).trim_start();
        let token = rest.split_whitespace().next()?;
        let (number, unit) = token.split_at(token.len() - 1);
        let n: f64 = number.parse().ok()?;
        let scale = match unit {
            "K" => 1024.0,
            "M" => 1024.0 * 1024.0,
            "G" => 1024.0 * 1024.0 * 1024.0,
            _ => return None,
        };
        Some((n * scale) as u64)
    };
    Some((value("total")?, value("used")?))
}

pub fn macos_cpu_ticks(user: u64, system: u64, idle: u64, nice: u64) -> CpuTicks {
    let total = user + system + idle + nice;
    CpuTicks { busy: total.saturating_sub(idle), total }
}

pub fn macos_swap_counts(vm_stat: &str) -> Option<(u64, u64)> {
    let get = |key: &str| -> Option<u64> {
        let line = vm_stat.lines().find(|l| l.starts_with(key))?;
        line.split(':').nth(1)?.trim().trim_end_matches('.').parse().ok()
    };
    Some((get("Swapins")?, get("Swapouts")?))
}

pub fn macos_memsize(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskTotal {
    pub name: String,
    pub busy_ms: u64,
}

pub fn macos_disk_totals(ioreg: &str) -> Vec<DiskTotal> {
    let stat = |line: &str, key: &str| -> Option<u64> {
        let rest = line.split(&format!("\"{key}\"=")).nth(1)?;
        rest.split([',', '}']).next()?.trim().parse().ok()
    };
    let mut out = Vec::new();
    for block in ioreg.split("+-o IOBlockStorageDriver").skip(1) {
        let total = block.lines().find_map(|l| {
            let l = l.split_once("\"Statistics\" = ")?.1;
            Some(stat(l, "Total Time (Read)")? + stat(l, "Total Time (Write)")?)
        });
        let name = block.lines().find_map(|l| {
            let v = l.trim_start().strip_prefix("+-o ")?;
            let media = v.split_once("  <class IOMedia")?.0;
            Some(media.to_string())
        });
        if let (Some(ns), Some(name)) = (total, name) {
            if name.to_lowercase().contains("disk image") {
                continue;
            }
            out.push(DiskTotal { name, busy_ms: ns / 1_000_000 });
        }
    }
    out
}

pub fn macos_memory(vm_stat: &str, swapusage: &str, memsize: &str) -> agentbench_core::PressureReadings {
    let (swap_total, swap_used) = match macos_swap_usage(swapusage) {
        Some((total, used)) => (Some(total), Some(used)),
        None => (None, None),
    };
    let mem_available = macos_available_bytes(vm_stat);
    agentbench_core::PressureReadings {
        known: mem_available.is_some(),
        mem_available,
        mem_total: macos_memsize(memsize),
        swap_total,
        swap_used,
        ..Default::default()
    }
}

pub fn windows_busy_ms(query_time: i64, idle_time: i64) -> u64 {
    (query_time - idle_time).max(0) as u64 / 10_000
}

pub fn proc_meminfo_total(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}
