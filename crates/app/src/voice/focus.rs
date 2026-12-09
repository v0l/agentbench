use std::sync::Arc;

pub trait FocusHandle: Send + Sync {
    fn request(&self);
    fn abandon(&self);
}

pub struct SystemFocus;

impl FocusHandle for SystemFocus {
    fn request(&self) {
        super::audio_focus_system(true);
    }

    fn abandon(&self) {
        super::audio_focus_system(false);
    }
}

pub struct Focus {
    handle: Arc<dyn FocusHandle>,
    held: bool,
}

impl Default for Focus {
    fn default() -> Self {
        Self::with(Arc::new(SystemFocus))
    }
}

impl Focus {
    pub fn with(handle: Arc<dyn FocusHandle>) -> Self {
        Self { handle, held: false }
    }

    pub fn set(&mut self, want: bool) {
        if want == self.held {
            return;
        }
        self.held = want;
        if want {
            self.handle.request();
        } else {
            self.handle.abandon();
        }
    }

    pub fn held(&self) -> bool {
        self.held
    }
}

impl Drop for Focus {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadsetAction {
    CutReading,
    Toggle,
    Ignore,
}

pub fn headset_action(in_supervisor_chat: bool, reading: bool, listening: bool) -> HeadsetAction {
    if !in_supervisor_chat {
        HeadsetAction::Ignore
    } else if reading && !listening {
        HeadsetAction::CutReading
    } else {
        HeadsetAction::Toggle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

    #[derive(Default)]
    struct Fake {
        taken: AtomicU32,
        given: AtomicU32,
        open: AtomicI32,
    }

    impl FocusHandle for Fake {
        fn request(&self) {
            self.taken.fetch_add(1, Ordering::SeqCst);
            self.open.fetch_add(1, Ordering::SeqCst);
        }

        fn abandon(&self) {
            self.given.fetch_add(1, Ordering::SeqCst);
            self.open.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn focus_is_taken_once_and_given_back_once() {
        let fake = Arc::new(Fake::default());
        let mut f = Focus::with(fake.clone());
        f.set(false);
        f.set(true);
        f.set(true);
        assert_eq!(fake.taken.load(Ordering::SeqCst), 1);
        f.set(false);
        f.set(false);
        assert_eq!(fake.given.load(Ordering::SeqCst), 1);
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn focus_is_not_leaked_on_a_drop() {
        let fake = Arc::new(Fake::default());
        {
            let mut f = Focus::with(fake.clone());
            f.set(true);
            assert_eq!(fake.open.load(Ordering::SeqCst), 1);
        }
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
        let idle = Focus::with(fake.clone());
        drop(idle);
        assert_eq!(fake.given.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_headset_key_cuts_a_reading_or_toggles_a_take() {
        use HeadsetAction::*;
        assert_eq!(headset_action(true, true, false), CutReading);
        assert_eq!(headset_action(true, false, false), Toggle);
        assert_eq!(headset_action(true, false, true), Toggle);
        assert_eq!(headset_action(true, true, true), Toggle);
        assert_eq!(headset_action(false, true, true), Ignore);
    }
}
