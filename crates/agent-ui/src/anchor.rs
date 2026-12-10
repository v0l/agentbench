const HOLD_FRAMES: u8 = 30;
const SUBPIXEL: f32 = 0.5;

pub fn at_end(offset: f32, view: f32, content: f32) -> bool {
    offset + view >= content - SUBPIXEL
}

pub fn keeps_following(was: bool, offset: f32, view: f32, content: f32, before: Option<(f32, f32)>) -> bool {
    if at_end(offset, view, content) {
        return true;
    }
    let Some((prev_content, prev_view)) = before else { return false };
    was && content > prev_content && at_end(offset, prev_view, prev_content)
}

#[derive(Default)]
pub struct Anchor {
    pub following: bool,
    pub last_size: Option<(f32, f32)>,
    top: Option<(i64, f32)>,
    hold: Option<(i64, f32, u8)>,
    view_top: f32,
    found: Option<(i64, f32)>,
    wanted_y: Option<f32>,
    remeasured: u32,
    width: f32,
}

impl Anchor {
    pub fn top(&self) -> Option<(i64, f32)> {
        self.top
    }

    pub fn holding(&self) -> bool {
        self.hold.is_some()
    }

    pub fn keep_on(&mut self, id: i64, offset: f32) {
        self.hold = Some((id, offset, 0));
    }

    pub fn width_changed(&mut self, width: f32) -> bool {
        let changed = self.width != 0.0 && (self.width - width).abs() > 0.01;
        self.width = width;
        changed
    }

    pub fn start(&mut self, resized: bool, view_top: f32) {
        self.view_top = view_top;
        self.found = None;
        self.wanted_y = None;
        self.remeasured = 0;
        if resized
            && self.hold.is_none()
            && let Some((id, off)) = self.top
        {
            self.hold = Some((id, off, 0));
        }
    }

    pub fn see(&mut self, id: i64, y: f32, height: f32) {
        if self.found.is_none() && y + height > self.view_top {
            self.found = Some((id, self.view_top - y));
        }
        if self.hold.is_some_and(|h| h.0 == id) {
            self.wanted_y = Some(y);
        }
    }

    pub fn remeasured(&mut self) {
        self.remeasured += 1;
    }

    pub fn finish(&mut self, offset: f32, following: bool) -> (Option<f32>, bool) {
        let mut shift = None;
        let mut repaint = false;
        if let Some((id, off, n)) = self.hold {
            let wanted = self.wanted_y.map(|y| (offset + y - self.view_top + off).max(0.0));
            let off_by = wanted.map_or(0.0, |w| (w - offset).abs());
            if off_by > 0.5 {
                shift = wanted;
            }
            repaint = (off_by > 0.5 || self.remeasured > 0) && n < HOLD_FRAMES && !following;
            self.hold = repaint.then_some((id, off, n + 1));
        }
        if self.hold.is_none() {
            self.top = self.found;
        }
        (shift, repaint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_that_grows_below_a_following_view_keeps_it_following() {
        let before = Some((1000.0, 400.0));
        assert!(keeps_following(true, 600.0, 400.0, 1020.0, before));
    }

    #[test]
    fn a_view_the_user_scrolled_up_does_not_snap_back_when_content_grows() {
        let before = Some((1000.0, 400.0));
        assert!(!keeps_following(false, 560.0, 400.0, 1020.0, before));
        assert!(!keeps_following(true, 560.0, 400.0, 1020.0, before));
    }

    #[test]
    fn content_that_did_not_grow_is_judged_by_the_end_alone() {
        let before = Some((1000.0, 400.0));
        assert!(!keeps_following(true, 590.0, 400.0, 1000.0, before));
        assert!(keeps_following(false, 600.0, 400.0, 1000.0, before));
    }

    #[test]
    fn the_first_frame_has_no_history_and_trusts_the_end_alone() {
        assert!(!keeps_following(true, 0.0, 400.0, 1000.0, None));
        assert!(at_end(600.0, 400.0, 1000.0));
    }
}
