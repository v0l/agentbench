use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use crate::secrets::Secrets;
use crate::{Event, Io};

pub const EVERY: Duration = Duration::from_millis(500);
const KEEP: usize = agent_call::TAIL_LINES * agent_call::TAIL_COLUMNS * 16;

tokio::task_local! {
    pub(crate) static CALL: (String, String);
}

#[derive(Default)]
pub(crate) struct Buffer(Mutex<(Vec<u8>, bool)>);

impl Buffer {
    pub(crate) fn push(&self, bytes: &[u8]) {
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        kept.0.extend_from_slice(bytes);
        if kept.0.len() > KEEP * 2 {
            let from = kept.0.len() - KEEP;
            kept.0.drain(..from);
            kept.1 = true;
        }
    }

    pub(crate) fn text(&self) -> String {
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let text = String::from_utf8_lossy(&kept.0);
        if kept.1 { after_first_line(&text).to_string() } else { recent(&text).to_string() }
    }
}

fn after_first_line(text: &str) -> &str {
    text.split_once(['\n', '\r']).map_or("", |(_, rest)| rest)
}

pub(crate) fn recent(text: &str) -> &str {
    if text.len() <= KEEP {
        return text;
    }
    let mut from = text.len() - KEEP;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    after_first_line(&text[from..])
}

pub(crate) async fn streamed<T, S>(
    io: &dyn Io,
    secrets: &Secrets,
    session: &str,
    mut source: impl FnMut() -> S,
    work: impl Future<Output = T>,
) -> T
where
    S: Future<Output = Option<String>>,
{
    let Ok((call_id, name)) = CALL.try_with(Clone::clone) else { return work.await };
    let mut work = std::pin::pin!(work);
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + EVERY, EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut shown = String::new();
    loop {
        let done = tokio::select! {
            biased;
            done = &mut work => Some(done),
            _ = ticks.tick() => None,
        };
        if (done.is_none() || !shown.is_empty())
            && let Some(text) = source().await
        {
            let text = agent_call::plain(&text);
            let text = match done {
                Some(_) => secrets.scrub(session, &text),
                None => secrets.scrub_live(session, &text),
            };
            let tail = agent_call::tail(&text);
            if tail != shown {
                shown.clone_from(&tail);
                io.emit(Event::ToolOutput { call_id: call_id.clone(), name: name.clone(), tail });
            }
        }
        if let Some(done) = done {
            return done;
        }
    }
}
