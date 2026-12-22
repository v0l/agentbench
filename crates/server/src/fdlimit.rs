#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raised {
    pub soft_before: u64,
    pub soft_after: u64,
    pub hard: u64,
}

#[cfg(unix)]
pub fn raise_soft_limit() -> Option<Raised> {
    let mut current = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut current) } != 0 {
        return None;
    }
    let before = current.rlim_cur;
    let hard = current.rlim_max;
    if current.rlim_cur >= current.rlim_max {
        return Some(Raised { soft_before: before, soft_after: before, hard });
    }
    let wanted = libc::rlimit { rlim_cur: current.rlim_max, rlim_max: current.rlim_max };
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &wanted) } != 0 {
        return Some(Raised { soft_before: before, soft_after: before, hard });
    }
    let mut now = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    let after = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut now) } == 0 {
        now.rlim_cur
    } else {
        before
    };
    Some(Raised { soft_before: before, soft_after: after, hard })
}

#[cfg(not(unix))]
pub fn raise_soft_limit() -> Option<Raised> {
    None
}

pub fn raise_and_log() {
    raise_logging(true);
}

pub fn raise_quietly() {
    raise_logging(false);
}

fn raise_logging(announce_raise: bool) {
    match raise_soft_limit() {
        Some(r) if r.soft_after > r.soft_before => {
            if announce_raise {
                tracing::info!(
                    "open file soft limit raised from {} to {} (hard {})",
                    r.soft_before,
                    r.soft_after,
                    r.hard
                )
            }
        }
        Some(r) if r.soft_after < r.hard => {
            tracing::warn!("open file soft limit stays at {} (hard {})", r.soft_after, r.hard)
        }
        _ => {}
    }
}

pub fn watch_descriptors() {
    agent_core::fds::reserve();
    if let Ok(now) = agent_core::fds::read_self() {
        tracing::info!("descriptors at start: {}", now.line());
    }
    #[cfg(target_os = "linux")]
    tokio::spawn(async move {
        let mut trend = agent_core::fds::Trend::default();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            let Ok(now) = agent_core::fds::read_self() else { continue };
            tracing::info!("descriptors: {}", now.line());
            if let Some(w) = trend.observe(&now) {
                tracing::warn!(
                    "descriptors: headroom {} is below the {} the process grew in one step: {}",
                    w.headroom,
                    w.biggest_step,
                    now.line()
                );
            }
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const CHILD: &str = "AGENTBENCH_FDLIMIT_CHILD";

    fn limits() -> (u64, u64) {
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) };
        (l.rlim_cur, l.rlim_max)
    }

    #[test]
    fn soft_limit_is_raised_to_the_hard_limit() {
        if std::env::var(CHILD).is_ok() {
            let (_, hard) = limits();
            let low = libc::rlimit { rlim_cur: 256.min(hard), rlim_max: hard };
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
            let raised = raise_soft_limit().expect("limits readable");
            let (soft, hard_after) = limits();
            assert_eq!(soft, hard_after);
            assert_eq!(soft, hard);
            assert_eq!(raised.soft_after, hard);
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "fdlimit::tests::soft_limit_is_raised_to_the_hard_limit",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
