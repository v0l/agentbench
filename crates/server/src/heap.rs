use std::time::Duration;

pub const TRIM_EVERY: Duration = Duration::from_secs(60);

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn limit_arenas() {
    const M_ARENA_MAX: libc::c_int = -8;
    unsafe {
        libc::mallopt(M_ARENA_MAX, 4);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_arenas() {}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn give_back() -> bool {
    unsafe { libc::malloc_trim(0) == 1 }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn give_back() -> bool {
    false
}

pub fn resident_anon_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|l| l.strip_prefix("RssAnon:"))?.trim().trim_end_matches("kB").trim().parse().ok()
}

pub fn spawn_trim() {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(TRIM_EVERY).await;
            let before = resident_anon_kb();
            let _ = tokio::task::spawn_blocking(|| crate::jobs::timed("heap trim", give_back)).await;
            if let (Some(before), Some(after)) = (before, resident_anon_kb())
                && before.saturating_sub(after) > 256 * 1024
            {
                tracing::info!("returned {} MB of freed memory to the system", (before - after) / 1024);
            }
        }
    });
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;

    fn churn() -> Vec<Vec<u8>> {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    let mut kept = Vec::new();
                    for i in 0..4000 {
                        let block = vec![1u8; 100_000];
                        if i % 10 == 0 {
                            kept.push(vec![2u8; 64]);
                        }
                        drop(block);
                    }
                    let mut spread: Vec<Vec<u8>> = (0..4000).map(|_| vec![3u8; 50_000]).collect();
                    let mut keep = 0;
                    spread.retain(|_| {
                        keep += 1;
                        keep % 50 == 0
                    });
                    kept.extend(spread);
                    kept
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    }

    #[test]
    fn giving_back_freed_memory_lowers_the_resident_size() {
        let kept = churn();
        let before = resident_anon_kb().unwrap();
        assert!(give_back());
        let after = resident_anon_kb().unwrap();
        eprintln!("resident before {before} kB, after {after} kB, kept {}", kept.len());
        assert!(after + 20_000 < before, "before {before} kB, after {after} kB");
    }
}
