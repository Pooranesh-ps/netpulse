//! Configuration: a tiny `key = value` file, parsed by hand so the engine
//! does not need serde/toml (keeps binary size and startup memory down).

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// External hosts pinged each check. Two independent providers, so one
    /// provider having a bad day is not mistaken for an internet outage.
    pub targets: Vec<Ipv4Addr>,
    /// TCP port used as a fallback probe when ICMP (ping) is blocked.
    pub tcp_fallback_port: u16,
    /// Domain name looked up to test DNS health.
    pub dns_probe_name: String,
    /// Check interval while the connection is healthy.
    pub normal_interval: Duration,
    /// Check interval while the connection is unstable or recovering.
    pub unstable_interval: Duration,
    /// Quick re-check interval used to confirm a suspected outage.
    pub confirm_interval: Duration,
    /// Retry intervals while offline start here and double up to `offline_max_interval`.
    pub offline_min_interval: Duration,
    pub offline_max_interval: Duration,
    /// Echo requests per target per check in normal operation.
    pub pings_per_target: u32,
    /// Timeout for a single ping / TCP connect / DNS query.
    pub probe_timeout: Duration,
    /// Failed checks in a row before an outage is declared.
    pub outage_confirmations: u32,
    /// Latency (ms) above which the connection is considered unstable.
    pub high_latency_ms: u32,
    /// Jitter (ms) above which the connection is considered unstable.
    pub high_jitter_ms: u32,
    /// Flush buffered samples to SQLite at least this often.
    pub flush_interval: Duration,
    /// ...or as soon as this many samples are buffered.
    pub flush_max_samples: usize,
    /// Days of per-check samples to keep.
    pub retention_days_samples: u32,
    /// Days of outage history to keep.
    pub retention_days_outages: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            targets: vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)],
            tcp_fallback_port: 443,
            dns_probe_name: "www.msftconnecttest.com".into(),
            normal_interval: Duration::from_secs(30),
            unstable_interval: Duration::from_secs(10),
            confirm_interval: Duration::from_secs(3),
            offline_min_interval: Duration::from_secs(5),
            offline_max_interval: Duration::from_secs(30),
            pings_per_target: 3,
            probe_timeout: Duration::from_millis(1000),
            outage_confirmations: 3,
            high_latency_ms: 250,
            high_jitter_ms: 50,
            flush_interval: Duration::from_secs(600),
            flush_max_samples: 30,
            retention_days_samples: 30,
            retention_days_outages: 365,
        }
    }
}

impl Config {
    /// Load from `path`. A missing file gives defaults; bad lines are
    /// reported and skipped so a typo never stops monitoring.
    pub fn load(path: &Path) -> (Config, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text),
            Err(_) => (Config::default(), Vec::new()),
        }
    }

    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut c = Config::default();
        let mut warnings = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                warnings.push(format!("line {}: expected key = value", n + 1));
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if let Err(e) = c.set(k, v) {
                warnings.push(format!("line {}: {}: {}", n + 1, k, e));
            }
        }
        c.clamp();
        (c, warnings)
    }

    fn set(&mut self, k: &str, v: &str) -> Result<(), String> {
        let secs = |v: &str, min: u64, max: u64| -> Result<Duration, String> {
            let n: u64 = v.parse().map_err(|_| "not a number".to_string())?;
            if n < min || n > max {
                return Err(format!("must be between {min} and {max}"));
            }
            Ok(Duration::from_secs(n))
        };
        let num = |v: &str, min: u64, max: u64| -> Result<u64, String> {
            let n: u64 = v.parse().map_err(|_| "not a number".to_string())?;
            if n < min || n > max {
                return Err(format!("must be between {min} and {max}"));
            }
            Ok(n)
        };
        match k {
            "targets" => {
                let t: Result<Vec<Ipv4Addr>, _> =
                    v.split(',').map(|s| s.trim().parse::<Ipv4Addr>()).collect();
                let t = t.map_err(|_| "expected comma-separated IPv4 addresses".to_string())?;
                if t.is_empty() || t.len() > 5 {
                    return Err("give 1 to 5 addresses".into());
                }
                self.targets = t;
            }
            "tcp_fallback_port" => self.tcp_fallback_port = num(v, 1, 65535)? as u16,
            "dns_probe_name" => {
                if v.is_empty() || v.len() > 253 || !v.contains('.') {
                    return Err("expected a domain name".into());
                }
                self.dns_probe_name = v.to_string();
            }
            "normal_interval_secs" => self.normal_interval = secs(v, 10, 3600)?,
            "unstable_interval_secs" => self.unstable_interval = secs(v, 3, 300)?,
            "confirm_interval_secs" => self.confirm_interval = secs(v, 1, 60)?,
            "offline_min_interval_secs" => self.offline_min_interval = secs(v, 2, 300)?,
            "offline_max_interval_secs" => self.offline_max_interval = secs(v, 5, 900)?,
            "pings_per_target" => self.pings_per_target = num(v, 1, 10)? as u32,
            "probe_timeout_ms" => {
                self.probe_timeout = Duration::from_millis(num(v, 200, 5000)?)
            }
            "outage_confirmations" => self.outage_confirmations = num(v, 1, 10)? as u32,
            "high_latency_ms" => self.high_latency_ms = num(v, 20, 5000)? as u32,
            "high_jitter_ms" => self.high_jitter_ms = num(v, 5, 2000)? as u32,
            "flush_interval_secs" => self.flush_interval = secs(v, 30, 3600)?,
            "flush_max_samples" => self.flush_max_samples = num(v, 1, 500)? as usize,
            "retention_days_samples" => self.retention_days_samples = num(v, 1, 3650)? as u32,
            "retention_days_outages" => self.retention_days_outages = num(v, 1, 3650)? as u32,
            _ => return Err("unknown setting".into()),
        }
        Ok(())
    }

    /// Keep related settings consistent with each other.
    fn clamp(&mut self) {
        if self.offline_max_interval < self.offline_min_interval {
            self.offline_max_interval = self.offline_min_interval;
        }
        if self.unstable_interval > self.normal_interval {
            self.unstable_interval = self.normal_interval;
        }
    }
}

/// Per-user data folder: `%LOCALAPPDATA%\NetPulse` on Windows,
/// `$XDG_DATA_HOME/netpulse` or `~/.local/share/netpulse` elsewhere.
pub fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(p).join("NetPulse");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(p) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(p).join("netpulse");
        }
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join(".local/share/netpulse");
        }
    }
    PathBuf::from(".netpulse")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_gives_defaults() {
        let (c, w) = Config::parse("");
        assert_eq!(c, Config::default());
        assert!(w.is_empty());
    }

    #[test]
    fn parses_values_and_comments() {
        let (c, w) = Config::parse(
            "# comment\nnormal_interval_secs = 60\ntargets = 9.9.9.9, 1.0.0.1 # inline\n",
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.normal_interval, Duration::from_secs(60));
        assert_eq!(c.targets, vec![Ipv4Addr::new(9, 9, 9, 9), Ipv4Addr::new(1, 0, 0, 1)]);
    }

    #[test]
    fn bad_lines_are_skipped_with_warnings() {
        let (c, w) = Config::parse("normal_interval_secs = 1\nbogus = 3\nnot a pair\n");
        assert_eq!(c.normal_interval, Duration::from_secs(30));
        assert_eq!(w.len(), 3);
    }

    #[test]
    fn unstable_never_slower_than_normal() {
        let (c, _) = Config::parse("normal_interval_secs = 20\nunstable_interval_secs = 60");
        assert_eq!(c.unstable_interval, Duration::from_secs(20));
    }
}
