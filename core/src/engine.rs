//! The monitoring loop. Single-threaded: check, record, sleep until the
//! next check (or until the OS reports a network change / stop request).

use crate::config::Config;
use crate::monitor::{Mode, Monitor, Sample, Verdict};
use crate::platform::{Wake, Waiter};
use crate::scheduler::{Event, Scheduler};
use crate::storage::Recorder;
use crate::util::{fmt_duration, fmt_local, now_unix};
use crate::{info, warn};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Wait this long after a network change before checking, so a burst of
/// notifications (Wi-Fi reconnecting fires several) triggers one check.
const SETTLE: Duration = Duration::from_secs(2);
const MAX_SETTLE: Duration = Duration::from_secs(10);
/// A gap this much longer than planned means the computer was asleep.
const SLEEP_GAP_MIN_SECS: i64 = 120;

pub fn run(cfg: &Config, db_path: PathBuf, waiter: &Waiter) {
    let mut monitor = Monitor::new();
    let mut sched = Scheduler::new();
    let mut rec = Recorder::new(db_path);
    // The latest result for the corner widget (memory only; see live.rs).
    let live = crate::live::Shared::open(true);
    rec.note(now_unix(), "engine_start", env!("CARGO_PKG_VERSION").to_string());
    rec.flush();
    info!(
        "monitoring started: targets {:?}, every {}s when healthy, ping {}",
        cfg.targets,
        cfg.normal_interval.as_secs(),
        if monitor.icmp_available() { "available" } else { "unavailable (TCP fallback)" }
    );

    let mut mode = Mode::Full;
    let mut last: Option<(i64, Duration)> = None; // (time of last check, planned gap)
    let mut last_verdict: Option<Verdict> = None;

    loop {
        let ts = now_unix();
        if let Some((prev, gap)) = last {
            let allowed = (gap.as_secs() as i64 * 3).max(SLEEP_GAP_MIN_SECS);
            if ts - prev > allowed {
                info!("resumed after {} without checks (sleep or hibernate)", fmt_duration(ts - prev));
                for e in sched.on_resume(prev) {
                    handle_event(&mut rec, ts, e);
                }
                monitor.network_changed();
                mode = Mode::Full;
            }
        }

        let sample = monitor.check(cfg, mode, ts);
        let before = sched.state.name();
        let d = sched.on_result(sample.verdict, ts, cfg);
        let offline_cause_changed = !sample.verdict.is_online() && last_verdict != Some(sample.verdict);
        if before != sched.state.name() || last_verdict.map(|v| v.code()) != Some(sample.verdict.code()) || offline_cause_changed {
            info!("state {} -> {} ({}); next check in {}s", before, sched.state.name(), describe(&sample), d.next_in.as_secs());
        }
        last_verdict = Some(sample.verdict);
        if let Some(l) = &live {
            l.publish(&crate::live::Live::from_sample(&sample));
        }
        rec.sample(sample);
        for e in d.events {
            handle_event(&mut rec, ts, e);
        }
        rec.maybe_flush(cfg.flush_max_samples, cfg.flush_interval);
        rec.maybe_retention(ts, cfg.retention_days_samples, cfg.retention_days_outages);
        mode = d.next_mode;
        last = Some((ts, d.next_in));

        match sleep_until_next(waiter, &mut rec, d.next_in) {
            Wake::Stop => break,
            Wake::NetworkChange => {
                info!("network change detected; checking now");
                monitor.network_changed();
            }
            Wake::Timeout | Wake::Flush => {}
        }
    }

    let ts = now_unix();
    for e in sched.on_shutdown(ts) {
        handle_event(&mut rec, ts, e);
    }
    rec.note(ts, "engine_stop", String::new());
    rec.flush();
    info!("monitoring stopped cleanly");
    waiter.finished();
}

fn sleep_until_next(waiter: &Waiter, rec: &mut Recorder, wait: Duration) -> Wake {
    // A flush request writes buffered checks and goes back to sleep, so the
    // check schedule is unchanged.
    let deadline = Instant::now() + wait;
    let first = loop {
        match waiter.wait(deadline.saturating_duration_since(Instant::now())) {
            Wake::Flush => rec.flush(),
            other => break other,
        }
    };
    match first {
        Wake::NetworkChange => {
            // Debounce: wait for SETTLE seconds of quiet (bounded).
            let start = Instant::now();
            loop {
                match waiter.wait(SETTLE) {
                    Wake::Stop => return Wake::Stop,
                    Wake::Flush => rec.flush(),
                    Wake::NetworkChange if start.elapsed() < MAX_SETTLE => continue,
                    _ => return Wake::NetworkChange,
                }
            }
        }
        other => other,
    }
}

fn handle_event(rec: &mut Recorder, ts: i64, e: Event) {
    match &e {
        Event::OutageStarted { start_ts, cause } => {
            warn!("OUTAGE started at {}: {}", fmt_local(*start_ts), cause.explain());
        }
        Event::OutageEnded { start_ts, end_ts, reason } => {
            info!("outage ended ({}) after {}", reason.as_str(), fmt_duration(end_ts - start_ts));
        }
        Event::Blip { start_ts, end_ts } => {
            info!("brief connection drop of about {} (not counted as an outage)", fmt_duration(end_ts - start_ts));
        }
    }
    rec.event(ts, e);
}

pub fn describe(s: &Sample) -> String {
    let mut out = s.verdict.code().to_string();
    if let Verdict::Offline(c) = s.verdict {
        out.push_str(": ");
        out.push_str(c.as_str());
        return out;
    }
    if let Some(l) = s.latency_ms {
        out.push_str(&format!(", {l:.0} ms"));
    }
    if let Some(p) = s.loss_pct {
        out.push_str(&format!(", {p:.0}% loss"));
    }
    if let Some(j) = s.jitter_ms {
        out.push_str(&format!(", jitter {j:.1} ms"));
    }
    out
}
