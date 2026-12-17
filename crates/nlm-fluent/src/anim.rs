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

/// Cubic ease-in-out (§5.1).
pub fn ease_in_out_cubic(p: f32) -> f32 {
    let t = p.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Hover colour transition length (§5.1).
pub const HOVER_MS: u64 = 120;
/// Folding content open or closed (Tor ui-design §5.4, `FOLD_ANIM_SECS` 0.22).
pub const FOLD_MS: u64 = 220;

/// Damped spring (§5.1), integrated with semi-implicit Euler.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    /// Slightly under-damped (overshoots a few percent).
    pub fn standard(v: f32) -> Self {
        Self {
            value: v,
            velocity: 0.0,
            target: v,
            stiffness: 380.0,
            damping: 26.0,
        }
    }

    /// Critically damped (no overshoot).
    pub fn critical(v: f32) -> Self {
        Self {
            damping: 39.0,
            ..Self::standard(v)
        }
    }

    /// Advances by `dt_secs` (capped at 50 ms); returns true while still moving.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        const SUB: f32 = 0.002;
        let mut left = dt_secs.clamp(0.0, 0.05);
        while left > 1e-6 {
            let h = left.min(SUB);
            let acc = self.stiffness * (self.target - self.value) - self.damping * self.velocity;
            self.velocity += acc * h;
            self.value += self.velocity * h;
            left -= h;
        }
        if (self.value - self.target).abs() < 0.001 && self.velocity.abs() < 0.015 {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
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

/// A progress 0..=1 over `ms` with cubic ease-in-out (Tor ui-design §5.1): page switches and
/// fade-ins. Time is passed in explicitly.
#[derive(Debug, Clone, Copy)]
pub struct EaseInOut {
    start: Instant,
    dur: Duration,
}

impl EaseInOut {
    /// Already finished (value 1).
    pub fn settled() -> Self {
        Self {
            start: Instant::now(),
            dur: Duration::ZERO,
        }
    }

    pub fn start(now: Instant, ms: u64) -> Self {
        Self {
            start: now,
            dur: Duration::from_millis(ms),
        }
    }

    pub fn progress(&self, now: Instant) -> f32 {
        if self.dur.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn value(&self, now: Instant) -> f32 {
        ease_in_out_cubic(self.progress(now))
    }

    pub fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

/// A [`Spring`] driven by explicit time (Tor ui-design §5.1): the state is kept at the moment
/// of the last retarget and read at any later instant without mutation, so painting (which
/// only has `&self`) gives the same result however often frames are drawn.
#[derive(Debug, Clone, Copy)]
pub struct TimedSpring {
    state: Spring,
    at: Instant,
}

impl TimedSpring {
    /// Slightly under-damped (overshoots a few percent), resting at `v`.
    pub fn standard(v: f32) -> Self {
        Self {
            state: Spring::standard(v),
            at: Instant::now(),
        }
    }

    /// Critically damped (no overshoot), resting at `v`.
    pub fn critical(v: f32) -> Self {
        Self {
            state: Spring::critical(v),
            at: Instant::now(),
        }
    }

    /// The spring's state at `now`.
    pub fn at(&self, now: Instant) -> Spring {
        let mut s = self.state;
        let mut left = now.saturating_duration_since(self.at).as_secs_f32();
        while left > 1e-6 {
            let dt = left.min(0.05);
            if !s.step(dt) {
                break;
            }
            left -= dt;
        }
        s
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.at(now).value
    }

    pub fn velocity(&self, now: Instant) -> f32 {
        self.at(now).velocity
    }

    pub fn target(&self) -> f32 {
        self.state.target
    }

    /// Moves towards `target` from where it is at `now`, keeping its velocity.
    pub fn set_target(&mut self, target: f32, now: Instant) {
        let mut s = self.at(now);
        s.target = target;
        self.state = s;
        self.at = now;
    }

    /// Jumps to `v` at rest.
    pub fn snap(&mut self, v: f32, now: Instant) {
        self.state.value = v;
        self.state.target = v;
        self.state.velocity = 0.0;
        self.at = now;
    }

    pub fn animating(&self, now: Instant) -> bool {
        let s = self.at(now);
        s.value != s.target || s.velocity != 0.0
    }
}

/// A hover amount 0..=1 that follows its target over [`HOVER_MS`] with cubic ease-in-out
/// (Tor ui-design §5.2: every control's hover colour fades). A change mid-way continues
/// from the current value.
#[derive(Debug, Clone, Copy)]
pub struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    ms: u64,
}

impl Fade {
    /// A hover fade (0.12 s) resting at `v`.
    pub fn settled(v: f32) -> Self {
        Self::settled_ms(v, HOVER_MS)
    }

    /// The same ease over `ms` milliseconds.
    pub fn settled_ms(v: f32, ms: u64) -> Self {
        Self {
            from: v,
            to: v,
            start: Instant::now(),
            ms: ms.max(1),
        }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Fades towards `target`; the same target again changes nothing.
    pub fn set(&mut self, target: f32, now: Instant) {
        if target != self.to {
            self.from = self.value(now);
            self.to = target;
            self.start = now;
        }
    }

    pub fn value(&self, now: Instant) -> f32 {
        let p = (now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 / self.ms as f32).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease_in_out_cubic(p)
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.value(now) != self.to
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
    fn ease_in_out_cubic_shape() {
        assert_eq!(ease_in_out_cubic(0.0), 0.0);
        assert_eq!(ease_in_out_cubic(1.0), 1.0);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(ease_in_out_cubic(-1.0), 0.0);
        assert_eq!(ease_in_out_cubic(2.0), 1.0);
        for i in 0..=10 {
            let p = i as f32 / 20.0;
            assert!((ease_in_out_cubic(p) + ease_in_out_cubic(1.0 - p) - 1.0).abs() < 1e-5);
        }
        assert_eq!(HOVER_MS, 120);
    }

    fn run(s: &mut Spring) -> (f32, f32) {
        let (mut peak, mut t) = (f32::MIN, 0.0);
        let mut settled_at = f32::MAX;
        while t < 2.0 {
            let moving = s.step(1.0 / 60.0);
            t += 1.0 / 60.0;
            peak = peak.max(s.value);
            if !moving && settled_at == f32::MAX {
                settled_at = t;
            }
        }
        (peak, settled_at)
    }

    #[test]
    fn standard_spring_overshoots_and_settles() {
        let mut s = Spring::standard(0.0);
        s.target = 1.0;
        let (peak, settled) = run(&mut s);
        assert!(peak > 1.03 && peak < 1.12, "overshoot {peak}");
        assert!(settled <= 0.8, "settled at {settled}");
        assert_eq!(s.value, 1.0);
    }

    #[test]
    fn critical_spring_never_overshoots() {
        let mut s = Spring::critical(0.0);
        s.target = 1.0;
        let (peak, settled) = run(&mut s);
        assert!(peak <= 1.0 + 1e-6, "overshoot {peak}");
        assert!(settled <= 0.8, "settled at {settled}");
    }

    #[test]
    fn spring_caps_dt() {
        let mut a = Spring::standard(0.0);
        let mut b = Spring::standard(0.0);
        a.target = 1.0;
        b.target = 1.0;
        a.step(1.0);
        b.step(0.05);
        assert_eq!(a.value, b.value);
        assert_eq!(a.velocity, b.velocity);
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

    #[test]
    fn ease_in_out_runs_over_its_duration() {
        let t0 = Instant::now();
        let e = EaseInOut::start(t0, 220);
        assert_eq!(e.value(t0), 0.0);
        assert!((e.value(t0 + Duration::from_millis(110)) - 0.5).abs() < 1e-4);
        assert!(!e.done(t0 + Duration::from_millis(219)));
        assert!(e.done(t0 + Duration::from_millis(220)));
        assert_eq!(e.value(t0 + Duration::from_millis(900)), 1.0);
        assert_eq!(EaseInOut::settled().value(t0), 1.0);
    }

    #[test]
    fn timed_spring_is_independent_of_frame_rate() {
        let t0 = Instant::now();
        let mut a = TimedSpring::standard(0.0);
        a.set_target(1.0, t0);
        // Asking at one far point equals stepping a plain spring there frame by frame.
        let mut plain = Spring::standard(0.0);
        plain.target = 1.0;
        for _ in 0..15 {
            plain.step(0.02);
        }
        let v = a.value(t0 + Duration::from_millis(300));
        assert!((v - plain.value).abs() < 1e-3, "{v} vs {}", plain.value);
        // Reading is pure: the same instant gives the same value.
        assert_eq!(a.value(t0 + Duration::from_millis(300)), v);
        assert!(a.animating(t0 + Duration::from_millis(100)));
        assert!(!a.animating(t0 + Duration::from_secs(3)));
        assert_eq!(a.value(t0 + Duration::from_secs(3)), 1.0);
    }

    #[test]
    fn timed_spring_retarget_keeps_velocity() {
        let t0 = Instant::now();
        let mut a = TimedSpring::critical(0.0);
        a.set_target(10.0, t0);
        let t1 = t0 + Duration::from_millis(100);
        let (v1, vel1) = (a.value(t1), a.velocity(t1));
        assert!(vel1 > 0.0);
        a.set_target(0.0, t1);
        assert!((a.value(t1) - v1).abs() < 1e-4);
        assert!((a.velocity(t1) - vel1).abs() < 1e-3);
    }

    #[test]
    fn hover_fade_eases_over_120ms_and_reverses_from_where_it_is() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut f = Fade::settled(0.0);
        assert!(!f.animating(t0));
        f.set(1.0, t0);
        assert_eq!(f.value(t0), 0.0);
        assert!((f.value(ms(60)) - 0.5).abs() < 1e-4);
        assert!(f.animating(ms(119)));
        assert_eq!(f.value(ms(120)), 1.0);
        assert!(!f.animating(ms(120)));
        // Reversing at the quarter point continues from there, not from 1.
        let mut g = Fade::settled(0.0);
        g.set(1.0, t0);
        let q = g.value(ms(30));
        g.set(0.0, ms(30));
        assert!((g.value(ms(30)) - q).abs() < 1e-6);
        assert!(g.value(ms(60)) < q);
        assert_eq!(g.value(ms(300)), 0.0);
    }

    /// Folding content (Tor ui-design §5.4): the same ease over 0.22 s.
    #[test]
    fn fold_fade_takes_220ms() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert_eq!(FOLD_MS, 220);
        let mut f = Fade::settled_ms(0.0, FOLD_MS);
        f.set(1.0, t0);
        assert!((f.value(ms(110)) - 0.5).abs() < 1e-4);
        assert!(f.animating(ms(200)));
        assert_eq!(f.value(ms(220)), 1.0);
    }
}
