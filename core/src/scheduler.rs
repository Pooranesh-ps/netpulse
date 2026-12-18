//! Adaptive check scheduling and outage detection, as a pure state machine
//! (no I/O, no clock), so every transition is unit-tested.
//!
//!   Normal ──degraded──▶ Unstable ──N healthy checks──▶ Normal
//!     │                     │
//!     └──offline──▶ Suspect (quick re-checks) ──still offline──▶ Offline
//!                      │                                     │
//!                      └──online again: brief blip           └──online──▶ Unstable (recovering)

use crate::config::Config;
use crate::monitor::{Mode, OfflineCause, Verdict};
use std::time::Duration;

/// Healthy checks needed to leave the faster "unstable" interval.
const CALM_CHECKS: u32 = 6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Normal,
    Unstable { calm_left: u32 },
    Suspect { fails: u32, first_fail_ts: i64 },
    Offline { since_ts: i64, retry: Duration, cause: OfflineCause },
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Normal => "normal",
            State::Unstable { .. } => "unstable",
            State::Suspect { .. } => "suspect",
            State::Offline { .. } => "offline",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    OutageStarted { start_ts: i64, cause: OfflineCause },
    OutageEnded { start_ts: i64, end_ts: i64, reason: EndReason },
    /// Connection failed for less than the confirmation window.
    Blip { start_ts: i64, end_ts: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Recovered,
    /// The computer slept; we cannot know when the connection came back,
    /// so the outage is closed at the last moment we observed it.
    SystemSleep,
    EngineStopped,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Recovered => "recovered",
            EndReason::SystemSleep => "system_sleep",
            EndReason::EngineStopped => "engine_stopped",
        }
    }
}

pub struct Scheduler {
    pub state: State,
}

pub struct Decision {
    pub events: Vec<Event>,
    pub next_in: Duration,
    pub next_mode: Mode,
}

impl Scheduler {
    pub fn new() -> Scheduler {
        Scheduler { state: State::Normal }
    }

    pub fn on_result(&mut self, v: Verdict, ts: i64, cfg: &Config) -> Decision {
        let mut events = Vec::new();
        let (next, next_in, mode) = match (self.state, v) {
            // ---- offline results ----
            (State::Normal | State::Unstable { .. }, Verdict::Offline(cause)) => {
                if cfg.outage_confirmations <= 1 {
                    events.push(Event::OutageStarted { start_ts: ts, cause });
                    let r = cfg.offline_min_interval;
                    (State::Offline { since_ts: ts, retry: r, cause }, r, Mode::Quick)
                } else {
                    (State::Suspect { fails: 1, first_fail_ts: ts }, cfg.confirm_interval, Mode::Quick)
                }
            }
            (State::Suspect { fails, first_fail_ts }, Verdict::Offline(cause)) => {
                if fails + 1 >= cfg.outage_confirmations {
                    events.push(Event::OutageStarted { start_ts: first_fail_ts, cause });
                    let r = cfg.offline_min_interval;
                    (State::Offline { since_ts: first_fail_ts, retry: r, cause }, r, Mode::Quick)
                } else {
                    (State::Suspect { fails: fails + 1, first_fail_ts }, cfg.confirm_interval, Mode::Quick)
                }
            }
            (State::Offline { since_ts, retry, .. }, Verdict::Offline(cause)) => {
                let r = (retry * 2).min(cfg.offline_max_interval);
                (State::Offline { since_ts, retry: r, cause }, r, Mode::Quick)
            }
            // ---- online results ----
            (State::Offline { since_ts, .. }, _) => {
                events.push(Event::OutageEnded { start_ts: since_ts, end_ts: ts, reason: EndReason::Recovered });
                (State::Unstable { calm_left: CALM_CHECKS }, cfg.unstable_interval, Mode::Full)
            }
            (State::Suspect { first_fail_ts, .. }, _) => {
                events.push(Event::Blip { start_ts: first_fail_ts, end_ts: ts });
                (State::Unstable { calm_left: CALM_CHECKS }, cfg.unstable_interval, Mode::Full)
            }
            (_, Verdict::Degraded(_)) => {
                (State::Unstable { calm_left: CALM_CHECKS }, cfg.unstable_interval, Mode::Full)
            }
            (State::Unstable { calm_left }, Verdict::Healthy) => {
                if calm_left <= 1 {
                    (State::Normal, cfg.normal_interval, Mode::Full)
                } else {
                    (State::Unstable { calm_left: calm_left - 1 }, cfg.unstable_interval, Mode::Full)
                }
            }
            (State::Normal, Verdict::Healthy) => (State::Normal, cfg.normal_interval, Mode::Full),
        };
        self.state = next;
        Decision { events, next_in, next_mode: mode }
    }

    /// The computer was asleep (or the process was frozen) between checks.
    /// Close any open outage at the last time we actually saw it, and start
    /// fresh: an outage must never silently span a sleep period.
    pub fn on_resume(&mut self, last_seen_ts: i64) -> Vec<Event> {
        let ev = match self.state {
            State::Offline { since_ts, .. } => vec![Event::OutageEnded {
                start_ts: since_ts,
                end_ts: last_seen_ts.max(since_ts),
                reason: EndReason::SystemSleep,
            }],
            _ => Vec::new(),
        };
        self.state = State::Normal;
        ev
    }

    pub fn on_shutdown(&mut self, ts: i64) -> Vec<Event> {
        match self.state {
            State::Offline { since_ts, .. } => vec![Event::OutageEnded {
                start_ts: since_ts,
                end_ts: ts,
                reason: EndReason::EngineStopped,
            }],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::degraded;

    const OFF: Verdict = Verdict::Offline(OfflineCause::Internet);
    const OK: Verdict = Verdict::Healthy;
    const BAD: Verdict = Verdict::Degraded(degraded::PACKET_LOSS);

    fn cfg() -> Config {
        Config::default()
    }

    #[test]
    fn healthy_stays_normal_at_30s() {
        let mut s = Scheduler::new();
        let d = s.on_result(OK, 0, &cfg());
        assert_eq!(s.state, State::Normal);
        assert_eq!(d.next_in, Duration::from_secs(30));
        assert!(d.events.is_empty());
    }

    #[test]
    fn degraded_speeds_up_then_calms_down() {
        let c = cfg();
        let mut s = Scheduler::new();
        assert_eq!(s.on_result(BAD, 0, &c).next_in, c.unstable_interval);
        for i in 0..CALM_CHECKS - 1 {
            let d = s.on_result(OK, i as i64, &c);
            assert_eq!(d.next_in, c.unstable_interval);
        }
        let d = s.on_result(OK, 100, &c);
        assert_eq!(s.state, State::Normal);
        assert_eq!(d.next_in, c.normal_interval);
    }

    #[test]
    fn single_failure_is_only_a_blip() {
        let c = cfg();
        let mut s = Scheduler::new();
        let d = s.on_result(OFF, 100, &c);
        assert_eq!(d.next_in, c.confirm_interval);
        assert_eq!(d.next_mode, Mode::Quick);
        assert!(d.events.is_empty());
        let d = s.on_result(OK, 103, &c);
        assert_eq!(d.events, vec![Event::Blip { start_ts: 100, end_ts: 103 }]);
        assert!(matches!(s.state, State::Unstable { .. }));
    }

    #[test]
    fn confirmed_outage_backoff_and_recovery() {
        let c = cfg(); // 3 confirmations, offline 5s..30s
        let mut s = Scheduler::new();
        s.on_result(OFF, 100, &c);
        assert!(s.on_result(OFF, 103, &c).events.is_empty());
        let d = s.on_result(OFF, 106, &c);
        assert_eq!(
            d.events,
            vec![Event::OutageStarted { start_ts: 100, cause: OfflineCause::Internet }]
        );
        assert_eq!(d.next_in, Duration::from_secs(5));
        let waits: Vec<u64> = (0..4).map(|i| s.on_result(OFF, 110 + i, &c).next_in.as_secs()).collect();
        assert_eq!(waits, vec![10, 20, 30, 30]);
        let d = s.on_result(OK, 200, &c);
        assert_eq!(
            d.events,
            vec![Event::OutageEnded { start_ts: 100, end_ts: 200, reason: EndReason::Recovered }]
        );
        assert_eq!(d.next_in, c.unstable_interval);
        assert_eq!(d.next_mode, Mode::Full);
    }

    #[test]
    fn sleep_closes_outage_at_last_seen_time() {
        let c = Config { outage_confirmations: 1, ..cfg() };
        let mut s = Scheduler::new();
        s.on_result(OFF, 100, &c);
        let ev = s.on_resume(130);
        assert_eq!(
            ev,
            vec![Event::OutageEnded { start_ts: 100, end_ts: 130, reason: EndReason::SystemSleep }]
        );
        assert_eq!(s.state, State::Normal);
    }

    #[test]
    fn shutdown_while_online_records_nothing() {
        let mut s = Scheduler::new();
        s.on_result(OK, 1, &cfg());
        assert!(s.on_shutdown(2).is_empty());
    }
}
