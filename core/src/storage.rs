//! SQLite history store with batched writes.
//!
//! * Samples are buffered in memory and written in one transaction every
//!   `flush_interval` (default 10 min) or `flush_max_samples` rows, so the
//!   disk is touched a few times an hour, not every check.
//! * Outage start/end are written immediately (with any buffered samples),
//!   because they are the records that matter most after a crash.
//! * WAL mode lets the dashboard read history while the engine writes.
//! * Errors never stop monitoring: the buffer is kept (bounded) and retried.

use crate::monitor::{Sample, Verdict};
use crate::scheduler::Event;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SCHEMA_VERSION: i32 = 1;
/// Hard cap on buffered rows if the database keeps failing (~3 MB worst case).
const MAX_BUFFER: usize = 5000;

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(3))?;
        // Small page cache: we write a few KB per flush and read rarely.
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA cache_size=-256;
             PRAGMA journal_size_limit=1048576;
             PRAGMA foreign_keys=ON;",
        )?;
        let s = Store { conn };
        s.migrate()?;
        Ok(s)
    }

    fn migrate(&self) -> rusqlite::Result<()> {
        let v: i32 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v < 1 {
            self.conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS samples(
                    ts INTEGER NOT NULL,
                    verdict TEXT NOT NULL,          -- healthy | degraded | offline
                    detail TEXT,                    -- offline cause
                    flags INTEGER NOT NULL DEFAULT 0, -- degraded reasons bitmask
                    latency_ms REAL, latency_min_ms REAL, latency_max_ms REAL,
                    jitter_ms REAL,
                    loss_pct REAL,
                    sent INTEGER NOT NULL, received INTEGER NOT NULL,
                    gateway_ms REAL,
                    gateway_ok INTEGER,             -- NULL = no gateway / not tested
                    tcp_fallback INTEGER NOT NULL,  -- 1 = ping blocked, TCP used
                    dns TEXT,                       -- ok | failed | no_response | unknown | NULL
                    dns_ms REAL);
                 CREATE INDEX IF NOT EXISTS samples_ts ON samples(ts);
                 CREATE TABLE IF NOT EXISTS outages(
                    id INTEGER PRIMARY KEY,
                    start_ts INTEGER NOT NULL,
                    end_ts INTEGER,                 -- NULL while ongoing
                    cause TEXT NOT NULL,
                    end_reason TEXT);
                 CREATE INDEX IF NOT EXISTS outages_start ON outages(start_ts);
                 CREATE TABLE IF NOT EXISTS events(
                    ts INTEGER NOT NULL,
                    kind TEXT NOT NULL,             -- blip | engine_start | engine_stop
                    detail TEXT);
                 CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
                 COMMIT;",
            )?;
            self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(())
    }

    /// An outage left open by a crash or power loss is closed at the last
    /// time the engine was demonstrably running.
    pub fn close_dangling_outages(&self) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE outages SET
                end_ts = MAX(start_ts, COALESCE((SELECT MAX(ts) FROM samples WHERE ts >= outages.start_ts), start_ts)),
                end_reason = 'engine_stopped'
             WHERE end_ts IS NULL",
            [],
        )
    }

    fn write(&mut self, samples: &[Sample], events: &[(i64, Event)], notes: &[(i64, &'static str, String)]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO samples(ts, verdict, detail, flags, latency_ms, latency_min_ms, latency_max_ms,
                    jitter_ms, loss_pct, sent, received, gateway_ms, gateway_ok, tcp_fallback, dns, dns_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            )?;
            for s in samples {
                let (detail, flags) = match s.verdict {
                    Verdict::Offline(c) => (Some(c.as_str()), 0),
                    Verdict::Degraded(f) => (None, f),
                    Verdict::Healthy => (None, 0),
                };
                let sig = &s.signals;
                let (dns, dns_ms) = match sig.dns {
                    None => (None, None),
                    Some(crate::dns::DnsResult::Ok(d)) => (Some("ok"), Some(d.as_secs_f64() * 1000.0)),
                    Some(crate::dns::DnsResult::Failed) => (Some("failed"), None),
                    Some(crate::dns::DnsResult::NoResponse) => (Some("no_response"), None),
                    Some(crate::dns::DnsResult::Unknown) => (Some("unknown"), None),
                };
                ins.execute(params![
                    s.ts,
                    s.verdict.code(),
                    detail,
                    flags,
                    s.latency_ms,
                    s.latency_min_ms,
                    s.latency_max_ms,
                    s.jitter_ms,
                    s.loss_pct,
                    sig.sent,
                    sig.received,
                    sig.gateway_rtt_ms.flatten(),
                    sig.gateway_rtt_ms.map(|g| g.is_some()),
                    sig.tcp_rtt_ms.is_some(),
                    dns,
                    dns_ms,
                ])?;
            }
            for (_, ev) in events {
                match ev {
                    Event::OutageStarted { start_ts, cause } => {
                        tx.execute(
                            "INSERT INTO outages(start_ts, cause) VALUES (?1, ?2)",
                            params![start_ts, cause.as_str()],
                        )?;
                    }
                    Event::OutageEnded { start_ts, end_ts, reason } => {
                        let n = tx.execute(
                            "UPDATE outages SET end_ts = ?2, end_reason = ?3
                             WHERE start_ts = ?1 AND end_ts IS NULL",
                            params![start_ts, end_ts, reason.as_str()],
                        )?;
                        if n == 0 {
                            // Start row missing (e.g. DB was unavailable then).
                            tx.execute(
                                "INSERT INTO outages(start_ts, end_ts, cause, end_reason) VALUES (?1, ?2, 'unknown', ?3)",
                                params![start_ts, end_ts, reason.as_str()],
                            )?;
                        }
                    }
                    Event::Blip { start_ts, end_ts } => {
                        tx.execute(
                            "INSERT INTO events(ts, kind, detail) VALUES (?1, 'blip', ?2)",
                            params![start_ts, format!("{}s", end_ts - start_ts)],
                        )?;
                    }
                }
            }
            for (ts, kind, detail) in notes {
                tx.execute("INSERT INTO events(ts, kind, detail) VALUES (?1, ?2, ?3)", params![ts, kind, detail])?;
            }
        }
        tx.commit()
    }

    pub fn apply_retention(&self, now: i64, sample_days: u32, outage_days: u32) -> rusqlite::Result<usize> {
        let s_cut = now - sample_days as i64 * 86_400;
        let o_cut = now - outage_days as i64 * 86_400;
        let mut n = self.conn.execute("DELETE FROM samples WHERE ts < ?1", [s_cut])?;
        n += self.conn.execute("DELETE FROM events WHERE ts < ?1", [o_cut])?;
        n += self.conn.execute("DELETE FROM outages WHERE end_ts IS NOT NULL AND end_ts < ?1", [o_cut])?;
        Ok(n)
    }

    #[cfg(test)]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Owns the store and the write buffer; never returns database errors to
/// the monitoring loop.
pub struct Recorder {
    path: PathBuf,
    store: Option<Store>,
    samples: Vec<Sample>,
    events: Vec<(i64, Event)>,
    notes: Vec<(i64, &'static str, String)>,
    last_flush: Instant,
    last_retention: Option<Instant>,
    last_open_attempt: Instant,
    failing: bool,
}

impl Recorder {
    pub fn new(path: PathBuf) -> Recorder {
        let mut r = Recorder {
            path,
            store: None,
            samples: Vec::new(),
            events: Vec::new(),
            notes: Vec::new(),
            last_flush: Instant::now(),
            last_retention: None,
            last_open_attempt: Instant::now(),
            failing: false,
        };
        r.try_open();
        r
    }

    fn try_open(&mut self) {
        self.last_open_attempt = Instant::now();
        match Store::open(&self.path) {
            Ok(s) => {
                match s.close_dangling_outages() {
                    Ok(n) if n > 0 => crate::info!("closed {n} outage(s) left open by an earlier run"),
                    Err(e) => crate::warn!("could not close old outages: {e}"),
                    _ => {}
                }
                self.store = Some(s);
            }
            Err(e) => crate::error!("cannot open database {}: {e}; will retry", self.path.display()),
        }
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.store.is_some()
    }

    pub fn sample(&mut self, s: Sample) {
        if self.samples.len() >= MAX_BUFFER {
            self.samples.remove(0);
        }
        self.samples.push(s);
    }

    /// Outage events are written right away.
    pub fn event(&mut self, ts: i64, e: Event) {
        self.events.push((ts, e));
        self.flush();
    }

    pub fn note(&mut self, ts: i64, kind: &'static str, detail: String) {
        self.notes.push((ts, kind, detail));
    }

    #[cfg(test)]
    pub fn buffered(&self) -> usize {
        self.samples.len()
    }

    /// Flush if the buffer is big or old enough; run retention once a day.
    pub fn maybe_flush(&mut self, max_samples: usize, max_age: Duration) {
        if self.samples.len() >= max_samples || self.last_flush.elapsed() >= max_age {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        self.last_flush = Instant::now();
        if self.samples.is_empty() && self.events.is_empty() && self.notes.is_empty() {
            return;
        }
        if self.store.is_none() && self.last_open_attempt.elapsed() >= Duration::from_secs(60) {
            self.try_open();
        }
        let Some(store) = self.store.as_mut() else { return };
        match store.write(&self.samples, &self.events, &self.notes) {
            Ok(()) => {
                if self.failing {
                    crate::info!("database writes working again");
                    self.failing = false;
                }
                self.samples.clear();
                self.events.clear();
                self.notes.clear();
            }
            Err(e) => {
                if !self.failing {
                    crate::error!("database write failed ({e}); keeping {} samples in memory and retrying", self.samples.len());
                    self.failing = true;
                }
                if self.events.len() > 1000 {
                    self.events.drain(..500);
                }
            }
        }
    }

    pub fn maybe_retention(&mut self, now: i64, sample_days: u32, outage_days: u32) {
        if self.last_retention.is_some_and(|t| t.elapsed() < Duration::from_secs(86_400)) {
            return;
        }
        self.last_retention = Some(Instant::now());
        if let Some(store) = self.store.as_ref() {
            match store.apply_retention(now, sample_days, outage_days) {
                Ok(n) if n > 0 => crate::info!("retention: removed {n} old rows"),
                Err(e) => crate::warn!("retention failed: {e}"),
                _ => {}
            }
        }
    }
}

// ---------- read side (used by the `status` command; the dashboard will use the same queries) ----------

pub struct Summary {
    pub last: Option<(i64, String, Option<f64>, Option<f64>)>,
    pub checks_24h: i64,
    pub online_pct_24h: Option<f64>,
    pub avg_latency_24h: Option<f64>,
    pub avg_loss_24h: Option<f64>,
    pub recent_outages: Vec<(i64, Option<i64>, String, Option<String>)>,
}

pub fn summary(conn: &Connection, now: i64) -> rusqlite::Result<Summary> {
    let last = conn
        .query_row(
            "SELECT ts, verdict, latency_ms, loss_pct FROM samples ORDER BY ts DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (checks, lat, loss) = conn.query_row(
        "SELECT COUNT(*), AVG(latency_ms), AVG(loss_pct) FROM samples WHERE ts >= ?1",
        [now - 86_400],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // Weighted by time, like the dashboard: checks are more frequent while the
    // connection is in trouble, so a share of checks would overstate downtime.
    let online = crate::report::uptime_since(conn, now - 86_400, now)?;
    let mut st = conn.prepare(
        "SELECT start_ts, end_ts, cause, end_reason FROM outages ORDER BY start_ts DESC LIMIT 10",
    )?;
    let recent_outages = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Summary {
        last,
        checks_24h: checks,
        online_pct_24h: online,
        avg_latency_24h: lat,
        avg_loss_24h: loss,
        recent_outages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::{OfflineCause, Signals};
    use crate::scheduler::EndReason;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("netpulse-test-{}-{name}.db", std::process::id()));
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", p.display()));
        }
        p
    }

    fn sample(ts: i64, v: Verdict) -> Sample {
        Sample {
            ts,
            signals: Signals { has_route: true, sent: 6, received: 6, ..Default::default() },
            verdict: v,
            latency_ms: Some(20.0),
            latency_min_ms: Some(18.0),
            latency_max_ms: Some(25.0),
            jitter_ms: Some(1.5),
            loss_pct: Some(0.0),
        }
    }

    fn count(r: &Recorder, table: &str) -> i64 {
        r.store.as_ref().unwrap().conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn samples_are_batched_until_threshold() {
        let mut r = Recorder::new(tmp("batch"));
        for i in 0..4 {
            r.sample(sample(i, Verdict::Healthy));
            r.maybe_flush(5, Duration::from_secs(600));
        }
        assert_eq!(count(&r, "samples"), 0, "nothing written before the batch is full");
        r.sample(sample(5, Verdict::Healthy));
        r.maybe_flush(5, Duration::from_secs(600));
        assert_eq!(count(&r, "samples"), 5);
        assert_eq!(r.buffered(), 0);
    }

    #[test]
    fn outage_lifecycle_is_written_immediately() {
        let mut r = Recorder::new(tmp("outage"));
        r.sample(sample(99, Verdict::Healthy));
        r.event(100, Event::OutageStarted { start_ts: 100, cause: OfflineCause::Internet });
        assert_eq!(count(&r, "outages"), 1);
        assert_eq!(count(&r, "samples"), 1, "buffer flushed along with the event");
        r.event(160, Event::OutageEnded { start_ts: 100, end_ts: 160, reason: EndReason::Recovered });
        let s = summary(r.store.as_ref().unwrap().conn(), 200).unwrap();
        assert_eq!(s.recent_outages, vec![(100, Some(160), "internet".into(), Some("recovered".into()))]);
    }

    #[test]
    fn dangling_outage_closed_on_restart() {
        let p = tmp("dangling");
        {
            let mut r = Recorder::new(p.clone());
            r.event(100, Event::OutageStarted { start_ts: 100, cause: OfflineCause::NoNetwork });
            r.sample(sample(130, Verdict::Offline(OfflineCause::NoNetwork)));
            r.flush();
            // simulated crash: no OutageEnded
        }
        let r = Recorder::new(p);
        let s = summary(r.store.as_ref().unwrap().conn(), 200).unwrap();
        assert_eq!(s.recent_outages[0].1, Some(130));
        assert_eq!(s.recent_outages[0].3.as_deref(), Some("engine_stopped"));
    }

    #[test]
    fn retention_deletes_old_rows_only() {
        let mut r = Recorder::new(tmp("retention"));
        let now = 100 * 86_400;
        r.sample(sample(now - 40 * 86_400, Verdict::Healthy));
        r.sample(sample(now - 1, Verdict::Healthy));
        r.flush();
        r.maybe_retention(now, 30, 365);
        assert_eq!(count(&r, "samples"), 1);
    }

    #[test]
    fn unwritable_path_does_not_panic_and_keeps_buffer() {
        let mut r = Recorder::new(PathBuf::from("/nonexistent-dir/x/netpulse.db"));
        assert!(!r.is_open());
        r.sample(sample(1, Verdict::Healthy));
        r.flush();
        assert_eq!(r.buffered(), 1);
    }

    #[test]
    fn summary_reports_online_percentage() {
        let mut r = Recorder::new(tmp("summary"));
        r.sample(sample(1000, Verdict::Healthy));
        r.sample(sample(1030, Verdict::Healthy));
        r.sample(sample(1060, Verdict::Healthy));
        r.sample(sample(1090, Verdict::Offline(OfflineCause::Internet)));
        r.flush();
        let s = summary(r.store.as_ref().unwrap().conn(), 2000).unwrap();
        assert_eq!(s.checks_24h, 4);
        assert_eq!(s.online_pct_24h, Some(75.0));
    }

    #[test]
    fn summary_weights_online_percentage_by_time() {
        let mut r = Recorder::new(tmp("summary-weighted"));
        // 9 healthy minutes (a check every 30 s), then 1 offline minute (every 5 s).
        for i in 0..18 {
            r.sample(sample(1000 + i * 30, Verdict::Healthy));
        }
        for i in 0..12 {
            r.sample(sample(1540 + i * 5, Verdict::Offline(OfflineCause::Internet)));
        }
        r.flush();
        let s = summary(r.store.as_ref().unwrap().conn(), 1600).unwrap();
        assert_eq!(s.checks_24h, 30);
        assert_eq!(s.online_pct_24h, Some(90.0), "18 of 30 checks were online, but 9 of 10 minutes");
    }
}
