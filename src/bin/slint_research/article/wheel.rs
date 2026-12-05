//! Eases discrete mouse-wheel notches over a few frames in web reading.
//!
//! Slint reports one winit wheel line as a single 60 logical px jump, which
//! reads as a stutter next to a trackpad's per-frame pixel deltas. A notch's
//! travel is unchanged; only its arrival is spread over roughly 150 ms.
use std::time::{Duration, Instant};

/// Precise trackpad deltas arrive per frame well below this and stay 1:1.
pub(super) const SMOOTH_MIN: f64 = 24.;
/// Repaint cadence while a glide is in flight; steps follow elapsed time.
pub(super) const FRAME: Duration = Duration::from_millis(8);
/// Exponential ease time constant: about 95 % of a notch lands within 3 τ.
const TAU: f64 = 0.045;
/// Remaining travel below this many logical px lands in the same step.
const SETTLE: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Glide {
    remaining: f64,
    last: Instant,
}

impl Glide {
    /// The first step lands at once, as if one frame had already passed.
    pub(super) fn new(now: Instant) -> Self {
        Self {
            remaining: 0.,
            last: now.checked_sub(FRAME).unwrap_or(now),
        }
    }
    /// Adds a notch. A reversed notch replaces the remaining travel instead of
    /// first cancelling it, so turning the wheel back answers immediately.
    pub(super) fn add(&mut self, amount: f64) {
        if self.remaining * amount < 0. {
            self.remaining = amount;
        } else {
            self.remaining += amount;
        }
    }
    /// Travel to apply now, and whether nothing remains afterwards.
    pub(super) fn step(&mut self, now: Instant) -> (f64, bool) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        let mut step = self.remaining * (1. - (-elapsed / TAU).exp());
        if (self.remaining - step).abs() < SETTLE {
            step = self.remaining;
        }
        self.remaining -= step;
        (step, self.remaining == 0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(glide: &mut Glide, start: Instant, frames: u32) -> (f64, u32) {
        let mut travelled = 0.;
        for frame in 1..=frames {
            let (step, done) = glide.step(start + FRAME * frame);
            travelled += step;
            if done {
                return (travelled, frame);
            }
        }
        (travelled, frames)
    }

    #[test]
    fn a_notch_eases_out_and_lands_exactly_within_a_few_frames() {
        let start = Instant::now() + Duration::from_secs(1);
        let mut glide = Glide::new(start);
        glide.add(60.);
        let (first, done) = glide.step(start);
        assert!(!done && first > 6. && first < 30., "first step {first}");
        let (rest, frames) = run(&mut glide, start, 60);
        assert!((first + rest - 60.).abs() < 1e-9);
        assert!(frames <= 30, "took {frames} frames");
    }

    #[test]
    fn notches_accumulate_and_a_reversal_replaces_the_remaining_travel() {
        let start = Instant::now() + Duration::from_secs(1);
        let mut glide = Glide::new(start);
        glide.add(60.);
        glide.add(60.);
        let (travelled, _) = run(&mut glide, start - FRAME, 80);
        assert!((travelled - 120.).abs() < 1e-9);

        let mut glide = Glide::new(start);
        glide.add(60.);
        let (forward, _) = glide.step(start);
        glide.add(-60.);
        let (back, _) = run(&mut glide, start, 80);
        assert!(forward > 0.);
        assert!((back + 60.).abs() < 1e-9);
    }

    #[test]
    fn a_late_frame_never_overshoots_and_a_stale_clock_moves_nothing() {
        let start = Instant::now() + Duration::from_secs(1);
        let mut glide = Glide::new(start);
        glide.add(-60.);
        let (step, done) = glide.step(start + Duration::from_secs(2));
        assert_eq!((step, done), (-60., true));

        let mut glide = Glide::new(start);
        glide.add(60.);
        glide.step(start);
        let (step, done) = glide.step(start - Duration::from_secs(1));
        assert_eq!((step, done), (0., false));
    }
}
