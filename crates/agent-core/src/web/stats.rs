use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEAD_AFTER: u32 = 5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counts {
    pub ok: u64,
    pub junk: u64,
    pub empty: u64,
    pub failed: u64,
    pub total_ms: u64,
    pub last_error: String,
    pub last_used: u64,
    pub streak: u32,
    pub dead: bool,
}

impl Counts {
    pub fn asked(&self) -> u64 {
        self.ok + self.junk + self.empty + self.failed
    }

    pub fn avg_ms(&self) -> u64 {
        self.total_ms.checked_div(self.asked()).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Junk,
    Empty,
    Failed,
}

#[derive(Default)]
pub struct Stats {
    counts: Mutex<BTreeMap<String, Counts>>,
    alerts: Mutex<Vec<String>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Stats {
    pub fn record(&self, provider: &str, outcome: Outcome, took: Duration, error: &str) {
        let mut all = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let c = all.entry(provider.to_string()).or_default();
        match outcome {
            Outcome::Ok => c.ok += 1,
            Outcome::Junk => c.junk += 1,
            Outcome::Empty => c.empty += 1,
            Outcome::Failed => c.failed += 1,
        }
        c.total_ms += took.as_millis() as u64;
        c.last_used = now();
        if outcome == Outcome::Failed {
            c.last_error = error.to_string();
        }
        let bad = matches!(outcome, Outcome::Failed | Outcome::Junk);
        c.streak = if bad { c.streak + 1 } else { 0 };
        let note = if bad && c.streak >= DEAD_AFTER && !c.dead {
            c.dead = true;
            let why = if outcome == Outcome::Failed { error.to_string() } else { "unrelated results".into() };
            Some(format!("web search: {provider} failed {} searches in a row ({why})", c.streak))
        } else if outcome == Outcome::Ok && c.dead {
            c.dead = false;
            Some(format!("web search: {provider} answers again"))
        } else {
            None
        };
        drop(all);
        if let Some(n) = note {
            self.alerts.lock().unwrap_or_else(|e| e.into_inner()).push(n);
        }
    }

    pub fn snapshot(&self) -> BTreeMap<String, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn take_alerts(&self) -> Vec<String> {
        std::mem::take(&mut *self.alerts.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub fn global() -> &'static Stats {
    static STATS: std::sync::OnceLock<Stats> = std::sync::OnceLock::new();
    STATS.get_or_init(Stats::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_that_keeps_failing_raises_one_alert_and_one_on_recovery() {
        let s = Stats::default();
        let ms = Duration::from_millis(100);
        for _ in 0..DEAD_AFTER + 2 {
            s.record("Brave", Outcome::Failed, ms, "429, rate limited");
        }
        s.record("Bing", Outcome::Junk, ms, "");
        let alerts = s.take_alerts();
        assert_eq!(alerts, ["web search: Brave failed 5 searches in a row (429, rate limited)"]);
        s.record("Brave", Outcome::Ok, ms, "");
        assert_eq!(s.take_alerts(), ["web search: Brave answers again"]);
        let snap = s.snapshot();
        assert_eq!(snap["Brave"].failed, 7);
        assert_eq!(snap["Brave"].ok, 1);
        assert_eq!(snap["Brave"].avg_ms(), 100);
        assert_eq!(snap["Brave"].last_error, "429, rate limited");
        assert_eq!(snap["Bing"].junk, 1);
    }
}
