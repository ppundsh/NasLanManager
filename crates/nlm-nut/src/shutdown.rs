//! Low-battery shutdown policy (ported from WinNUT-Client-RS `start_background_polling`),
//! extended with a countdown on real time and the loss of the connection during an outage.
//!
//! [`ShutdownTracker`] is the one place that decides whether the PC is stopped: readings,
//! failed polls, the clock, a cancel, "shut down now" and changed settings all go through it,
//! one after the other, so only one of them can win. It never reads a clock; the caller passes
//! [`Clock`].

use crate::models::UpsData;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StopAction {
    #[default]
    Shutdown,
    Hibernate,
    Sleep,
}

/// Why a countdown runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Reason {
    #[default]
    LowBattery,
    LinkLost,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownConfig {
    pub enabled: bool,
    /// Trigger when `battery.charge` drops below this percentage.
    pub battery_threshold: u32,
    /// Trigger when `battery.runtime` drops below this many seconds.
    pub runtime_threshold: u32,
    pub stop_type: StopAction,
    /// Countdown before the action runs; the user can cancel during it.
    pub delay_seconds: u64,
    /// FSD counts on line power too (NUT's behaviour); off: only on battery.
    pub trust_fsd: bool,
    /// Also trigger when the connection is lost during a power failure.
    pub on_link_loss: bool,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            battery_threshold: 30,
            runtime_threshold: 120,
            stop_type: StopAction::Shutdown,
            delay_seconds: 15,
            trust_fsd: false,
            on_link_loss: true,
        }
    }
}

/// The caller's clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// Monotonic, any origin; goes on while the PC sleeps.
    pub time: Duration,
    /// How long the PC slept or hibernated in total so far, any origin. None: not known now.
    pub asleep: Option<Duration>,
}

/// Failed polls in a row before the connection counts as lost. One is not enough: with a
/// 60-second poll interval the last reading is a minute old at every poll, and a single
/// dropped packet would start a countdown.
const LINK_FAILURES: u32 = 2;

/// Fixed times (shorter in tests).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Age of the last reading at which a lost connection starts the countdown. Up to this
    /// age a reading on battery also confirms an FSD that comes without OL or OB.
    pub link_loss: Duration,
    /// More sleep than this between two calls counts ([`Clock::asleep`] is exact to a few
    /// timer ticks).
    pub sleep: Duration,
    /// A longer silence between two calls, without known sleep, makes a running countdown
    /// start again in full: a busy PC does not stand still for minutes, but Windows may not
    /// count Modern Standby as sleep. Shorter ones change nothing. The caller calls
    /// [`ShutdownTracker::tick`] several times a second, whatever the network does.
    pub stall: Duration,
    /// How long a battery self-test or calibration can explain running on battery, from its
    /// first reading.
    pub test: Duration,
    /// No new countdown for this long after the action ran or failed: neither a second
    /// action while Windows is shutting down, nor a failing one in every round.
    pub hold: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            link_loss: Duration::from_secs(60),
            sleep: Duration::from_secs(2),
            stall: Duration::from_secs(300),
            test: Duration::from_secs(600),
            hold: Duration::from_secs(60),
        }
    }
}

/// Why a countdown ended without the action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelCause {
    /// Power is back, or charge and runtime are above the thresholds.
    Recovered,
    /// The settings changed: switched off, or another UPS.
    Settings,
    /// The PC was asleep; the countdown was about the time before.
    Slept,
}

/// What happened, for notifications and the event list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Started {
        action: StopAction,
        reason: Reason,
        secs: u64,
    },
    Cancelled {
        cause: CancelCause,
        reason: Reason,
    },
}

/// The action to run now (handed out once by [`ShutdownTracker::take_job`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub action: StopAction,
    pub reason: Reason,
}

/// Answer to the user's cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancel {
    /// Cancelled; the action will not run.
    Done,
    /// There was no countdown.
    Nothing,
    /// The action is being started right now.
    Running,
    /// The action ran a moment ago. No other countdown follows.
    AlreadyRan,
}

/// Why "shut down now" was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    NoCountdown,
    AlreadyRunning,
}

/// What became of an accepted "shut down now" that is taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawn {
    /// Too late: the action was started (or already has a result).
    Started,
    /// The countdown goes on.
    Resumed,
    /// Nothing is left of it: meanwhile the power came back, the settings changed, or the PC
    /// slept.
    Over,
}

/// The countdown as shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remaining {
    pub action: StopAction,
    pub reason: Reason,
    pub time: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Countdown {
    deadline: Duration,
    reason: Reason,
}

#[derive(Debug, Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Counting(Countdown),
    /// Decided: from here on nothing takes it back.
    Running {
        job: Job,
        /// Handed to the caller.
        taken: bool,
        countdown: Countdown,
        /// The countdown still applies should the action fail before the deadline.
        resume: bool,
        /// The PC slept meanwhile (the action was hibernate or sleep).
        slept: bool,
    },
    /// After the action, see [`Limits::hold`].
    Held {
        until: Duration,
        /// The action was started; false: it failed.
        ran: bool,
    },
}

/// The last reading that told about the power ([`power_known`]).
#[derive(Debug, Clone, Copy)]
struct Last {
    at: Duration,
    on_battery: bool,
}

/// Whether a forced shutdown (FSD) on mains is one to obey. A NAS may never clear its FSD: obeyed
/// at every start, the PC could not be used any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Fsd {
    /// No reading with a state since the start, since another UPS, or since a sleep.
    #[default]
    Unknown,
    /// It was there at the first reading, on mains, and never gone since: ignored on mains.
    Old,
    /// There was a reading without it, or it was first seen on battery: any FSD counts.
    Obeyed,
}

#[derive(Debug, Default)]
pub struct ShutdownTracker {
    limits: Limits,
    cfg: ShutdownConfig,
    /// The watched UPS ("ups@host:port"); None: not monitored.
    source: Option<String>,
    phase: Phase,
    last: Option<Last>,
    /// Polls since that reading: failed, or without a word about the power.
    failures: u32,
    /// When a battery test was first seen (None: `last` was no test, and none was seen since).
    /// Readings during the test do not move it.
    testing_since: Option<Duration>,
    fsd: Fsd,
    /// Time of the latest call.
    seen: Option<Duration>,
    /// The latest known [`Clock::asleep`].
    asleep: Option<Duration>,
    /// Set by the user ("Cancel"). Suppresses re-triggering until conditions clear once, so a
    /// cancelled shutdown does not restart on the next poll.
    user_aborted: bool,
}

fn flag(status: &str, f: &str) -> bool {
    status.split_whitespace().any(|w| w == f)
}

/// No word about the UPS: the driver has not read it yet. upsd adds its FSD even then.
fn says_nothing(status: &str) -> bool {
    status.split_whitespace().all(|w| w == "FSD" || w == "WAIT")
}

/// The status tells whether the UPS has input power: only OL and OB do. A driver may report
/// any other word without them (BYPASS, OFF, LB alone, ones not known here).
pub fn power_known(status: &str) -> bool {
    flag(status, "OL") || flag(status, "OB")
}

impl ShutdownTracker {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Default::default()
        }
    }

    /// The user cancelled, and the conditions have not cleared since.
    pub fn user_aborted(&self) -> bool {
        self.user_aborted
    }

    /// The countdown to show at `now`. It stays while the action is being started, so it does
    /// not flicker when that fails.
    pub fn remaining(&self, now: Duration) -> Option<Remaining> {
        let (action, c) = match self.phase {
            Phase::Counting(c) => (self.cfg.stop_type, c),
            Phase::Running { job, countdown, .. } => (job.action, countdown),
            _ => return None,
        };
        Some(Remaining {
            action,
            reason: c.reason,
            time: c.deadline.saturating_sub(now),
        })
    }

    /// The next poll should not wait for a long interval: a countdown runs (is the power
    /// back?), or the UPS was on battery at the last reading that told about the power. That
    /// one has to be recent when an FSD comes without OL or OB, and a lost connection should be
    /// noticed. The same during a battery test: the power may fail then, too.
    pub fn urgent(&self) -> bool {
        matches!(self.phase, Phase::Counting(_)) || self.last.is_some_and(|l| l.on_battery)
    }

    /// The watched UPS, as given to [`ShutdownTracker::configure`].
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// Critical: the server forces a shutdown (FSD), or the UPS is on battery and the
    /// charge or runtime is below its threshold (a low charge while charging on line power
    /// after an outage is not critical). Of the data alone: an FSD that was already there at the
    /// start is dealt with in [`ShutdownTracker::reading`].
    pub fn is_critical(cfg: &ShutdownConfig, data: &UpsData) -> bool {
        let flag = |f: &str| flag(&data.status, f);
        if flag("FSD") && (cfg.trust_fsd || flag("OB")) {
            return true;
        }
        if !flag("OB") {
            return false;
        }
        if flag("LB") {
            return true;
        }
        let charge = data.battery_charge.unwrap_or(100.0);
        let runtime = data.battery_runtime.unwrap_or(f64::MAX);
        charge < cfg.battery_threshold as f64 || runtime < cfg.runtime_threshold as f64
    }

    /// Every call passes here first: time never goes back, and after a sleep everything known
    /// from before is dropped (the network needs time to come up again, and a deadline that
    /// passed meanwhile says nothing about now). A PC that only stood still keeps it all: the
    /// UPS may never answer again. Returns the time to use.
    fn advance(&mut self, clock: Clock, out: &mut Vec<Change>) -> Duration {
        let seen = self.seen.unwrap_or(clock.time);
        let now = clock.time.max(seen);
        self.seen = Some(now);
        let before = self.asleep;
        self.asleep = clock.asleep.or(before);
        let slept = match (before, clock.asleep) {
            (Some(b), Some(a)) => a.saturating_sub(b),
            _ => Duration::ZERO,
        };
        if slept > self.limits.sleep {
            self.forget(CancelCause::Slept, out);
            self.slept();
            if let Phase::Running { slept, .. } = &mut self.phase {
                *slept = true;
            }
            if let Phase::Held { .. } = self.phase {
                self.phase = Phase::Idle;
            }
        } else if now - seen > self.limits.stall {
            // The connection has to fail again, too.
            self.failures = 0;
            if let Phase::Counting(c) = &mut self.phase {
                c.deadline = now.saturating_add(Duration::from_secs(self.cfg.delay_seconds));
            }
        }
        now
    }

    /// Drops the last reading and what was concluded from it.
    fn forget(&mut self, cause: CancelCause, out: &mut Vec<Change>) {
        self.last = None;
        self.failures = 0;
        self.drop_countdown(cause, out);
    }

    fn drop_countdown(&mut self, cause: CancelCause, out: &mut Vec<Change>) {
        match &mut self.phase {
            Phase::Counting(c) => {
                out.push(Change::Cancelled {
                    cause,
                    reason: c.reason,
                });
                self.phase = Phase::Idle;
            }
            Phase::Running { resume, .. } => *resume = false,
            _ => {}
        }
    }

    fn start(&mut self, now: Duration, reason: Reason, out: &mut Vec<Change>) {
        self.phase = Phase::Counting(Countdown {
            deadline: now.saturating_add(Duration::from_secs(self.cfg.delay_seconds)),
            reason,
        });
        out.push(Change::Started {
            action: self.cfg.stop_type,
            reason,
            secs: self.cfg.delay_seconds,
        });
    }

    /// The settings in effect (cheap to repeat). `source`: the watched UPS, None when
    /// monitoring is off. The action applies at once; the delay from the next countdown on.
    pub fn configure(&mut self, clock: Clock, source: Option<&str>, cfg: ShutdownConfig) -> Vec<Change> {
        let mut out = Vec::new();
        self.advance(clock, &mut out);
        if self.source.as_deref() != source {
            self.forget(CancelCause::Settings, &mut out);
            self.testing_since = None;
            self.fsd = Fsd::Unknown;
            self.source = source.map(str::to_string);
        }
        self.cfg = cfg;
        if source.is_none() || !self.cfg.enabled {
            self.user_aborted = false;
            self.drop_countdown(CancelCause::Settings, &mut out);
        } else if !self.cfg.on_link_loss {
            let by_link = match self.phase {
                Phase::Counting(c) => c.reason == Reason::LinkLost,
                Phase::Running { countdown, .. } => countdown.reason == Reason::LinkLost,
                _ => false,
            };
            if by_link {
                self.drop_countdown(CancelCause::Settings, &mut out);
            }
        }
        out
    }

    /// Waking up is like a start: else "sleep" for an FSD that stays would send the PC back to
    /// sleep each time. One that is ignored stays so.
    fn slept(&mut self) {
        if self.fsd == Fsd::Obeyed {
            self.fsd = Fsd::Unknown;
        }
    }

    /// Follows the FSD flag. Returns whether it is to be ignored in this reading: only on mains,
    /// where nothing else is critical.
    fn old_fsd(&mut self, status: &str) -> bool {
        let on_mains = flag(status, "OL") && !flag(status, "OB");
        if !flag(status, "FSD") {
            self.fsd = Fsd::Obeyed;
        } else if self.fsd == Fsd::Unknown {
            self.fsd = if on_mains { Fsd::Old } else { Fsd::Obeyed };
        }
        self.fsd == Fsd::Old && on_mains
    }

    /// One successful poll of `source`. `testing`: a battery self-test is running
    /// (a calibration, CAL, is recognised here).
    pub fn reading(&mut self, clock: Clock, source: &str, data: &UpsData, testing: bool) -> Vec<Change> {
        let mut out = Vec::new();
        let now = self.advance(clock, &mut out);
        // The settings changed while this poll was under way.
        if self.source.as_deref() != Some(source) {
            return out;
        }
        if !power_known(&data.status) {
            self.power_unknown(now, data, testing, &mut out);
            return out;
        }
        self.failures = 0;
        self.last = Some(Last {
            at: now,
            on_battery: flag(&data.status, "OB"),
        });
        self.testing_since = if testing || flag(&data.status, "CAL") {
            self.testing_since.or(Some(now))
        } else {
            None
        };
        // Followed while automatic shutdown is off, too: switching it on makes nothing new.
        let old_fsd = self.old_fsd(&data.status);
        if !self.cfg.enabled {
            return out;
        }
        if old_fsd || !Self::is_critical(&self.cfg, data) {
            self.user_aborted = false;
            self.drop_countdown(CancelCause::Recovered, &mut out);
            if let Phase::Held { .. } = self.phase {
                self.phase = Phase::Idle;
            }
            return out;
        }
        self.critical(now, &mut out);
        out
    }

    /// A reading that does not tell about the power. As if the poll had failed: a countdown goes
    /// on, and the last reading that did tell still counts. A forced shutdown counts all the
    /// same: on battery a moment ago (later, the power may be back: the next reading that tells
    /// decides), or accepted on mains.
    fn power_unknown(&mut self, now: Duration, data: &UpsData, testing: bool, out: &mut Vec<Change>) {
        self.failures = self.failures.saturating_add(1);
        let on_battery = self
            .last
            .filter(|l| l.on_battery)
            .map(|l| now - l.at <= self.limits.link_loss);
        let forced = if says_nothing(&data.status) {
            // On mains only a new one. Without a last reading nothing is known at all.
            on_battery.unwrap_or(self.last.is_some() && self.cfg.trust_fsd && self.fsd == Fsd::Obeyed)
        } else {
            if testing || flag(&data.status, "CAL") {
                self.testing_since.get_or_insert(now);
            }
            // Never ignored: this is not known to be mains.
            self.old_fsd(&data.status);
            self.cfg.trust_fsd || on_battery == Some(true)
        };
        if self.cfg.enabled && forced && flag(&data.status, "FSD") {
            self.critical(now, out);
        }
    }

    /// A critical reading.
    fn critical(&mut self, now: Duration, out: &mut Vec<Change>) {
        match &mut self.phase {
            // Still critical: the deadline stays, and from now on the battery is the reason.
            Phase::Counting(c) => c.reason = Reason::LowBattery,
            Phase::Running { countdown, .. } => countdown.reason = Reason::LowBattery,
            Phase::Held { until, .. } if now < *until => {}
            Phase::Idle | Phase::Held { .. } => {
                if !self.user_aborted {
                    self.start(now, Reason::LowBattery, out);
                }
            }
        }
    }

    /// One failed poll of `source` (no connection, a timeout, or no usable answer).
    pub fn poll_failed(&mut self, clock: Clock, source: &str) -> Vec<Change> {
        let mut out = Vec::new();
        self.advance(clock, &mut out);
        if self.source.as_deref() == Some(source) {
            self.failures = self.failures.saturating_add(1);
        }
        out
    }

    /// Time passes, connected or not.
    pub fn tick(&mut self, clock: Clock) -> Vec<Change> {
        let mut out = Vec::new();
        let now = self.advance(clock, &mut out);
        match self.phase {
            Phase::Counting(c) if now >= c.deadline => self.run(c),
            Phase::Held { until, .. } if now >= until => self.phase = Phase::Idle,
            Phase::Idle => {
                let testing = self.testing_since.is_some_and(|t| now - t < self.limits.test);
                let lost = self.failures >= LINK_FAILURES
                    && !testing
                    && self
                        .last
                        .is_some_and(|l| l.on_battery && now - l.at >= self.limits.link_loss);
                if lost && self.cfg.enabled && self.cfg.on_link_loss && !self.user_aborted {
                    self.start(now, Reason::LinkLost, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    fn run(&mut self, countdown: Countdown) {
        self.phase = Phase::Running {
            job: Job {
                action: self.cfg.stop_type,
                reason: countdown.reason,
            },
            taken: false,
            countdown,
            resume: true,
            slept: false,
        };
    }

    /// The user cancels. After [`Cancel::Done`] the action does not run.
    pub fn cancel(&mut self, clock: Clock) -> (Cancel, Vec<Change>) {
        let mut out = Vec::new();
        let answer = match self.phase {
            Phase::Running { .. } => Cancel::Running,
            Phase::Held { ran: true, .. } => {
                self.user_aborted = true;
                Cancel::AlreadyRan
            }
            Phase::Counting(_) | Phase::Held { ran: false, .. } => {
                self.phase = Phase::Idle;
                self.user_aborted = true;
                Cancel::Done
            }
            Phase::Idle => Cancel::Nothing,
        };
        self.advance(clock, &mut out);
        (answer, out)
    }

    /// The user does not want to wait. Only during a countdown.
    pub fn shutdown_now(&mut self, clock: Clock) -> (Result<(), Refused>, Vec<Change>) {
        let mut out = Vec::new();
        self.advance(clock, &mut out);
        let answer = match self.phase {
            Phase::Counting(c) => {
                self.run(c);
                Ok(())
            }
            Phase::Running { .. } => Err(Refused::AlreadyRunning),
            _ => Err(Refused::NoCountdown),
        };
        (answer, out)
    }

    /// Takes an accepted "shut down now" back that nobody has started yet.
    pub fn withdraw(&mut self) -> Withdrawn {
        match self.phase {
            Phase::Running {
                taken: false,
                countdown,
                resume,
                ..
            } => {
                if resume {
                    self.phase = Phase::Counting(countdown);
                    Withdrawn::Resumed
                } else {
                    self.phase = Phase::Idle;
                    Withdrawn::Over
                }
            }
            _ => Withdrawn::Started,
        }
    }

    /// The job handed out by [`ShutdownTracker::take_job`] whose result was not reported yet.
    pub fn taken(&self) -> Option<Job> {
        match self.phase {
            Phase::Running { job, taken: true, .. } => Some(job),
            _ => None,
        }
    }

    /// No time for a scheduled self-test: a countdown or the action runs, or the UPS was on
    /// battery at the last reading that told about the power.
    pub fn busy(&self) -> bool {
        self.urgent() || matches!(self.phase, Phase::Running { .. })
    }

    /// The action to run, once. Report the result with [`ShutdownTracker::finished`].
    pub fn take_job(&mut self) -> Option<Job> {
        match &mut self.phase {
            Phase::Running { job, taken, .. } if !*taken => {
                *taken = true;
                Some(*job)
            }
            _ => None,
        }
    }

    /// The action was started (`ok`) or could not be. A failed one goes back to the countdown
    /// while that still runs ("shut down now"); otherwise the next try is a new countdown
    /// after [`Limits::hold`], if the conditions still hold. Returns whether the old countdown
    /// goes on.
    pub fn finished(&mut self, clock: Clock, ok: bool) -> bool {
        let now = self.advance(clock, &mut Vec::new());
        let Phase::Running {
            job,
            countdown,
            resume,
            slept,
            ..
        } = self.phase
        else {
            return false;
        };
        if ok {
            self.last = None;
            self.failures = 0;
            // Windows may not count Modern Standby as sleep. By the action that is set: where
            // the PC cannot sleep it shuts down instead, and then nothing is left to judge.
            if job.action != StopAction::Shutdown {
                self.slept();
            }
        } else if resume && now < countdown.deadline {
            self.phase = Phase::Counting(countdown);
            return true;
        }
        self.phase = if slept {
            Phase::Idle
        } else {
            Phase::Held {
                until: now.saturating_add(self.limits.hold),
                ran: ok,
            }
        };
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPS: &str = "ups@nas:3493";

    fn ups(charge: f64, runtime: f64) -> UpsData {
        UpsData {
            status: "OB".into(),
            battery_charge: Some(charge),
            battery_runtime: Some(runtime),
            ..Default::default()
        }
    }

    fn status(s: &str) -> UpsData {
        UpsData {
            status: s.into(),
            ..ups(90.0, 3000.0)
        }
    }

    fn cfg() -> ShutdownConfig {
        ShutdownConfig {
            enabled: true,
            delay_seconds: 30,
            ..Default::default()
        }
    }

    /// The tracker with a clock, ticking four times a second as the service does.
    struct Sim {
        t: ShutdownTracker,
        now: Duration,
        /// Total sleep; it does not start at zero.
        asleep: Duration,
        log: Vec<Change>,
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    impl Sim {
        fn new(c: ShutdownConfig) -> Self {
            let mut s = Sim {
                t: ShutdownTracker::new(Limits::default()),
                now: secs(1000.0),
                asleep: secs(5000.0),
                log: Vec::new(),
            };
            s.set(c);
            s
        }

        fn at(&self) -> Clock {
            Clock {
                time: self.now,
                asleep: Some(self.asleep),
            }
        }

        fn sleep(&mut self, s: f64) {
            self.now += secs(s);
            self.asleep += secs(s);
        }

        fn set(&mut self, c: ShutdownConfig) {
            let ch = self.t.configure(self.at(), Some(UPS), c);
            self.log.extend(ch);
        }

        fn read(&mut self, d: &UpsData) {
            let ch = self.t.reading(self.at(), UPS, d, false);
            self.log.extend(ch);
        }

        fn fail(&mut self) {
            let ch = self.t.poll_failed(self.at(), UPS);
            self.log.extend(ch);
        }

        /// Runs for `s` seconds; the job that became due, with the seconds until then.
        fn run(&mut self, s: f64) -> Option<(f64, Job)> {
            let start = self.now;
            while self.now < start + secs(s) {
                self.now += secs(0.25);
                let ch = self.t.tick(self.at());
                self.log.extend(ch);
                if let Some(j) = self.t.take_job() {
                    return Some(((self.now - start).as_secs_f64(), j));
                }
            }
            None
        }

        /// The connection fails for `s` seconds (a failed poll every five).
        fn lost(&mut self, s: f64) -> Option<(f64, Job)> {
            let start = self.now;
            while self.now < start + secs(s) {
                self.fail();
                if let Some((_, j)) = self.run(5.0) {
                    return Some(((self.now - start).as_secs_f64(), j));
                }
            }
            None
        }

        fn left(&self) -> Option<f64> {
            self.t.remaining(self.now).map(|r| r.time.as_secs_f64())
        }

        fn cancel(&mut self) -> Cancel {
            let (a, ch) = self.t.cancel(self.at());
            self.log.extend(ch);
            a
        }

        fn take_log(&mut self) -> Vec<Change> {
            std::mem::take(&mut self.log)
        }
    }

    fn started(reason: Reason) -> Change {
        Change::Started {
            action: StopAction::Shutdown,
            reason,
            secs: 30,
        }
    }

    fn cancelled(cause: CancelCause, reason: Reason) -> Change {
        Change::Cancelled { cause, reason }
    }

    /// P4: real seconds, however often (or seldom) the UPS is read.
    #[test]
    fn the_countdown_is_real_time_whatever_the_poll_interval() {
        for poll in [1.0, 7.0, 25.0, 60.0] {
            let mut s = Sim::new(cfg());
            s.read(&ups(20.0, 900.0));
            assert_eq!(s.left(), Some(30.0));
            let start = s.now;
            let job = loop {
                if let Some((_, j)) = s.run(poll) {
                    break j;
                }
                assert!(s.now - start < secs(300.0), "poll {poll}: never ran");
                s.read(&ups(19.0, 900.0));
            };
            let took = (s.now - start).as_secs_f64();
            assert!((30.0..31.0).contains(&took), "poll {poll}: {took}");
            assert_eq!(job.reason, Reason::LowBattery);
            assert_eq!(s.take_log(), [started(Reason::LowBattery)], "started once");
        }
    }

    /// P1: the connection fails during the countdown; it goes on and the action runs.
    #[test]
    fn a_countdown_goes_on_without_a_connection() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.run(10.0), None);
        assert_eq!(s.lost(10.0), None);
        assert_eq!(s.left(), Some(10.0));
        let (t, job) = s.lost(60.0).unwrap();
        assert_eq!((t, job.reason), (10.0, Reason::LowBattery));
        // Even with the link-loss setting off: the battery started this one.
        let mut s = Sim::new(ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        });
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.lost(60.0).unwrap().0, 30.0);
    }

    /// Reconnected during a countdown: still critical keeps the deadline, else it stops.
    #[test]
    fn reconnecting_keeps_the_deadline_or_cancels() {
        let mut s = Sim::new(cfg());
        s.read(&ups(80.0, 3000.0));
        s.lost(70.0);
        assert_eq!(s.t.remaining(s.now).unwrap().reason, Reason::LinkLost);
        let left = s.left().unwrap();
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), Some(left));
        // The battery is the reason now, so the link-loss setting no longer matters.
        assert_eq!(s.t.remaining(s.now).unwrap().reason, Reason::LowBattery);
        s.set(ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        });
        assert_eq!(s.left(), Some(left));
        assert_eq!(s.run(60.0).unwrap().0, left);

        for back in [status("OL CHRG"), ups(80.0, 3000.0)] {
            let mut s = Sim::new(cfg());
            s.read(&ups(80.0, 3000.0));
            s.lost(70.0);
            s.take_log();
            s.read(&back);
            assert_eq!(s.left(), None);
            assert_eq!(s.take_log(), [cancelled(CancelCause::Recovered, Reason::LinkLost)]);
            assert_eq!(s.run(50.0), None);
        }
    }

    /// P5: on battery, then the connection is gone for 60 seconds.
    #[test]
    fn losing_the_connection_on_battery_starts_the_countdown() {
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        assert_eq!(s.lost(59.0), None);
        // The rounds are five seconds: at 60.
        assert_eq!(s.take_log(), [started(Reason::LinkLost)]);
        assert_eq!(s.left(), Some(30.0));
        assert_eq!(s.lost(60.0).unwrap().1.reason, Reason::LinkLost);
    }

    #[test]
    fn the_connection_counts_as_lost_after_a_minute_not_before() {
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        s.fail();
        s.fail();
        s.run(59.75);
        assert_eq!(s.left(), None);
        s.run(0.25);
        assert_eq!(s.left(), Some(30.0));
    }

    /// The exceptions: on mains, never connected, a self-test, switched off.
    #[test]
    fn a_lost_connection_alone_does_not_shut_down() {
        let off = ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        };
        let disabled = ShutdownConfig {
            enabled: false,
            ..cfg()
        };
        for (c, last, testing) in [
            (cfg(), Some("OL"), false),
            (cfg(), Some("OL CHRG LB"), false),
            (cfg(), Some("OL FSD"), false),
            (cfg(), Some("OBSERVED"), false),
            (cfg(), Some(""), false),
            (cfg(), None, false),
            (cfg(), Some("OB DISCHRG"), true),
            (off, Some("OB DISCHRG"), false),
            (disabled, Some("OB DISCHRG"), false),
        ] {
            let mut s = Sim::new(c);
            if let Some(l) = last {
                s.t.reading(s.at(), UPS, &status(l), testing);
            }
            assert_eq!(s.lost(590.0), None, "{last:?} {testing}");
            assert!(s.take_log().is_empty(), "{last:?} {testing}");
        }
    }

    /// With a long poll interval the last reading is a minute old although nothing is wrong,
    /// and one dropped poll is not a lost connection.
    #[test]
    fn a_long_poll_interval_is_not_a_lost_connection() {
        let mut s = Sim::new(cfg());
        for _ in 0..5 {
            s.read(&ups(90.0, 3000.0));
            assert_eq!(s.run(65.0), None);
        }
        s.fail();
        assert!(s.t.urgent(), "asks for a quick second try");
        assert_eq!(s.run(5.0), None);
        s.read(&ups(90.0, 3000.0));
        assert_eq!(s.run(65.0), None);
        assert!(s.take_log().is_empty());
    }

    /// I5: on battery the next poll comes soon, whatever was heard since; on mains it does not.
    #[test]
    fn on_battery_the_next_poll_is_urgent() {
        for enabled in [true, false] {
            let mut s = Sim::new(ShutdownConfig { enabled, ..cfg() });
            assert!(!s.t.urgent());
            for st in ["OB", "OB CAL", "OB FSD"] {
                s.read(&status("OL"));
                assert!(!s.t.urgent() && !s.t.busy());
                s.fail();
                assert!(!s.t.urgent(), "failed on mains");
                s.read(&status(st));
                assert!(s.t.urgent() && s.t.busy(), "{st}");
                s.read(&status("WAIT"));
                assert!(s.t.urgent(), "{st}, then WAIT");
                s.fail();
                assert!(s.t.urgent(), "{st}, then failed");
            }
            s.read(&status("OL CHRG"));
            assert!(!s.t.urgent());
        }
    }

    /// S9: the PC is still there after the action. Nothing is known about the UPS since, so an
    /// FSD without its state waits for the next one.
    #[test]
    fn without_a_last_reading_a_forced_shutdown_waits_for_the_state() {
        for (next, counts) in [("OL FSD", true), ("OB FSD", true), ("OL", false)] {
            let mut s = Sim::new(trusting());
            s.read(&status("OL"));
            s.read(&status("OL FSD"));
            assert!(s.run(60.0).is_some());
            s.t.finished(s.at(), true);
            s.run(61.0);
            s.take_log();
            for nothing in ["FSD WAIT", "FSD"] {
                s.read(&status(nothing));
                assert_eq!(s.run(60.0), None, "{nothing:?}");
            }
            assert!(s.take_log().is_empty());
            s.read(&status(next));
            assert_eq!(s.left().is_some(), counts, "{next}");
        }
    }

    /// The last reading is dropped: another UPS, monitoring off, the action ran, a sleep.
    /// Only a new reading counts again.
    #[test]
    fn the_last_reading_is_forgotten() {
        type Step = fn(&mut Sim);
        let steps: [(&str, Step); 4] = [
            ("another UPS", |s| {
                s.t.configure(s.at(), Some("ups@other:3493"), cfg());
                s.t.configure(s.at(), Some(UPS), cfg());
            }),
            ("monitoring off", |s| {
                s.t.configure(s.at(), None, cfg());
                s.t.configure(s.at(), Some(UPS), cfg());
            }),
            ("the action ran", |s| {
                s.read(&ups(10.0, 60.0));
                assert!(s.run(60.0).is_some());
                assert!(!s.t.finished(s.at(), true));
            }),
            ("sleep", |s| s.sleep(3600.0)),
        ];
        for (what, step) in steps {
            let mut s = Sim::new(cfg());
            s.read(&ups(90.0, 3000.0));
            step(&mut s);
            assert_eq!(s.lost(600.0), None, "{what}");
            assert_eq!(s.left(), None, "{what}");
            s.read(&ups(90.0, 3000.0));
            assert!(s.lost(600.0).is_some(), "{what}: judged again after a reading");
        }
    }

    /// Another UPS or monitoring off ends a running countdown too.
    #[test]
    fn a_countdown_belongs_to_one_ups() {
        for source in [Some("ups@other:3493"), None] {
            let mut s = Sim::new(cfg());
            s.read(&ups(10.0, 60.0));
            let ch = s.t.configure(s.at(), source, cfg());
            assert_eq!(ch, [cancelled(CancelCause::Settings, Reason::LowBattery)]);
            // A poll of the old one that was still under way does not count.
            s.read(&ups(10.0, 60.0));
            assert_eq!(s.run(120.0), None);
        }
    }

    /// The PC slept during a countdown: nothing runs on waking up, even with the deadline long
    /// past, whichever call comes first.
    #[test]
    fn waking_up_does_not_run_an_old_countdown() {
        for first in 0..3 {
            let mut s = Sim::new(cfg());
            s.read(&ups(10.0, 60.0));
            s.run(5.0);
            s.take_log();
            s.sleep(7200.0);
            match first {
                0 => s.log = s.t.tick(s.at()),
                1 => {
                    let (r, ch) = s.t.shutdown_now(s.at());
                    assert_eq!(r, Err(Refused::NoCountdown));
                    s.log = ch;
                }
                _ => {
                    s.fail();
                }
            }
            assert_eq!(s.take_log(), [cancelled(CancelCause::Slept, Reason::LowBattery)]);
            assert_eq!(s.t.take_job(), None);
            assert_eq!(s.lost(300.0), None);
            // Still critical once connected: a full countdown.
            s.read(&ups(10.0, 60.0));
            assert_eq!(s.left(), Some(30.0));
        }
        // Cancelled right on waking up: stays cancelled.
        let mut s = Sim::new(cfg());
        s.read(&ups(10.0, 60.0));
        s.sleep(7200.0);
        assert_eq!(s.cancel(), Cancel::Done);
        s.read(&ups(10.0, 60.0));
        assert_eq!(s.left(), None);
    }

    /// A clock that stands still or goes back never shortens or prolongs anything by itself;
    /// pauses short of a sleep only delay the action.
    #[test]
    fn odd_clocks() {
        let at = |t: f64| Clock {
            time: secs(t),
            asleep: None,
        };
        let mut s = Sim::new(cfg());
        s.read(&ups(10.0, 60.0));
        for t in [990.0, 0.0, 1000.0, 1000.0] {
            assert!(s.t.tick(at(t)).is_empty());
            assert_eq!(s.t.take_job(), None);
        }
        assert_eq!(s.t.remaining(secs(0.0)).unwrap().time, secs(1030.0));
        s.t.reading(at(5.0), UPS, &ups(10.0, 60.0), false);
        assert_eq!(s.left(), Some(30.0));
        for _ in 0..3 {
            s.now += secs(9.0);
            assert!(s.t.tick(s.at()).is_empty());
            assert_eq!(s.t.take_job(), None);
        }
        s.now += secs(9.0);
        s.t.tick(s.at());
        assert!(s.t.take_job().is_some());
        // No overflow.
        let mut s = Sim::new(ShutdownConfig {
            delay_seconds: u64::MAX,
            ..cfg()
        });
        s.read(&ups(10.0, 60.0));
        assert_eq!(s.run(5.0), None);
        s.t.tick(Clock {
            time: Duration::MAX,
            asleep: Some(Duration::ZERO),
        });
    }

    /// P3: the action is the one set when it runs; the delay applies from the next countdown.
    #[test]
    fn a_changed_action_applies_at_once() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(10.0);
        s.set(ShutdownConfig {
            stop_type: StopAction::Hibernate,
            delay_seconds: 300,
            ..cfg()
        });
        assert_eq!(s.t.remaining(s.now).unwrap().action, StopAction::Hibernate);
        assert_eq!(s.left(), Some(20.0));
        assert_eq!(s.run(60.0).unwrap().1.action, StopAction::Hibernate);
    }

    /// P2: switching the automatic shutdown off ends the countdown and the user's cancel.
    #[test]
    fn switching_off_and_on_starts_afresh() {
        let off = ShutdownConfig {
            enabled: false,
            ..cfg()
        };
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.cancel(), Cancel::Done);
        assert!(s.t.user_aborted());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), None);
        // No poll in between: the switch itself counts.
        s.set(off.clone());
        assert!(!s.t.user_aborted());
        s.set(cfg());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), Some(30.0));
        s.take_log();
        s.set(off);
        assert_eq!(s.left(), None);
        assert_eq!(s.take_log(), [cancelled(CancelCause::Settings, Reason::LowBattery)]);
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.run(60.0), None);
    }

    /// The link-loss setting switched off ends only a countdown it started.
    #[test]
    fn switching_link_loss_off() {
        let off = ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        };
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        s.lost(70.0);
        s.take_log();
        s.set(off.clone());
        assert_eq!(s.take_log(), [cancelled(CancelCause::Settings, Reason::LinkLost)]);
        assert_eq!(s.lost(120.0), None);
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.set(off);
        assert_eq!(s.left(), Some(30.0));
    }

    #[test]
    fn user_cancel_holds_until_conditions_clear() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.cancel(), Cancel::Done);
        assert_eq!(s.cancel(), Cancel::Nothing);
        s.read(&ups(18.0, 900.0));
        assert_eq!(s.left(), None);
        s.read(&ups(90.0, 900.0));
        assert!(!s.t.user_aborted());
        s.read(&ups(18.0, 900.0));
        assert_eq!(s.left(), Some(30.0));
        // Cancelled while disconnected: at once, and it does not come back.
        s.lost(10.0);
        assert_eq!(s.cancel(), Cancel::Done);
        assert_eq!(s.lost(600.0), None);
        assert_eq!(s.left(), None);
    }

    #[test]
    fn power_restored_cancels() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.take_log();
        s.read(&ups(80.0, 900.0));
        assert_eq!(s.take_log(), [cancelled(CancelCause::Recovered, Reason::LowBattery)]);
        assert_eq!(s.left(), None);
    }

    /// Only during a countdown, once, with the action set now.
    #[test]
    fn shutdown_now_runs_once() {
        let mut s = Sim::new(cfg());
        assert_eq!(s.t.shutdown_now(s.at()).0, Err(Refused::NoCountdown));
        s.read(&ups(90.0, 900.0));
        assert_eq!(s.t.shutdown_now(s.at()).0, Err(Refused::NoCountdown));
        assert_eq!(s.t.take_job(), None);
        s.read(&ups(20.0, 900.0));
        s.set(ShutdownConfig {
            stop_type: StopAction::Sleep,
            ..cfg()
        });
        assert_eq!(s.t.shutdown_now(s.at()).0, Ok(()));
        assert_eq!(s.t.shutdown_now(s.at()).0, Err(Refused::AlreadyRunning));
        assert_eq!(s.cancel(), Cancel::Running);
        assert_eq!(s.t.take_job().unwrap().action, StopAction::Sleep);
        assert_eq!(s.t.take_job(), None);
        assert!(!s.t.finished(s.at(), true));
        // Still critical, but Windows is shutting down: neither another countdown nor action.
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.t.shutdown_now(s.at()).0, Err(Refused::NoCountdown));
        assert_eq!(s.run(59.0), None);
        assert_eq!(s.left(), None);
        // Still here a minute later (something stopped the shutdown): counted down again.
        s.run(2.0);
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), Some(30.0));
    }

    /// Cancel and expiry at the same moment: whichever is handled first, never both.
    #[test]
    fn cancel_or_expiry_never_both() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(29.75);
        s.now += secs(0.25);
        assert_eq!(s.cancel(), Cancel::Done);
        assert_eq!(s.run(120.0), None);
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(29.75);
        s.now += secs(0.25);
        s.t.tick(s.at());
        assert_eq!(s.cancel(), Cancel::Running);
        assert!(s.t.take_job().is_some());
    }

    /// The action fails: "shut down now" falls back to the countdown, an expired one to a new
    /// countdown after a pause, connected or not. Never a try per round.
    #[test]
    fn a_failed_action_is_tried_again_after_a_pause() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(10.0);
        assert_eq!(s.t.shutdown_now(s.at()).0, Ok(()));
        assert!(s.t.take_job().is_some());
        assert_eq!(s.left(), Some(20.0), "still shown");
        assert!(s.t.finished(s.at(), false));
        assert_eq!(s.left(), Some(20.0));
        assert_eq!(s.run(60.0).unwrap().0, 20.0);
        assert!(!s.t.finished(s.at(), false));
        s.take_log();
        // Disconnected meanwhile: the last reading still counts.
        let (t, _) = s.lost(300.0).unwrap();
        assert!((90.0..96.0).contains(&t), "60 s pause + 30 s countdown: {t}");
        assert_eq!(s.take_log(), [started(Reason::LinkLost)]);
        // Cancelled during the pause: no further try.
        assert!(!s.t.finished(s.at(), false));
        assert_eq!(s.cancel(), Cancel::Done);
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.lost(300.0), None);
        // Recovered while a manual try was failing: the old countdown does not come back.
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.t.shutdown_now(s.at()).0.unwrap();
        s.read(&status("OL"));
        assert!(!s.t.finished(s.at(), false));
        assert_eq!(s.run(120.0), None);
    }

    /// Hibernate and sleep return after waking up; the UPS is judged again at once then.
    #[test]
    fn after_waking_up_from_the_action() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(60.0).unwrap();
        s.sleep(7200.0);
        assert!(!s.t.finished(s.at(), true));
        assert_eq!(s.lost(300.0), None, "the network is not up yet");
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), Some(30.0));
    }

    /// I2: the PC stood still for a while without sleeping. The countdown and the last reading
    /// stay: the NAS may never come back to be read again.
    #[test]
    fn a_stall_is_not_a_sleep() {
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        s.lost(70.0);
        s.now += secs(15.0);
        s.fail();
        assert_eq!(s.left(), Some(5.0));
        s.now += secs(20.0);
        assert!(s.t.tick(s.at()).is_empty());
        assert_eq!(s.t.take_job().unwrap().reason, Reason::LinkLost);
        // The action blocks for long and fails: tried again without a new reading.
        s.now += secs(40.0);
        assert!(!s.t.finished(s.at(), false));
        s.take_log();
        assert!(s.lost(300.0).is_some());
        // Before the countdown.
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        s.fail();
        s.fail();
        s.now += secs(100.0);
        assert!(s.run(60.0).is_some());
    }

    /// Standing still for minutes without known sleep (Modern Standby, perhaps): a countdown
    /// starts again in full, so nobody finds the PC shutting down on waking it, and a lost
    /// connection has to be lost again. It still shuts down.
    #[test]
    fn a_very_long_stall_starts_the_countdown_again() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(10.0);
        s.now += secs(3600.0);
        s.t.tick(s.at());
        assert_eq!(s.t.take_job(), None);
        assert_eq!(s.left(), Some(30.0));
        assert_eq!(s.lost(60.0).unwrap().0, 30.0);
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 3000.0));
        s.fail();
        s.fail();
        s.now += secs(3600.0);
        s.t.tick(s.at());
        assert_eq!(s.left(), None);
        assert!(s.lost(60.0).is_some());
    }

    /// The sleep clock is exact only to a few timer ticks, and may be unknown at times.
    #[test]
    fn jitter_of_the_sleep_clock_is_not_a_sleep() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        for i in 0..100 {
            s.now += secs(0.25);
            let asleep = match i % 4 {
                0 => Some(s.asleep + secs(0.016)),
                1 => Some(s.asleep - secs(0.016)),
                2 => None,
                _ => Some(s.asleep),
            };
            let ch = s.t.tick(Clock { time: s.now, asleep });
            assert!(ch.is_empty());
        }
        assert_eq!(s.left(), Some(5.0));
        // A sleep while the clock was unknown is noticed as soon as it is known again.
        s.now += secs(100.0);
        s.asleep += secs(100.0);
        s.t.poll_failed(
            Clock {
                time: s.now,
                asleep: None,
            },
            UPS,
        );
        assert_eq!(s.t.tick(s.at()), [cancelled(CancelCause::Slept, Reason::LowBattery)]);
    }

    /// A request nobody started can be taken back; a started one cannot.
    #[test]
    fn withdrawing_shutdown_now() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.t.withdraw(), Withdrawn::Started);
        s.t.shutdown_now(s.at()).0.unwrap();
        assert!(s.t.busy() && s.t.taken().is_none());
        assert_eq!(s.t.withdraw(), Withdrawn::Resumed);
        assert_eq!(s.left(), Some(30.0));
        assert_eq!(s.t.take_job(), None);
        s.t.shutdown_now(s.at()).0.unwrap();
        s.t.take_job().unwrap();
        assert_eq!(s.t.withdraw(), Withdrawn::Started);
        assert!(s.t.busy() && s.t.taken().is_some());
        s.t.finished(s.at(), true);
        assert!(!s.t.busy() && s.t.taken().is_none());
    }

    /// S6: the power came back before anybody started the request.
    #[test]
    fn withdrawing_after_the_recovery() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.t.shutdown_now(s.at()).0.unwrap();
        s.read(&status("OL"));
        assert_eq!(s.t.withdraw(), Withdrawn::Over);
        assert_eq!((s.left(), s.t.take_job()), (None, None));
    }

    /// I3: a self-test excuses the battery only for a while, counted from its start.
    #[test]
    fn a_self_test_does_not_excuse_forever() {
        // Lost during the test.
        let mut s = Sim::new(cfg());
        s.t.reading(s.at(), UPS, &status("OB DISCHRG"), true);
        let (t, job) = s.lost(3600.0).expect("shuts down in the end");
        assert!((600.0..660.0).contains(&t), "{t}");
        assert_eq!(job.reason, Reason::LinkLost);
        // "In progress" for good: each reading must not start the time again.
        let mut s = Sim::new(cfg());
        for _ in 0..150 {
            s.t.reading(s.at(), UPS, &status("OB DISCHRG"), true);
            assert_eq!(s.run(5.0), None);
        }
        assert!(s.lost(100.0).is_some());
        // A later test has its own time.
        let mut s = Sim::new(cfg());
        s.t.reading(s.at(), UPS, &status("OB"), true);
        s.run(700.0);
        s.read(&status("OL"));
        s.t.reading(s.at(), UPS, &status("OB"), true);
        assert_eq!(s.lost(300.0), None);
        // A low battery counts during a test too.
        let mut s = Sim::new(cfg());
        s.t.reading(s.at(), UPS, &ups(10.0, 60.0), true);
        assert_eq!(s.left(), Some(30.0));
    }

    /// S2: a calibration (CAL) runs on battery on purpose, with the same limit.
    #[test]
    fn a_calibration_is_a_test() {
        let mut s = Sim::new(cfg());
        s.read(&status("OB CAL DISCHRG"));
        assert_eq!(s.lost(300.0), None);
        assert!(s.lost(600.0).is_some());
    }

    /// I4: the action already ran; a cancel is too late, but holds from then on.
    #[test]
    fn cancelling_after_the_action_ran_is_too_late() {
        let mut s = Sim::new(cfg());
        s.read(&ups(20.0, 900.0));
        s.run(60.0).unwrap();
        s.t.finished(s.at(), true);
        for _ in 0..2 {
            assert_eq!(s.cancel(), Cancel::AlreadyRan);
        }
        assert!(s.t.user_aborted());
        s.run(120.0);
        s.read(&ups(20.0, 900.0));
        assert_eq!(s.left(), None);
    }

    #[test]
    fn runtime_threshold_triggers() {
        let mut s = Sim::new(cfg());
        s.read(&ups(90.0, 60.0));
        assert_eq!(s.left(), Some(30.0));
    }

    #[test]
    fn only_on_battery() {
        let mut d = ups(10.0, 30.0);
        d.status = "OL CHRG".into();
        assert!(!ShutdownTracker::is_critical(&cfg(), &d), "recharging after an outage");
        d.status = "OB LB".into();
        d.battery_charge = Some(80.0);
        d.battery_runtime = Some(3000.0);
        assert!(ShutdownTracker::is_critical(&cfg(), &d), "the UPS says low battery");
        // Not trusted: FSD on line power is ignored, on battery it still counts.
        d.status = "OL FSD".into();
        assert!(!ShutdownTracker::is_critical(&cfg(), &d));
        d.status = "OB FSD".into();
        assert!(ShutdownTracker::is_critical(&cfg(), &d));
        // Trusted (not the default): FSD on line power counts too.
        d.status = "OL FSD".into();
        let trusting = ShutdownConfig {
            trust_fsd: true,
            ..cfg()
        };
        assert!(ShutdownTracker::is_critical(&trusting, &d));
    }

    fn trusting() -> ShutdownConfig {
        ShutdownConfig {
            trust_fsd: true,
            ..cfg()
        }
    }

    /// FSD already there on mains when the service starts (the NAS never cleared it) must not
    /// stop the PC after every start. Once it was gone, it counts.
    #[test]
    fn an_old_forced_shutdown_on_mains_is_ignored() {
        for old in ["OL FSD", "FSD OL", "OL CHRG FSD LB"] {
            let mut s = Sim::new(trusting());
            for _ in 0..3 {
                s.read(&status(old));
                assert_eq!(s.run(60.0), None, "{old}");
            }
            // Failed polls say nothing about it.
            assert_eq!(s.lost(300.0), None);
            s.read(&status(old));
            assert_eq!(s.left(), None, "{old}: not new after a lost connection");
            // Neither does an empty answer, or a driver that has not read the UPS yet.
            for nothing in ["", "  ", "WAIT"] {
                s.read(&status(nothing));
                s.read(&status(old));
                assert_eq!(s.left(), None, "{old} after {nothing:?}");
            }
            assert!(s.take_log().is_empty(), "{old}");
            s.read(&status("OL"));
            s.read(&status(old));
            assert_eq!(s.left(), Some(30.0), "{old}: a new one");
        }
        // Not accepted on mains: a new one does nothing either, as before.
        let mut s = Sim::new(cfg());
        for st in ["OL FSD", "OL", "OL FSD"] {
            s.read(&status(st));
            assert_eq!(s.left(), None);
        }
    }

    /// On battery nothing is held back: FSD, LB, the thresholds and a lost connection.
    #[test]
    fn an_old_forced_shutdown_changes_nothing_on_battery() {
        for c in [cfg(), trusting()] {
            for critical in [
                status("OB FSD"),
                status("FSD OB DISCHRG"),
                status("OB LB"),
                ups(20.0, 900.0),
                ups(90.0, 60.0),
            ] {
                // As the first reading.
                let mut s = Sim::new(c.clone());
                s.read(&critical);
                assert_eq!(s.left(), Some(30.0), "{critical:?}");
                // After an ignored one.
                let mut s = Sim::new(c.clone());
                s.read(&status("OL FSD"));
                s.read(&critical);
                assert_eq!(s.left(), Some(30.0), "{critical:?}");
                assert_eq!(s.run(60.0).unwrap().0, 30.0);
            }
            let mut s = Sim::new(c);
            s.read(&status("OL FSD"));
            s.read(&status("OB"));
            assert_eq!(s.left(), None);
            assert_eq!(s.lost(300.0).unwrap().1.reason, Reason::LinkLost);
        }
    }

    /// Back on mains with the same FSD still there: the power is back, the countdown ends.
    #[test]
    fn an_old_forced_shutdown_stays_old_through_an_outage() {
        let mut s = Sim::new(trusting());
        s.read(&status("OL FSD"));
        s.read(&status("OB FSD"));
        assert_eq!(s.left(), Some(30.0));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
        // Gone during the outage, then there again: new.
        s.read(&status("OB"));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), Some(30.0));
        // First seen on battery it was never ignored, so mains does not end it.
        let mut s = Sim::new(trusting());
        s.read(&status("OB FSD"));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), Some(30.0));
    }

    /// Not there before the connection was lost, there afterwards: a new one.
    #[test]
    fn a_forced_shutdown_during_a_lost_connection_is_new() {
        let mut s = Sim::new(trusting());
        s.read(&status("OL"));
        assert_eq!(s.lost(300.0), None);
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), Some(30.0));
        // Failures before the first reading do not make that reading a later one.
        let mut s = Sim::new(trusting());
        s.lost(60.0);
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
    }

    /// What counts as a start: another UPS, or monitoring switched on again. Settings of the
    /// automatic shutdown do not, whether or not it is on meanwhile.
    #[test]
    fn what_makes_a_forced_shutdown_old_or_new() {
        for source in [Some("ups@other:3493"), None] {
            let mut s = Sim::new(trusting());
            s.read(&status("OL"));
            s.t.configure(s.at(), source, trusting());
            s.set(trusting());
            s.read(&status("OL FSD"));
            assert_eq!(s.left(), None, "{source:?}");
            s.read(&status("OL"));
            s.read(&status("OL FSD"));
            assert_eq!(s.left(), Some(30.0), "{source:?}");
        }
        let off = ShutdownConfig {
            enabled: false,
            ..trusting()
        };
        let mut s = Sim::new(off.clone());
        s.read(&status("OL FSD"));
        for c in [trusting(), cfg(), trusting(), off, trusting()] {
            s.set(c);
            s.read(&status("OL FSD"));
            assert_eq!(s.left(), None);
        }
        // Settings changed during a countdown on battery.
        s.read(&status("OB FSD"));
        s.set(ShutdownConfig {
            delay_seconds: 90,
            ..trusting()
        });
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
        // One that came later is no old one: it counts as soon as it is accepted.
        let mut s = Sim::new(cfg());
        s.read(&status("OL"));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
        s.set(trusting());
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), Some(30.0));
    }

    /// Waking up is like a start: with "sleep" as the action, an FSD the NAS never clears
    /// would send the PC back to sleep each time. On battery it still counts.
    #[test]
    fn a_forced_shutdown_found_on_waking_up_is_old() {
        let mut s = Sim::new(ShutdownConfig {
            stop_type: StopAction::Sleep,
            ..trusting()
        });
        s.read(&status("OL"));
        s.read(&status("OL FSD"));
        assert!(s.run(60.0).is_some());
        s.sleep(7200.0);
        s.t.finished(s.at(), true);
        s.read(&status("OL FSD"));
        assert_eq!(s.run(120.0), None);
        s.read(&status("OB FSD"));
        assert_eq!(s.left(), Some(30.0));
        // An ignored one stays ignored, also when the first reading is on battery.
        let mut s = Sim::new(trusting());
        s.read(&status("OL FSD"));
        s.sleep(7200.0);
        s.read(&status("OB FSD"));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
    }

    /// The PC went to sleep for an FSD on mains, and Windows does not count it as a sleep
    /// (Modern Standby, perhaps): awake again, the same FSD does not send it back.
    #[test]
    fn a_forced_shutdown_obeyed_with_sleep_is_old_afterwards() {
        for action in [StopAction::Sleep, StopAction::Hibernate, StopAction::Shutdown] {
            for pause in [1.0, 100.0, 3600.0] {
                for ok in [true, false] {
                    let ran = || {
                        let mut s = Sim::new(ShutdownConfig {
                            stop_type: action,
                            ..trusting()
                        });
                        s.read(&status("OL"));
                        s.read(&status("OL FSD"));
                        assert_eq!(s.run(60.0).unwrap().1.action, action);
                        s.t.finished(s.at(), ok);
                        s.now += secs(pause);
                        s.run(61.0);
                        s
                    };
                    let what = format!("{action:?} {pause} {ok}");
                    let mut s = ran();
                    s.read(&status("OL FSD"));
                    // Still here after a shutdown, or the action failed: once more, as before.
                    let again = action == StopAction::Shutdown || !ok;
                    assert_eq!(s.left().is_some(), again, "{what}");
                    if !again {
                        assert_eq!(s.run(300.0), None, "{what}");
                    }
                    s.read(&status("OL"));
                    s.read(&status("OL FSD"));
                    assert_eq!(s.left(), Some(30.0), "{what}: a new one");
                    let mut s = ran();
                    s.read(&status("OB FSD"));
                    assert_eq!(s.left(), Some(30.0), "{what}: on battery");
                    // The lost connection is judged by the readings after waking up.
                    if ok {
                        let mut s = ran();
                        s.read(&status("OB"));
                        assert!(s.lost(300.0).is_some(), "{what}");
                    }
                }
            }
        }
        // The user's cancel holds as before.
        let mut s = Sim::new(ShutdownConfig {
            stop_type: StopAction::Sleep,
            ..trusting()
        });
        s.read(&status("OL"));
        s.read(&status("OL FSD"));
        s.cancel();
        s.read(&status("OL FSD"));
        assert!(s.left().is_none() && s.t.user_aborted());
    }

    /// The action failed for a new FSD: tried again after the pause, as for any other reason.
    #[test]
    fn a_failed_action_keeps_a_new_forced_shutdown() {
        let mut s = Sim::new(trusting());
        s.read(&status("OL"));
        s.read(&status("OL FSD"));
        s.run(60.0).unwrap();
        s.t.finished(s.at(), false);
        s.run(61.0);
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), Some(30.0));
    }

    /// upsd puts FSD in front of whatever the driver says; while the driver starts again that is
    /// "WAIT" or nothing. On mains an ignored FSD stays ignored, and nothing is concluded yet.
    #[test]
    fn a_forced_shutdown_without_ups_state_waits_for_one() {
        for nothing in ["FSD WAIT", "FSD", "WAIT FSD", " FSD  WAIT "] {
            // Ignored already.
            let mut s = Sim::new(trusting());
            s.read(&status("FSD OL"));
            s.read(&status(nothing));
            assert_eq!(s.run(60.0), None, "{nothing:?}");
            s.read(&status("FSD OL"));
            assert_eq!(s.left(), None, "{nothing:?}");
            // As the first reading: the next one with a state decides.
            for (next, counts) in [("FSD OL", false), ("FSD OB", true)] {
                let mut s = Sim::new(trusting());
                s.read(&status(nothing));
                assert_eq!(s.lost(300.0), None, "{nothing:?}");
                s.read(&status(next));
                assert_eq!(s.left().is_some(), counts, "{nothing:?} {next}");
                s.read(&status(nothing));
                assert_eq!(s.left().is_some(), counts, "{nothing:?} {next}: stays");
            }
            // A new one (it was gone before) counts at once.
            let mut s = Sim::new(trusting());
            s.read(&status("OL"));
            s.read(&status(nothing));
            assert_eq!(s.left(), Some(30.0), "{nothing:?}");
            // Not accepted on mains.
            let mut s = Sim::new(cfg());
            s.read(&status("OL"));
            s.read(&status(nothing));
            assert_eq!(s.lost(300.0), None, "{nothing:?}");
        }
    }

    /// A reading without UPS state neither ends a countdown nor starts it again.
    #[test]
    fn a_reading_without_ups_state_keeps_the_countdown() {
        for nothing in ["FSD WAIT", "FSD", "WAIT", ""] {
            for (c, first, then) in [
                (trusting(), "OL", "OL FSD"),
                (trusting(), "OL FSD", "OB FSD"),
                (cfg(), "OL", "OB FSD"),
                (cfg(), "OL", "OB LB"),
            ] {
                let what = format!("{nothing:?} after {then}");
                let mut s = Sim::new(c);
                s.read(&status(first));
                s.read(&status(then));
                s.run(10.0);
                s.take_log();
                s.read(&status(nothing));
                assert_eq!(s.left(), Some(20.0), "{what}");
                assert!(s.take_log().is_empty(), "{what}");
                assert_eq!(s.run(60.0).unwrap().0, 20.0, "{what}");
            }
        }
        // Cancelled by the user: that stays, too.
        let mut s = Sim::new(cfg());
        s.read(&status("OB FSD"));
        s.cancel();
        s.read(&status("FSD WAIT"));
        s.read(&status("OB FSD"));
        assert_eq!(s.left(), None);
    }

    /// On battery at the last reading with a state, then only "FSD WAIT": on battery an FSD
    /// counts, accepted on mains or not. Only "WAIT": as if the connection were lost.
    #[test]
    fn on_battery_a_missing_ups_state_does_not_prevent_the_shutdown() {
        for c in [cfg(), trusting()] {
            let c = ShutdownConfig {
                on_link_loss: false,
                ..c
            };
            for first in ["OL", "OL FSD"] {
                let mut s = Sim::new(c.clone());
                s.read(&status(first));
                s.read(&status("OB"));
                s.read(&status("FSD WAIT"));
                assert_eq!(s.left(), Some(30.0), "{first}");
                // Back on mains: over (an accepted new FSD is another matter).
                s.read(&status("OL"));
                assert_eq!(s.left(), None);
            }
        }
        for on_link_loss in [true, false] {
            let mut s = Sim::new(ShutdownConfig { on_link_loss, ..cfg() });
            s.read(&status("OB"));
            let mut job = None;
            for _ in 0..30 {
                s.read(&status("WAIT"));
                job = job.or(s.run(5.0));
            }
            assert_eq!(job.is_some(), on_link_loss);
            assert!(job.is_none_or(|j| j.1.reason == Reason::LinkLost));
        }
    }

    /// I4: how old the last reading on battery may be for an FSD without UPS state.
    #[test]
    fn an_old_battery_reading_does_not_confirm_a_forced_shutdown() {
        let limit = Limits::default().link_loss.as_secs_f64();
        for c in [cfg(), trusting()] {
            for on_link_loss in [true, false] {
                for nothing in ["FSD WAIT", "FSD"] {
                    for (age, counts) in [(0.0, true), (limit, true), (limit + 0.001, false), (7200.0, false)] {
                        let what = format!("{nothing:?} {age} {on_link_loss}");
                        let mut s = Sim::new(ShutdownConfig {
                            on_link_loss,
                            ..c.clone()
                        });
                        s.read(&status("OL"));
                        s.read(&status("OB"));
                        s.now += secs(age);
                        s.read(&status(nothing));
                        assert_eq!(s.left().is_some(), counts, "{what}");
                    }
                }
            }
        }
        // Readings without a state do not make the last one younger.
        let mut s = Sim::new(ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        });
        s.read(&status("OB"));
        for _ in 0..13 {
            s.read(&status("WAIT"));
            s.run(5.0);
        }
        s.read(&status("FSD WAIT"));
        assert_eq!(s.left(), None);
    }

    /// The server is back hours after an outage, its driver not yet: the power may be, too.
    #[test]
    fn back_hours_later_the_next_state_decides() {
        for (trust, next, counts) in [
            (false, "OL FSD", false),
            (true, "OL FSD", true),
            (false, "OB FSD", true),
            (true, "OB FSD", true),
            (true, "OL", false),
        ] {
            let mut s = Sim::new(ShutdownConfig {
                on_link_loss: false,
                trust_fsd: trust,
                ..cfg()
            });
            s.read(&status("OL"));
            s.read(&status("OB"));
            assert_eq!(s.lost(7200.0), None);
            for _ in 0..5 {
                s.read(&status("FSD WAIT"));
                assert_eq!(s.run(60.0), None, "{trust} {next}");
            }
            assert!(s.take_log().is_empty());
            s.read(&status(next));
            assert_eq!(s.left().is_some(), counts, "{trust} {next}");
        }
        // Ignored since the start: still so.
        let mut s = Sim::new(ShutdownConfig {
            on_link_loss: false,
            ..trusting()
        });
        s.read(&status("OL FSD"));
        s.read(&status("OB FSD"));
        s.cancel();
        assert_eq!(s.lost(7200.0), None);
        s.read(&status("FSD WAIT"));
        s.read(&status("OL FSD"));
        assert_eq!(s.left(), None);
    }

    /// The lost connection is judged as before, and what runs or was cancelled stays.
    #[test]
    fn a_late_forced_shutdown_changes_nothing_else() {
        let mut s = Sim::new(cfg());
        s.read(&status("OB"));
        s.now += secs(61.0);
        s.read(&status("FSD WAIT"));
        assert_eq!(s.left(), None, "one reading is no lost connection");
        s.read(&status("FSD WAIT"));
        s.run(0.25);
        assert_eq!(s.take_log(), [started(Reason::LinkLost)]);
        s.run(9.75);
        let left = s.left().unwrap();
        s.read(&status("FSD WAIT"));
        assert_eq!(s.left(), Some(left));
        assert!(s.take_log().is_empty());
        assert_eq!(s.run(60.0).unwrap().1.reason, Reason::LinkLost);
        // Started by a low battery, a long countdown.
        let mut s = Sim::new(ShutdownConfig {
            delay_seconds: 600,
            ..cfg()
        });
        s.read(&status("OB LB"));
        s.run(100.0);
        s.read(&status("FSD WAIT"));
        assert_eq!(s.left(), Some(500.0));
        // Cancelled.
        s.cancel();
        s.read(&status("FSD WAIT"));
        assert!(s.left().is_none() && s.t.user_aborted());
        assert_eq!(s.lost(300.0), None);
        // A sleep: nothing is known about the battery any more.
        let mut s = Sim::new(cfg());
        s.read(&status("OB"));
        s.sleep(10.0);
        s.read(&status("FSD WAIT"));
        assert_eq!(s.left(), None);
    }

    /// Neither OL nor OB: other states, unknown words, another case, "WAIT" with something else.
    const POWER_UNKNOWN: [&str; 20] = [
        "BYPASS",
        "OFF",
        "TRIM",
        "BOOST",
        "LB",
        "HB",
        "RB",
        "CHRG",
        "DISCHRG",
        "OVER",
        "ALARM",
        "CAL",
        "TEST",
        "ECO",
        "ol",
        "ob lb",
        "OBLB",
        "WAIT ALARM",
        "OFF LB",
        "ALARM BYPASS RB",
    ];

    #[test]
    fn only_ol_and_ob_tell_about_the_power() {
        for st in ["OB", "OB LB", "OB CAL", "OB BYPASS", "OL OB", "FSD OB", " OB "] {
            assert!(power_known(st), "{st:?}");
        }
        for st in ["OL", "OL CHRG", "OL BYPASS", "OL OFF", "TRIM OL", "FSD OL"] {
            assert!(power_known(st), "{st:?}");
        }
        for st in ["", "  ", "WAIT", "FSD", "FSD WAIT"].iter().chain(&POWER_UNKNOWN) {
            assert!(!power_known(st) && !power_known(&format!("FSD {st}")), "{st:?}");
        }
    }

    /// It neither ends a countdown nor starts it again; the next reading that tells about the
    /// power does.
    #[test]
    fn a_reading_without_power_state_keeps_the_countdown() {
        for st in POWER_UNKNOWN {
            for (c, by_link) in [(cfg(), false), (trusting(), false), (cfg(), true), (trusting(), true)] {
                for fsd in ["", "FSD "] {
                    let st = format!("{fsd}{st}");
                    let what = format!("{st:?} {by_link} {}", c.trust_fsd);
                    let counting = || {
                        let mut s = Sim::new(c.clone());
                        if by_link {
                            s.read(&status("OB"));
                            // Starts at 60 seconds.
                            assert_eq!(s.lost(70.0), None);
                        } else {
                            s.read(&status("OB LB"));
                            assert_eq!(s.run(10.0), None);
                        }
                        s.take_log();
                        s.read(&status(&st));
                        assert_eq!(s.left(), Some(20.0), "{what}");
                        s.run(5.0);
                        s.read(&status(&st));
                        assert_eq!(s.left(), Some(15.0), "{what}");
                        assert!(s.take_log().is_empty(), "{what}");
                        s
                    };
                    assert_eq!(counting().run(60.0).map(|r| r.0), Some(15.0), "{what}");
                    let mut s = counting();
                    s.read(&status("OB LB"));
                    assert_eq!(s.left(), Some(15.0), "{what}");
                    let mut s = counting();
                    s.read(&status("OL"));
                    assert_eq!(s.left(), None, "{what}");
                    assert!(
                        matches!(
                            s.take_log()[..],
                            [Change::Cancelled {
                                cause: CancelCause::Recovered,
                                ..
                            }]
                        ),
                        "{what}"
                    );
                }
            }
        }
    }

    /// On battery at the last reading that told about the power: after a minute it is as if the
    /// connection were lost, with the same setting. LB or DISCHRG alone is no outage.
    #[test]
    fn readings_without_power_state_count_as_a_lost_connection() {
        let off = ShutdownConfig {
            on_link_loss: false,
            ..cfg()
        };
        // CAL is a test, see below.
        for st in POWER_UNKNOWN.into_iter().filter(|s| *s != "CAL") {
            for (c, last, counts) in [
                (cfg(), Some("OB"), true),
                (cfg(), Some("OL OB"), true),
                (off.clone(), Some("OB"), false),
                (cfg(), Some("OL"), false),
                (cfg(), Some("OL BYPASS"), false),
                (cfg(), None, false),
            ] {
                let what = format!("{st:?} after {last:?}, {}", c.on_link_loss);
                let mut s = Sim::new(c);
                if let Some(l) = last {
                    s.read(&status(l));
                }
                for _ in 0..12 {
                    assert_eq!(s.left(), None, "{what}");
                    s.read(&status(st));
                    s.run(5.0);
                }
                let log = s.take_log();
                assert_eq!(log, [started(Reason::LinkLost)][..usize::from(counts)], "{what}");
                assert_eq!(s.left(), counts.then_some(30.0), "{what}");
                s.read(&status(st));
                assert_eq!(s.run(60.0).is_some(), counts, "{what}");
            }
            // One reading is no lost connection, two are, also with a failed poll between them.
            let mut s = Sim::new(cfg());
            s.read(&status("OB"));
            s.now += secs(61.0);
            s.read(&status(st));
            s.run(5.0);
            assert_eq!(s.left(), None, "{st:?}");
            s.fail();
            s.run(0.25);
            assert_eq!(s.left(), Some(30.0), "{st:?}");
        }
    }

    /// The user's cancel and the pause after the action hold until a reading tells that the
    /// power is back.
    #[test]
    fn a_reading_without_power_state_clears_nothing() {
        for st in POWER_UNKNOWN {
            for fsd in ["", "FSD "] {
                let st = status(&format!("{fsd}{st}"));
                let what = &st.status;
                let mut s = Sim::new(trusting());
                s.read(&status("OB LB"));
                s.cancel();
                s.read(&st);
                assert!(s.t.user_aborted(), "{what}");
                s.read(&status("OB LB"));
                assert_eq!(s.left(), None, "{what}");
                s.read(&st);
                assert_eq!(s.lost(300.0), None, "{what}");
                s.read(&status("OL"));
                s.read(&status("OB LB"));
                assert_eq!(s.left(), Some(30.0), "{what}");
                for ok in [true, false] {
                    let mut s = Sim::new(trusting());
                    s.read(&status("OB LB"));
                    s.run(60.0).unwrap();
                    s.t.finished(s.at(), ok);
                    s.run(10.0);
                    s.read(&st);
                    s.read(&status("OB LB"));
                    assert_eq!(s.left(), None, "{what} {ok}");
                    s.run(49.75);
                    s.read(&status("OB LB"));
                    assert_eq!(s.left(), None, "{what} {ok}");
                    s.run(0.25);
                    s.read(&status("OB LB"));
                    assert_eq!(s.left(), Some(30.0), "{what} {ok}");
                }
            }
        }
    }

    /// FSD with a state that does not tell about the power: accepted on mains it counts, also
    /// one that is ignored on mains since the start; else only up to a minute after a reading
    /// on battery.
    #[test]
    fn a_forced_shutdown_without_power_state() {
        let limit = Limits::default().link_loss.as_secs_f64();
        for st in POWER_UNKNOWN {
            let st = format!("FSD {st}");
            for first in [None, Some("OL"), Some("OL FSD"), Some("OB")] {
                for (age, recent) in [(0.0, true), (limit, true), (limit + 0.001, false)] {
                    for c in [cfg(), trusting()] {
                        let counts = c.trust_fsd || (first == Some("OB") && recent);
                        let what = format!("{st:?} {age} s after {first:?}, {}", c.trust_fsd);
                        let mut s = Sim::new(c.clone());
                        if let Some(f) = first {
                            s.read(&status(f));
                        }
                        s.now += secs(age);
                        s.read(&status(&st));
                        assert_eq!(s.left().is_some(), counts, "{what}");
                        if counts {
                            assert_eq!(s.take_log(), [started(Reason::LowBattery)], "{what}");
                        }
                        let mut s = Sim::new(ShutdownConfig { enabled: false, ..c });
                        if let Some(f) = first {
                            s.read(&status(f));
                        }
                        s.read(&status(&st));
                        assert_eq!(s.left(), None, "{what}, switched off");
                    }
                }
            }
        }
    }

    /// The action is decided but not done: should it fail or be taken back, the old countdown
    /// goes on.
    #[test]
    fn a_reading_without_power_state_during_the_action() {
        for st in POWER_UNKNOWN {
            for fsd in ["", "FSD "] {
                let st = format!("{fsd}{st}");
                for taken in [true, false] {
                    let mut s = Sim::new(cfg());
                    s.read(&status("OB LB"));
                    s.run(10.0);
                    s.t.shutdown_now(s.at()).0.unwrap();
                    if taken {
                        s.t.take_job().unwrap();
                    }
                    s.read(&status(&st));
                    if taken {
                        assert!(s.t.finished(s.at(), false), "{st:?}");
                    } else {
                        assert_eq!(s.t.withdraw(), Withdrawn::Resumed, "{st:?}");
                    }
                    assert_eq!(s.left(), Some(20.0), "{st:?} {taken}");
                }
            }
        }
    }

    /// Whether an FSD was there since the start is judged as before: a state without FSD means
    /// it is gone, and one first seen without OL is not an old one. "WAIT" tells neither.
    #[test]
    fn a_reading_without_power_state_still_follows_the_forced_shutdown() {
        for st in POWER_UNKNOWN {
            let with = format!("FSD {st}");
            for (before, counts) in [
                (vec![st], true),
                (vec!["OL FSD", st], true),
                (vec![with.as_str()], true),
                (vec!["OL FSD", with.as_str()], false),
            ] {
                let mut s = Sim::new(trusting());
                for b in &before {
                    s.read(&status(b));
                }
                s.read(&status("OL FSD"));
                assert_eq!(s.left().is_some(), counts, "{before:?}");
            }
        }
    }

    /// The ten minutes of a self-test go on as they are; CAL alone starts them.
    #[test]
    fn a_reading_without_power_state_does_not_move_a_test() {
        // Seconds until the countdown starts, with a reading every five.
        let until_started = |s: &mut Sim, st: &str| {
            for i in 0..400 {
                if !s.take_log().is_empty() {
                    return i * 5;
                }
                s.read(&status(st));
                s.run(5.0);
            }
            panic!("{st:?}: never started");
        };
        for st in POWER_UNKNOWN {
            for calibration in [false, true] {
                let mut s = Sim::new(cfg());
                if calibration {
                    s.read(&status("OB CAL"));
                } else {
                    s.t.reading(s.at(), UPS, &status("OB"), true);
                }
                assert_eq!(until_started(&mut s, st), 600, "{st:?} {calibration}");
            }
        }
        for testing in [false, true] {
            let mut s = Sim::new(cfg());
            s.read(&status("OB"));
            s.run(30.0);
            let st = if testing { "BYPASS" } else { "CAL" };
            s.t.reading(s.at(), UPS, &status(st), testing);
            assert_eq!(until_started(&mut s, st), 600, "{st}");
        }
        // Over with the next reading that tells about the power and is no test.
        let mut s = Sim::new(cfg());
        s.read(&status("CAL"));
        s.read(&status("OB"));
        assert_eq!(until_started(&mut s, "BYPASS"), 60);
    }

    /// The next poll stays urgent and a scheduled self-test waits, as after "WAIT".
    #[test]
    fn a_reading_without_power_state_leaves_the_battery_urgent() {
        for st in POWER_UNKNOWN {
            let mut s = Sim::new(cfg());
            s.read(&status(st));
            assert!(!s.t.urgent() && !s.t.busy(), "{st:?}");
            s.read(&status("OB"));
            s.read(&status(st));
            assert!(s.t.urgent() && s.t.busy(), "{st:?}");
            s.read(&status("OL"));
            s.read(&status(st));
            assert!(!s.t.urgent() && !s.t.busy(), "{st:?}");
        }
    }

    /// Missing or odd values start nothing (the parser drops NaN and infinities).
    #[test]
    fn missing_or_odd_values_are_not_critical() {
        let mut s = Sim::new(cfg());
        for st in ["", "   ", "OL", "OB", "ob lb", "OBLB", "\u{0}OB", "ＯＢ"] {
            s.read(&UpsData {
                status: st.into(),
                ..Default::default()
            });
            assert_eq!(s.left(), None, "{st:?}");
        }
        s.read(&ups(f64::NAN, f64::NAN));
        s.read(&ups(f64::INFINITY, 1e308));
        assert_eq!(s.left(), None);
        s.read(&ups(-5.0, 900.0));
        assert_eq!(s.left(), Some(30.0));
    }

    /// Any order of calls: never a panic, a job only out of a countdown and at most once, and
    /// none after a successful cancel until a new countdown started. An FSD that was there at
    /// the start does nothing on mains, a new one counts where it is accepted, and on battery
    /// any does; a reading that does not tell about the power never ends a countdown, and starts
    /// one only for an FSD: up to 60 s after a reading on battery, or one accepted on mains
    /// (without any UPS state only a new one).
    #[test]
    fn random_sequences_keep_the_invariants() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut s = Sim::new(cfg());
        let mut counting = false;
        let mut jobs = 0;
        // FSD as told by the readings: None: no state read since the start or a sleep;
        // Some(true): there since then, first seen on mains.
        let mut old: Option<bool> = None;
        // The last reading with a state: when, and whether on battery.
        let mut last: Option<(Duration, bool)> = None;
        // Counted, or for good reason not right now.
        let counted = |s: &Sim| match s.t.phase {
            Phase::Idle => false,
            Phase::Held { until, .. } => s.now < until,
            _ => true,
        };
        let (mut ignored, mut forced, mut kept, mut new, mut blind, mut late) = (0, 0, 0, 0, 0, 0);
        for i in 0..200_000 {
            let mut jump = false;
            s.now += match rnd(100) {
                0 => {
                    let d = secs(rnd(4000) as f64);
                    jump = true;
                    if rnd(2) == 0 {
                        s.asleep += d;
                        if d > secs(2.0) {
                            old = old.filter(|o| *o);
                            last = None;
                        }
                    }
                    d
                }
                _ => secs(rnd(1000) as f64 / 1000.0),
            };
            let before = counting;
            let mut asked = false;
            match rnd(12) {
                0 => {
                    s.read(&ups(rnd(100) as f64, 900.0));
                    (old, last) = (Some(false), Some((s.now, true)));
                }
                1 => {
                    let all = [
                        "OL",
                        "OB",
                        "OB LB",
                        "OL FSD",
                        "OL FSD",
                        "OB FSD",
                        "FSD WAIT",
                        "FSD",
                        "WAIT",
                        "",
                        "BYPASS",
                        "LB",
                        "FSD BYPASS",
                        "FSD OFF LB",
                    ];
                    let st = all[rnd(all.len() as u64) as usize];
                    let deadline = |s: &Sim| match s.t.phase {
                        Phase::Counting(c) => Some(c.deadline),
                        _ => None,
                    };
                    let was = deadline(&s);
                    let aborted = s.t.user_aborted;
                    s.read(&status(st));
                    let is = deadline(&s);
                    let fsd = flag(st, "FSD");
                    let may = s.t.cfg.enabled && !s.t.user_aborted;
                    if flag(st, "OL") || flag(st, "OB") {
                        let on_battery = flag(st, "OB");
                        last = Some((s.now, on_battery));
                        old = Some(fsd && old.unwrap_or(!on_battery));
                        if fsd && !on_battery && old == Some(true) {
                            assert_eq!(is, None, "step {i}: an old FSD counts on mains");
                            ignored += 1;
                        }
                        if fsd && on_battery && may {
                            assert!(counted(&s), "step {i}: FSD ignored on battery");
                            forced += 1;
                        }
                        if fsd && !on_battery && old == Some(false) && s.t.cfg.trust_fsd && may {
                            assert!(counted(&s), "step {i}: a new FSD ignored on mains");
                            new += 1;
                        }
                    } else {
                        assert_eq!(s.t.user_aborted, aborted, "step {i}: {st:?} cleared the cancel");
                        assert_eq!(s.t.last.map(|l| (l.at, l.on_battery)), last, "step {i}: {st:?}");
                        let recent = last.filter(|l| l.1).map(|l| s.now - l.0 <= secs(60.0));
                        let trust = s.t.cfg.trust_fsd;
                        let forces = if says_nothing(st) {
                            recent.unwrap_or(last.is_some() && trust && old == Some(false))
                        } else {
                            old = Some(fsd && old.unwrap_or(false));
                            trust || recent == Some(true)
                        };
                        if was.is_some() {
                            if !jump {
                                assert_eq!(is, was, "step {i}: {st:?} changed the countdown");
                                kept += 1;
                            }
                        } else if fsd && forces && may {
                            assert!(counted(&s), "step {i}: {st:?} ignored");
                            blind += 1;
                        } else {
                            assert_eq!(is, None, "step {i}: {st:?} started a countdown");
                            late += usize::from(fsd && may && recent == Some(false));
                        }
                    }
                }
                2 | 3 => s.fail(),
                4 if rnd(8) == 0 => {
                    if s.cancel() == Cancel::Done {
                        counting = false;
                        s.log.clear();
                    }
                }
                5 if rnd(8) == 0 => asked = s.t.shutdown_now(s.at()).0.is_ok(),
                6 if rnd(8) == 0 => s.set(ShutdownConfig {
                    enabled: rnd(4) != 0,
                    on_link_loss: rnd(2) == 0,
                    trust_fsd: rnd(2) == 0,
                    stop_type: [StopAction::Shutdown, StopAction::Sleep][rnd(2) as usize],
                    delay_seconds: rnd(40),
                    ..cfg()
                }),
                7 => {
                    let job = match s.t.phase {
                        Phase::Running { job, .. } => Some(job.action),
                        _ => None,
                    };
                    let ok = rnd(2) == 0;
                    if ok && job.is_some() {
                        last = None;
                        if job == Some(StopAction::Sleep) {
                            old = old.filter(|o| *o);
                        }
                    }
                    if s.t.finished(s.at(), ok) {
                        counting = true;
                    }
                }
                _ => s.log.extend(s.t.tick(s.at())),
            }
            for c in s.take_log() {
                counting = matches!(c, Change::Started { .. });
            }
            assert!(!asked || before, "step {i}: accepted without a countdown");
            if s.t.take_job().is_some() {
                assert!(before || counting, "step {i}: a job without a countdown");
                counting = false;
                jobs += 1;
            }
            assert_eq!(s.t.take_job(), None);
        }
        assert!(jobs > 50, "{jobs}");
        let seen = [ignored, forced, kept, new, blind, late];
        assert!(seen.iter().all(|n| *n > 20), "{seen:?}");
    }
}
