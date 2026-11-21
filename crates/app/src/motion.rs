//! Palette motion: the entrance streak on show and the selection slide between rows.
//!
//! Both are short and never delay input: the search box takes keys from the first frame. Hiding
//! has no motion. When Windows' "Animate controls and elements inside windows" is off, both are
//! skipped and the palette paints its settled state at once.

use std::time::{Duration, Instant};

/// How long the accent edge takes to draw across the top of the window on show.
pub const ENTRANCE: Duration = Duration::from_millis(70);
/// How long the selection takes to move to its new row.
pub const SLIDE: Duration = Duration::from_millis(50);
/// A selection move longer than this many rows (Page Down, Home, End, a new result list) snaps.
pub const SLIDE_MAX_ROWS: f32 = 3.0;

/// Cubic ease-out on `0..=1`: fast start, settles at the end.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Linear progress of a run that started at `start`, clamped to `0..=1`.
pub fn progress(start: Instant, now: Instant, dur: Duration) -> f32 {
    if dur.is_zero() {
        return 1.0;
    }
    let done = now.saturating_duration_since(start).as_secs_f32() / dur.as_secs_f32();
    done.clamp(0.0, 1.0)
}

/// The two palette motions and whether they run at all.
#[derive(Debug, Clone)]
pub struct Motion {
    pub enabled: bool,
    entrance_start: Option<Instant>,
    slide_from: f32,
    slide_to: f32,
    slide_start: Option<Instant>,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            enabled: true,
            entrance_start: None,
            slide_from: 0.0,
            slide_to: 0.0,
            slide_start: None,
        }
    }
}

impl Motion {
    /// Starts the entrance and puts the selection at `row` without a slide.
    pub fn on_show(&mut self, enabled: bool, row: usize, now: Instant) {
        self.enabled = enabled;
        self.entrance_start = enabled.then_some(now);
        self.snap(row);
    }

    /// How far the entrance has drawn, eased, `0..=1`. `1` once done or when motion is off.
    pub fn entrance(&self, now: Instant) -> f32 {
        match self.entrance_start {
            Some(start) if self.enabled => ease_out(progress(start, now, ENTRANCE)),
            _ => 1.0,
        }
    }

    /// Puts the selection at `row` at once.
    pub fn snap(&mut self, row: usize) {
        self.slide_from = row as f32;
        self.slide_to = row as f32;
        self.slide_start = None;
    }

    /// Moves the selection toward `row`. A new target starts from wherever the selection is drawn
    /// now, so quick repeated presses never jump back.
    pub fn select(&mut self, row: usize, now: Instant) {
        let to = row as f32;
        if to == self.slide_to {
            return;
        }
        let here = self.selection(now);
        if !self.enabled || (to - here).abs() > SLIDE_MAX_ROWS {
            self.snap(row);
            return;
        }
        self.slide_from = here;
        self.slide_to = to;
        self.slide_start = Some(now);
    }

    /// The row position the selection is drawn at, fractional while sliding.
    pub fn selection(&self, now: Instant) -> f32 {
        match self.slide_start {
            Some(start) => {
                let t = ease_out(progress(start, now, SLIDE));
                self.slide_from + (self.slide_to - self.slide_from) * t
            }
            None => self.slide_to,
        }
    }

    /// True while either motion still needs frames.
    pub fn running(&self, now: Instant) -> bool {
        let entering = self.enabled
            && self
                .entrance_start
                .is_some_and(|s| progress(s, now, ENTRANCE) < 1.0);
        let sliding = self
            .slide_start
            .is_some_and(|s| progress(s, now, SLIDE) < 1.0);
        entering || sliding
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn ease_out_starts_at_zero_ends_at_one_and_never_overshoots() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        assert_eq!(ease_out(-1.0), 0.0);
        assert!(ease_out(0.5) > 0.5);
    }

    #[test]
    fn entrance_draws_in_70_ms_then_stays_drawn() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.on_show(true, 0, t0);
        assert_eq!(m.entrance(t0), 0.0);
        assert!(m.running(t0 + ms(30)));
        assert!(m.entrance(t0 + ms(35)) > 0.5);
        assert_eq!(m.entrance(t0 + ENTRANCE), 1.0);
        assert_eq!(m.entrance(t0 + ms(5000)), 1.0);
        assert!(!m.running(t0 + ENTRANCE));
    }

    #[test]
    fn with_motion_off_everything_is_settled_on_the_first_frame() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.on_show(false, 0, t0);
        assert_eq!(m.entrance(t0), 1.0);
        m.select(1, t0);
        assert_eq!(m.selection(t0), 1.0);
        assert!(!m.running(t0));
    }

    #[test]
    fn selection_slides_to_the_next_row_in_50_ms() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.on_show(true, 0, t0);
        m.select(1, t0);
        assert_eq!(m.selection(t0), 0.0);
        let mid = m.selection(t0 + ms(25));
        assert!(mid > 0.5 && mid < 1.0, "{mid}");
        assert_eq!(m.selection(t0 + SLIDE), 1.0);
        // The 70 ms entrance outlasts the 50 ms slide.
        assert!(m.running(t0 + SLIDE));
        assert!(!m.running(t0 + ENTRANCE));
    }

    #[test]
    fn a_second_press_mid_slide_starts_from_where_the_selection_is_drawn() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.on_show(true, 0, t0);
        m.select(1, t0);
        let t1 = t0 + ms(20);
        let here = m.selection(t1);
        m.select(2, t1);
        assert_eq!(m.selection(t1), here);
        assert_eq!(m.selection(t1 + SLIDE), 2.0);
    }

    #[test]
    fn long_jumps_snap() {
        let t0 = Instant::now();
        let mut m = Motion::default();
        m.on_show(true, 0, t0);
        m.select(10, t0);
        assert_eq!(m.selection(t0), 10.0);
        assert!(!m.running(t0 + ENTRANCE));
    }
}
