use std::time::{Duration, Instant};

pub const SLOW_AFTER: Duration = Duration::from_secs(agentbench_core::commands::SLOW_SECS);

pub fn is_slow(took: Duration) -> bool {
    took > SLOW_AFTER
}

pub fn timed<T>(job: &str, run: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = run();
    let took = started.elapsed();
    if is_slow(took) {
        tracing::warn!(job, took_ms = took.as_millis() as u64, slow_after_ms = SLOW_AFTER.as_millis() as u64, rss_anon_mb = crate::heap::resident_anon_kb().unwrap_or_default() / 1024, "periodic job ran slow");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_slow_only_above_the_command_slow_limit() {
        assert!(!is_slow(SLOW_AFTER));
        assert!(is_slow(SLOW_AFTER + Duration::from_millis(1)));
        assert_eq!(timed("fast", || 7), 7);
    }
}
