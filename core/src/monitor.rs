//! One connectivity check: gather several independent signals and turn
//! them into a single verdict.
//!
//! Signals, cheapest first:
//!   1. Is there a default route at all?  (adapter / Wi-Fi off)
//!   2. Does the router (gateway) answer?  (local network problem)
//!   3. Do two independent public hosts answer ping?  (internet reachable)
//!   4. If ping is blocked, does a TCP connect succeed?  (avoid false outages)
//!   5. Does the configured DNS server resolve a name?  (websites will load)
//!
//! An outage is only reported when *no* external host answers by *any*
//! method, and the scheduler additionally requires several such checks in
//! a row before it records an outage.

use crate::config::Config;
use crate::dns::{self, DnsResult};
use crate::probe::{self, PingResult, Pinger};
use std::net::Ipv4Addr;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineCause {
    /// No network adapter is connected (no route to the internet).
    NoNetwork,
    /// The router did not answer either; problem is likely in the home network.
    LocalNetwork,
    /// The router answers but the internet does not; likely the provider.
    Internet,
}

impl OfflineCause {
    pub fn as_str(self) -> &'static str {
        match self {
            OfflineCause::NoNetwork => "no_network",
            OfflineCause::LocalNetwork => "local_network",
            OfflineCause::Internet => "internet",
        }
    }
    pub fn explain(self) -> &'static str {
        match self {
            OfflineCause::NoNetwork => "This computer is not connected to any network (Wi-Fi off or cable unplugged).",
            OfflineCause::LocalNetwork => "Your router is not responding, so the problem is likely in your home network.",
            OfflineCause::Internet => "Your local network is up, but the internet beyond your router is not responding (likely your provider).",
        }
    }
}

/// Reasons a working connection is flagged as unstable. Stored as a bitmask.
pub mod degraded {
    pub const PACKET_LOSS: u32 = 1;
    pub const HIGH_LATENCY: u32 = 2;
    pub const HIGH_JITTER: u32 = 4;
    pub const DNS_FAILING: u32 = 8;
    pub const PARTIAL_REACH: u32 = 16;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Healthy,
    Degraded(u32),
    Offline(OfflineCause),
}

impl Verdict {
    pub fn is_online(self) -> bool {
        !matches!(self, Verdict::Offline(_))
    }
    pub fn code(self) -> &'static str {
        match self {
            Verdict::Healthy => "healthy",
            Verdict::Degraded(_) => "degraded",
            Verdict::Offline(_) => "offline",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Signals {
    pub has_route: bool,
    pub gateway: Option<Ipv4Addr>,
    /// None = no gateway to test.
    pub gateway_rtt_ms: Option<Option<f64>>,
    pub sent: u32,
    pub received: u32,
    /// Per target: RTTs in ms of the replies received, in order.
    pub rtts: Vec<Vec<f64>>,
    pub targets_reached: u32,
    pub targets_total: u32,
    /// Some(..) only when ping got no reply at all and TCP was tried.
    pub tcp_rtt_ms: Option<Option<f64>>,
    pub dns: Option<DnsResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub ts: i64,
    pub signals: Signals,
    pub verdict: Verdict,
    pub latency_ms: Option<f64>,
    pub latency_min_ms: Option<f64>,
    pub latency_max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    /// None when loss could not be measured (ping blocked, TCP used instead).
    pub loss_pct: Option<f64>,
}

pub struct Stats {
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub jitter: Option<f64>,
}

/// Mean / min / max of all replies; jitter as the mean absolute difference
/// between consecutive replies from the same host (RFC 3550 style).
pub fn stats(rtts: &[Vec<f64>]) -> Stats {
    let all: Vec<f64> = rtts.iter().flatten().copied().collect();
    if all.is_empty() {
        return Stats { avg: None, min: None, max: None, jitter: None };
    }
    let avg = all.iter().sum::<f64>() / all.len() as f64;
    let min = all.iter().copied().fold(f64::INFINITY, f64::min);
    let max = all.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let diffs: Vec<f64> = rtts
        .iter()
        .flat_map(|v| v.windows(2).map(|w| (w[1] - w[0]).abs()))
        .collect();
    let jitter = if diffs.is_empty() { None } else { Some(diffs.iter().sum::<f64>() / diffs.len() as f64) };
    Stats { avg: Some(avg), min: Some(min), max: Some(max), jitter }
}

pub fn classify(s: &Signals, cfg: &Config) -> (Verdict, Stats, Option<f64>) {
    let st = stats(&s.rtts);
    if !s.has_route {
        return (Verdict::Offline(OfflineCause::NoNetwork), st, None);
    }
    let tcp_ok = matches!(s.tcp_rtt_ms, Some(Some(_)));
    if s.received == 0 && !tcp_ok {
        let cause = match s.gateway_rtt_ms {
            Some(None) => OfflineCause::LocalNetwork,
            _ => OfflineCause::Internet,
        };
        return (Verdict::Offline(cause), st, None);
    }
    let loss = if s.received > 0 && s.sent > 0 {
        Some(100.0 * (s.sent - s.received) as f64 / s.sent as f64)
    } else {
        None
    };
    let latency = st.avg.or(s.tcp_rtt_ms.flatten());
    let mut flags = 0;
    if loss.is_some_and(|l| l > 0.0) {
        flags |= degraded::PACKET_LOSS;
    }
    if latency.is_some_and(|l| l > cfg.high_latency_ms as f64) {
        flags |= degraded::HIGH_LATENCY;
    }
    if st.jitter.is_some_and(|j| j > cfg.high_jitter_ms as f64) {
        flags |= degraded::HIGH_JITTER;
    }
    if matches!(s.dns, Some(DnsResult::Failed) | Some(DnsResult::NoResponse)) {
        flags |= degraded::DNS_FAILING;
    }
    if s.received > 0 && s.targets_reached < s.targets_total {
        flags |= degraded::PARTIAL_REACH;
    }
    let v = if flags == 0 { Verdict::Healthy } else { Verdict::Degraded(flags) };
    (v, st, loss)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Full measurement: several pings per host, gateway, DNS.
    Full,
    /// Cheap reachability test used while an outage is suspected or ongoing:
    /// one ping per host, stop at the first answer.
    Quick,
}

pub struct Monitor {
    pinger: Pinger,
    seq: u16,
    dns_servers: Vec<Ipv4Addr>,
    dns_servers_fresh: bool,
    /// Consecutive full checks where ping got nothing but TCP worked, i.e.
    /// this network blocks ping. Then we skip ping (saving ~6 s of timeouts
    /// per check) and only retry it every 10th check.
    icmp_blocked_streak: u32,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor {
            pinger: Pinger::new(),
            seq: 0,
            dns_servers: Vec::new(),
            dns_servers_fresh: false,
            icmp_blocked_streak: 0,
        }
    }

    /// Call after a network change so DNS servers are re-read.
    pub fn network_changed(&mut self) {
        self.dns_servers_fresh = false;
    }

    fn next_seq(&mut self) -> u16 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    pub fn check(&mut self, cfg: &Config, mode: Mode, ts: i64) -> Sample {
        let s = self.gather(cfg, mode);
        let (verdict, st, loss) = classify(&s, cfg);
        let latency = st.avg.or(s.tcp_rtt_ms.flatten());
        Sample {
            ts,
            verdict,
            latency_ms: latency,
            latency_min_ms: st.min,
            latency_max_ms: st.max,
            jitter_ms: st.jitter,
            loss_pct: loss,
            signals: s,
        }
    }

    fn gather(&mut self, cfg: &Config, mode: Mode) -> Signals {
        let t = cfg.probe_timeout;
        let mut s = Signals { targets_total: cfg.targets.len() as u32, ..Default::default() };
        match probe::default_gateway(cfg.targets[0]) {
            Ok(gw) => {
                s.has_route = true;
                s.gateway = gw;
            }
            Err(_) => return s, // nothing else can work; skip all probes
        }

        if mode == Mode::Quick {
            // Any single answer is enough to know we are back online; then
            // fall through to a full measurement for accurate numbers.
            let mut reached = false;
            for i in 0..cfg.targets.len() {
                let seq = self.next_seq();
                if let PingResult::Reply(_) = self.pinger.ping(cfg.targets[i], t, seq) {
                    reached = true;
                    break;
                }
            }
            if !reached {
                s.sent = cfg.targets.len() as u32;
                s.tcp_rtt_ms = Some(self.tcp_any(cfg));
                if s.tcp_rtt_ms == Some(None) {
                    s.gateway_rtt_ms = self.ping_gateway(s.gateway, t);
                    return s;
                }
            }
            s = Signals { has_route: true, gateway: s.gateway, targets_total: s.targets_total, ..Default::default() };
        }

        let skip_ping = !self.pinger.available()
            || (self.icmp_blocked_streak >= 2 && !self.icmp_blocked_streak.is_multiple_of(10));
        let n = if skip_ping { 0 } else { cfg.pings_per_target };
        for &target in &cfg.targets {
            let mut got = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let seq = self.next_seq();
                s.sent += 1;
                if let PingResult::Reply(d) = self.pinger.ping(target, t, seq) {
                    got.push(d.as_secs_f64() * 1000.0);
                }
            }
            s.received += got.len() as u32;
            if !got.is_empty() {
                s.targets_reached += 1;
            }
            if n > 0 {
                s.rtts.push(got);
            }
        }
        if s.received == 0 {
            // Ping may simply be blocked on this network; confirm with TCP.
            s.tcp_rtt_ms = Some(self.tcp_any(cfg));
        }
        if s.received == 0 && matches!(s.tcp_rtt_ms, Some(Some(_))) {
            self.icmp_blocked_streak += 1;
        } else if s.received > 0 {
            self.icmp_blocked_streak = 0;
        }
        s.gateway_rtt_ms = self.ping_gateway(s.gateway, t);
        if s.received > 0 || matches!(s.tcp_rtt_ms, Some(Some(_))) {
            if !self.dns_servers_fresh {
                self.dns_servers = dns::system_servers();
                self.dns_servers_fresh = true;
            }
            s.dns = Some(dns::check(&cfg.dns_probe_name, &self.dns_servers, t.max(Duration::from_millis(1500))));
        }
        s
    }

    fn tcp_any(&mut self, cfg: &Config) -> Option<f64> {
        cfg.targets.iter().find_map(|&a| {
            probe::tcp_probe(a, cfg.tcp_fallback_port, cfg.probe_timeout).map(|d| d.as_secs_f64() * 1000.0)
        })
    }

    fn ping_gateway(&mut self, gw: Option<Ipv4Addr>, t: Duration) -> Option<Option<f64>> {
        let gw = gw?;
        if !self.pinger.available() {
            return None;
        }
        let seq = self.next_seq();
        Some(match self.pinger.ping(gw, t, seq) {
            PingResult::Reply(d) => Some(d.as_secs_f64() * 1000.0),
            PingResult::Lost => None,
        })
    }

    pub fn icmp_available(&self) -> bool {
        self.pinger.available()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn online(rtts: Vec<Vec<f64>>, sent: u32) -> Signals {
        let received = rtts.iter().map(|v| v.len() as u32).sum();
        let reached = rtts.iter().filter(|v| !v.is_empty()).count() as u32;
        Signals {
            has_route: true,
            gateway: Some(Ipv4Addr::new(192, 168, 1, 1)),
            gateway_rtt_ms: Some(Some(1.0)),
            sent,
            received,
            targets_reached: reached,
            targets_total: rtts.len() as u32,
            rtts,
            tcp_rtt_ms: None,
            dns: Some(DnsResult::Ok(Duration::from_millis(10))),
        }
    }

    #[test]
    fn healthy_connection() {
        let s = online(vec![vec![20.0, 22.0, 21.0], vec![30.0, 31.0, 30.0]], 6);
        let (v, st, loss) = classify(&s, &Config::default());
        assert_eq!(v, Verdict::Healthy);
        assert_eq!(loss, Some(0.0));
        assert!((st.avg.unwrap() - 25.666).abs() < 0.01);
        assert!((st.jitter.unwrap() - 1.25).abs() < 1e-9); // diffs 2,1 and 1,1
    }

    #[test]
    fn loss_and_partial_reach_are_degraded() {
        let s = online(vec![vec![20.0, 21.0], vec![]], 6);
        let (v, _, loss) = classify(&s, &Config::default());
        assert_eq!(v, Verdict::Degraded(degraded::PACKET_LOSS | degraded::PARTIAL_REACH));
        assert!((loss.unwrap() - 66.666).abs() < 0.01);
    }

    #[test]
    fn dns_failure_is_degraded_not_offline() {
        let mut s = online(vec![vec![20.0], vec![20.0]], 2);
        s.dns = Some(DnsResult::NoResponse);
        assert_eq!(classify(&s, &Config::default()).0, Verdict::Degraded(degraded::DNS_FAILING));
    }

    #[test]
    fn ping_blocked_but_tcp_works_is_online() {
        let mut s = online(vec![vec![], vec![]], 6);
        s.tcp_rtt_ms = Some(Some(35.0));
        let (v, _, loss) = classify(&s, &Config::default());
        assert!(v.is_online(), "{v:?}");
        assert_eq!(loss, None, "loss is unknown when ping is blocked");
    }

    #[test]
    fn offline_causes() {
        let cfg = Config::default();
        let s = Signals { has_route: false, ..Default::default() };
        assert_eq!(classify(&s, &cfg).0, Verdict::Offline(OfflineCause::NoNetwork));

        let mut s = online(vec![vec![], vec![]], 6);
        s.tcp_rtt_ms = Some(None);
        assert_eq!(classify(&s, &cfg).0, Verdict::Offline(OfflineCause::Internet));
        s.gateway_rtt_ms = Some(None);
        assert_eq!(classify(&s, &cfg).0, Verdict::Offline(OfflineCause::LocalNetwork));
    }

    #[test]
    fn high_latency_and_jitter() {
        let s = online(vec![vec![300.0, 420.0, 310.0]], 3);
        let (v, _, _) = classify(&s, &Config::default());
        assert_eq!(v, Verdict::Degraded(degraded::HIGH_LATENCY | degraded::HIGH_JITTER));
    }
}
