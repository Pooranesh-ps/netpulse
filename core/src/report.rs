//! Read side for the dashboard: turns the history database into one JSON
//! document (summary per period, chart series, outage list, latest check).
//!
//! Times are Unix seconds; the dashboard formats them in local time.
//! Time-based figures weight each check by the gap to the next one (capped),
//! because checks run every 30 s when healthy but every few seconds while the
//! connection is in trouble: counting checks would overstate downtime.

use crate::dns::DnsResult;
use crate::monitor::{Sample, Verdict};
use rusqlite::{Connection, OptionalExtension};
use std::fmt::Write;

/// A gap longer than this between checks means the PC was off or asleep;
/// only this much of it counts as monitored time.
const MAX_GAP: i64 = 120;
const DAY: i64 = 86_400;

/// (label, length, chart bucket size)
const PERIODS: [(&str, i64, i64); 3] = [("day", DAY, 900), ("week", 7 * DAY, 3_600), ("month", 30 * DAY, 6 * 3_600)];

struct Row {
    ts: i64,
    verdict: String,
    latency: Option<f64>,
    loss: Option<f64>,
    jitter: Option<f64>,
}

#[derive(Default, Clone)]
struct Acc {
    monitored: i64,
    offline: i64,
    degraded: i64,
    checks: i64,
    lat_sum: f64,
    lat_n: i64,
    loss_sum: f64,
    loss_n: i64,
    jit_sum: f64,
    jit_n: i64,
}

impl Acc {
    fn add(&mut self, r: &Row, w: i64) {
        self.checks += 1;
        self.monitored += w;
        match r.verdict.as_str() {
            "offline" => self.offline += w,
            "degraded" => self.degraded += w,
            _ => {}
        }
        if let Some(l) = r.latency {
            self.lat_sum += l;
            self.lat_n += 1;
        }
        if let Some(l) = r.loss {
            self.loss_sum += l;
            self.loss_n += 1;
        }
        if let Some(j) = r.jitter {
            self.jit_sum += j;
            self.jit_n += 1;
        }
    }
    fn avg(sum: f64, n: i64) -> Option<f64> {
        (n > 0).then(|| sum / n as f64)
    }
}

/// Builds the dashboard document. `running` says whether NetPulse Core is
/// running now; `version` is shown in the footer.
pub fn build(conn: &Connection, now: i64, running: bool, version: &str) -> rusqlite::Result<String> {
    let oldest = now - PERIODS[2].1;
    let mut st = conn.prepare(
        "SELECT ts, verdict, latency_ms, loss_pct, jitter_ms FROM samples WHERE ts >= ?1 ORDER BY ts",
    )?;
    let rows = st
        .query_map([oldest], |r| {
            Ok(Row { ts: r.get(0)?, verdict: r.get(1)?, latency: r.get(2)?, loss: r.get(3)?, jitter: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let weights: Vec<i64> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let next = rows.get(i + 1).map_or(now.min(r.ts + 30), |n| n.ts);
            (next - r.ts).clamp(0, MAX_GAP)
        })
        .collect();

    let mut outages: Vec<(i64, Option<i64>, String, Option<String>)> = conn
        .prepare("SELECT start_ts, end_ts, cause, end_reason FROM outages WHERE start_ts >= ?1 OR end_ts IS NULL ORDER BY start_ts DESC")?
        .query_map([now - 365 * DAY], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let blips: Vec<i64> = conn
        .prepare("SELECT ts FROM events WHERE kind = 'blip' AND ts >= ?1")?
        .query_map([oldest], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let first_ts: Option<i64> = conn.query_row("SELECT MIN(ts) FROM samples", [], |r| r.get(0)).optional()?.flatten();

    let mut j = String::with_capacity(64 * 1024);
    j.push('{');
    let _ = write!(j, "\"version\":{},\"now\":{now},\"running\":{running},", s(version));
    let _ = write!(j, "\"first_ts\":{},", opt_i(first_ts));
    j.push_str("\"latest\":");
    let latest: Option<(i64, String, Option<String>, i64, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<bool>, Option<String>, Option<f64>, bool)> = conn
        .query_row(
            "SELECT ts, verdict, detail, flags, latency_ms, loss_pct, jitter_ms, gateway_ms, gateway_ok, dns, dns_ms, tcp_fallback
             FROM samples ORDER BY ts DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?,
                    r.get(9)?, r.get(10)?, r.get(11)?,
                ))
            },
        )
        .optional()?;
    match latest {
        Some((ts, v, detail, flags, lat, loss, jit, gw, gw_ok, dns, dns_ms, tcp)) => {
            let _ = write!(
                j,
                "{{\"ts\":{ts},\"verdict\":{},\"cause\":{},\"flags\":{flags},\"latency\":{},\"loss\":{},\"jitter\":{},\"gateway_ms\":{},\"gateway_ok\":{},\"dns\":{},\"dns_ms\":{},\"tcp_fallback\":{tcp}}}",
                s(&v),
                opt_s(detail.as_deref()),
                opt_f(lat),
                opt_f(loss),
                opt_f(jit),
                opt_f(gw),
                gw_ok.map_or("null".into(), |b| b.to_string()),
                opt_s(dns.as_deref()),
                opt_f(dns_ms),
            );
        }
        None => j.push_str("null"),
    }

    j.push_str(",\"periods\":{");
    for (pi, (name, len, bucket)) in PERIODS.iter().enumerate() {
        let from = now - len;
        let mut total = Acc::default();
        let n_buckets = (len / bucket) as usize;
        let start = now - (n_buckets as i64) * bucket;
        let mut buckets = vec![Acc::default(); n_buckets];
        for (r, w) in rows.iter().zip(&weights) {
            if r.ts < from {
                continue;
            }
            total.add(r, *w);
            if r.ts >= start {
                let i = (((r.ts - start) / bucket) as usize).min(n_buckets - 1);
                buckets[i].add(r, *w);
            }
        }
        let mut count = 0;
        let mut down = 0;
        let mut longest = 0;
        for (st_ts, end, _, _) in &outages {
            let e = end.unwrap_or(now);
            if e < from {
                continue;
            }
            count += 1;
            let d = e - (*st_ts).max(from);
            down += d.max(0);
            longest = longest.max(e - st_ts);
        }
        let blip_n = blips.iter().filter(|t| **t >= from).count();
        if pi > 0 {
            j.push(',');
        }
        let _ = write!(
            j,
            "{}:{{\"seconds\":{len},\"monitored\":{},\"offline\":{},\"degraded\":{},\"checks\":{},\"latency\":{},\"loss\":{},\"jitter\":{},\"outages\":{count},\"downtime\":{down},\"longest\":{longest},\"blips\":{blip_n},\"bucket\":{bucket},\"series_start\":{start},\"series\":[",
            s(name),
            total.monitored,
            total.offline,
            total.degraded,
            total.checks,
            opt_f(Acc::avg(total.lat_sum, total.lat_n)),
            opt_f(Acc::avg(total.loss_sum, total.loss_n)),
            opt_f(Acc::avg(total.jit_sum, total.jit_n)),
        );
        for (i, b) in buckets.iter().enumerate() {
            if i > 0 {
                j.push(',');
            }
            // [monitored, offline, degraded, latency, loss]
            let _ = write!(
                j,
                "[{},{},{},{},{}]",
                b.monitored,
                b.offline,
                b.degraded,
                opt_f(Acc::avg(b.lat_sum, b.lat_n)),
                opt_f(Acc::avg(b.loss_sum, b.loss_n))
            );
        }
        j.push_str("]}");
    }
    j.push('}');

    outages.truncate(100);
    j.push_str(",\"outages\":[");
    for (i, (st_ts, end, cause, reason)) in outages.iter().enumerate() {
        if i > 0 {
            j.push(',');
        }
        let _ = write!(
            j,
            "{{\"start\":{st_ts},\"end\":{},\"cause\":{},\"end_reason\":{}}}",
            opt_i(*end),
            s(cause),
            opt_s(reason.as_deref())
        );
    }
    j.push_str("]}");
    Ok(j)
}

/// Share of monitored time from `since` to `now` during which the connection
/// was online, in percent; `None` before the first check in that span. Uses
/// the same time weighting as [`build`]. The widget calls this with local
/// midnight for "today".
pub fn uptime_since(conn: &Connection, since: i64, now: i64) -> rusqlite::Result<Option<f64>> {
    let mut st = conn.prepare_cached("SELECT ts, verdict = 'offline' FROM samples WHERE ts >= ?1 ORDER BY ts")?;
    let rows = st.query_map([since], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)))?;
    let (mut monitored, mut offline) = (0i64, 0i64);
    let mut prev: Option<(i64, bool)> = None;
    let mut add = |ts: i64, off: bool, next: i64| {
        let w = (next - ts).clamp(0, MAX_GAP);
        monitored += w;
        if off {
            offline += w;
        }
    };
    for r in rows {
        let (ts, off) = r?;
        if let Some((pts, poff)) = prev {
            add(pts, poff, ts);
        }
        prev = Some((ts, off));
    }
    if let Some((pts, poff)) = prev {
        add(pts, poff, now.min(pts + 30));
    }
    Ok((monitored > 0).then(|| 100.0 * (monitored - offline) as f64 / monitored as f64))
}

/// One live check, for the dashboard's "Check now" button.
pub fn sample_json(smp: &Sample) -> String {
    let sig = &smp.signals;
    let (cause, flags) = match smp.verdict {
        Verdict::Offline(c) => (Some(c.as_str()), 0),
        Verdict::Degraded(f) => (None, f),
        Verdict::Healthy => (None, 0),
    };
    let (dns, dns_ms) = match sig.dns {
        None => (None, None),
        Some(DnsResult::Ok(d)) => (Some("ok"), Some(d.as_secs_f64() * 1000.0)),
        Some(DnsResult::Failed) => (Some("failed"), None),
        Some(DnsResult::NoResponse) => (Some("no_response"), None),
        Some(DnsResult::Unknown) => (Some("unknown"), None),
    };
    format!(
        "{{\"ts\":{},\"verdict\":{},\"cause\":{},\"flags\":{flags},\"latency\":{},\"loss\":{},\"jitter\":{},\"gateway\":{},\"gateway_ms\":{},\"gateway_ok\":{},\"dns\":{},\"dns_ms\":{},\"tcp_fallback\":{},\"sent\":{},\"received\":{}}}",
        smp.ts,
        s(smp.verdict.code()),
        opt_s(cause),
        opt_f(smp.latency_ms),
        opt_f(smp.loss_pct),
        opt_f(smp.jitter_ms),
        opt_s(sig.gateway.map(|g| g.to_string()).as_deref()),
        opt_f(sig.gateway_rtt_ms.flatten()),
        sig.gateway_rtt_ms.map_or("null".into(), |g| g.is_some().to_string()),
        opt_s(dns),
        opt_f(dns_ms),
        sig.tcp_rtt_ms.is_some(),
        sig.sent,
        sig.received,
    )
}

/// An empty document, for when there is no history yet.
pub fn empty(now: i64, running: bool, version: &str) -> String {
    let conn = Connection::open_in_memory().expect("in-memory database");
    conn.execute_batch(
        "CREATE TABLE samples(ts INTEGER, verdict TEXT, detail TEXT, flags INTEGER, latency_ms REAL, loss_pct REAL,
           jitter_ms REAL, gateway_ms REAL, gateway_ok INTEGER, dns TEXT, dns_ms REAL, tcp_fallback INTEGER);
         CREATE TABLE outages(start_ts INTEGER, end_ts INTEGER, cause TEXT, end_reason TEXT);
         CREATE TABLE events(ts INTEGER, kind TEXT, detail TEXT);",
    )
    .expect("schema");
    build(&conn, now, running, version).expect("empty report")
}

fn s(v: &str) -> String {
    let mut o = String::with_capacity(v.len() + 2);
    o.push('"');
    for c in v.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '<' => o.push_str("\\u003c"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}
fn opt_s(v: Option<&str>) -> String {
    v.map_or("null".into(), s)
}
fn opt_f(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.2}", x),
        _ => "null".into(),
    }
}
fn opt_i(v: Option<i64>) -> String {
    v.map_or("null".into(), |x| x.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::{OfflineCause, Signals};
    use crate::scheduler::{EndReason, Event};
    use crate::storage::Recorder;

    fn sample(ts: i64, v: Verdict, lat: f64) -> Sample {
        Sample {
            ts,
            signals: Signals { has_route: true, sent: 6, received: 6, ..Default::default() },
            verdict: v,
            latency_ms: Some(lat),
            latency_min_ms: Some(lat),
            latency_max_ms: Some(lat),
            jitter_ms: Some(1.0),
            loss_pct: Some(0.0),
        }
    }

    #[test]
    fn report_weights_time_and_counts_outages() {
        let p = std::env::temp_dir().join(format!("netpulse-test-{}-report.db", std::process::id()));
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", p.display()));
        }
        let now = 1_766_000_000;
        let mut r = Recorder::new(p.clone());
        // One hour healthy every 30 s, then 5 minutes offline checked every 5 s.
        let t0 = now - 3_900;
        for i in 0..120 {
            r.sample(sample(t0 + i * 30, Verdict::Healthy, 20.0));
        }
        let off = t0 + 3_600;
        for i in 0..60 {
            r.sample(sample(off + i * 5, Verdict::Offline(OfflineCause::Internet), 0.0));
        }
        r.event(off, Event::OutageStarted { start_ts: off, cause: OfflineCause::Internet });
        r.event(off + 300, Event::OutageEnded { start_ts: off, end_ts: off + 300, reason: EndReason::Recovered });
        r.flush();
        drop(r);

        let conn = Connection::open(&p).unwrap();
        let doc = build(&conn, now, true, "9.9.9").unwrap();
        let v: serde_json::Value = serde_json::from_str(&doc).expect(&doc);
        let day = &v["periods"]["day"];
        assert_eq!(day["checks"], 180);
        assert_eq!(day["monitored"], 3_600 + 300);
        assert_eq!(day["offline"], 300, "offline time, not offline checks");
        assert_eq!(day["outages"], 1);
        assert_eq!(day["downtime"], 300);
        assert_eq!(day["series"].as_array().unwrap().len(), 96);
        assert_eq!(v["outages"][0]["cause"], "internet");
        assert_eq!(v["latest"]["verdict"], "offline");
        assert_eq!(v["running"], true);

        let e: serde_json::Value = serde_json::from_str(&empty(now, false, "1")).unwrap();
        assert!(e["latest"].is_null());
    }

    #[test]
    fn uptime_since_weights_time() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE samples (ts INTEGER, verdict TEXT)").unwrap();
        // 10 healthy minutes (a check every 30 s), then 2 offline minutes (every 3 s).
        for i in 0..20 {
            c.execute("INSERT INTO samples VALUES (?1, 'healthy')", [1000 + i * 30]).unwrap();
        }
        for i in 0..40 {
            c.execute("INSERT INTO samples VALUES (?1, 'offline')", [1600 + i * 3]).unwrap();
        }
        let now = 1600 + 40 * 3;
        let up = uptime_since(&c, 0, now).unwrap().unwrap();
        assert!((up - 600.0 / 720.0 * 100.0).abs() < 0.01, "{up}");
        assert_eq!(uptime_since(&c, now + 1, now + 10).unwrap(), None);
    }

    #[test]
    fn strings_are_escaped_for_script_injection() {
        assert_eq!(s("a\"b\\c</script>\n"), "\"a\\\"b\\\\c\\u003c/script>\\u000a\"");
    }
}
