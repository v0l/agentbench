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

pub fn proc_meminfo_total(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}
