//! Easing and tweens (doc §11). Time is passed in explicitly so everything is testable.

use std::time::{Duration, Instant};

pub fn ease_out_cubic(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    1.0 - (1.0 - p).powi(3)
}

pub fn ease_out_quart(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    1.0 - (1.0 - p).powi(4)
}

/// A value moving from `from` to `to` over `dur` with cubic ease-out.
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    start: Instant,
    dur: Duration,
}

impl Tween {
    pub fn settled(v: f32) -> Self {
        Self {
            from: v,
            to: v,
            start: Instant::now(),
            dur: Duration::ZERO,
        }
    }

    pub fn start(from: f32, to: f32, ms: u64, now: Instant) -> Self {
        Self {
            from,
            to,
            start: now,
            dur: Duration::from_millis(ms),
        }
    }

    /// Restarts towards `to` from wherever it currently is.
    pub fn retarget(&mut self, to: f32, ms: u64, now: Instant) {
        let cur = self.value(now);
        *self = Self::start(cur, to, ms, now);
    }

    /// Linear progress 0..=1.
    pub fn progress(&self, now: Instant) -> f32 {
        if self.dur.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * ease_out_cubic(self.progress(now))
    }

    pub fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

/// Exponential approach used by toggles: 35 % of the gap per 16 ms frame, snap below 0.03.
#[derive(Debug, Clone, Copy, Default)]
pub struct Smooth {
    pub value: f32,
    pub target: f32,
}

impl Smooth {
    pub fn step(&mut self) -> bool {
        let d = self.target - self.value;
        if d.abs() < 0.03 {
            self.value = self.target;
            false
        } else {
            self.value += d * 0.35;
            true
        }
    }
}

/// Time-based form of [`Smooth`] (doc §11): closes 35 % of the gap per 16 ms and snaps when
/// the gap is below 0.03, independent of how often frames are painted.
#[derive(Debug, Clone, Copy)]
pub struct Approach {
    from: f32,
    pub target: f32,
    start: Instant,
}

impl Approach {
    pub fn settled(v: f32) -> Self {
        Self {
            from: v,
            target: v,
            start: Instant::now(),
        }
    }

    pub fn set(&mut self, target: f32, now: Instant) {
        if target != self.target {
            self.from = self.value(now);
            self.target = target;
            self.start = now;
        }
    }

    pub fn value(&self, now: Instant) -> f32 {
        let frames = now.saturating_duration_since(self.start).as_secs_f32() / 0.016;
        let v = self.target + (self.from - self.target) * 0.65f32.powf(frames);
        if (v - self.target).abs() < 0.03 {
            self.target
        } else {
            v
        }
    }

    pub fn done(&self, now: Instant) -> bool {
        self.value(now) == self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tween_runs_and_ends() {
        let t0 = Instant::now();
        let t = Tween::start(0.0, 100.0, 200, t0);
        assert_eq!(t.value(t0), 0.0);
        let mid = t.value(t0 + Duration::from_millis(100));
        assert!(mid > 50.0 && mid < 100.0, "ease-out is ahead of linear: {mid}");
        assert!(t.done(t0 + Duration::from_millis(200)));
        assert_eq!(t.value(t0 + Duration::from_millis(500)), 100.0);
    }

    #[test]
    fn smooth_converges() {
        let mut s = Smooth {
            value: 0.0,
            target: 1.0,
        };
        let mut n = 0;
        while s.step() {
            n += 1;
        }
        assert_eq!(s.value, 1.0);
        assert!(n < 15);
    }

    #[test]
    fn approach_is_time_based() {
        let t0 = Instant::now();
        let mut a = Approach::settled(0.0);
        a.set(1.0, t0);
        assert!(!a.done(t0));
        let one = a.value(t0 + Duration::from_millis(16));
        assert!((one - 0.35).abs() < 0.01, "{one}");
        assert!(a.done(t0 + Duration::from_millis(200)));
        assert_eq!(a.value(t0 + Duration::from_millis(200)), 1.0);
    }
}
