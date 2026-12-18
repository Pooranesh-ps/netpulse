//! DNS health check.
//!
//! We send one small UDP query straight to the system's configured DNS
//! server instead of calling the OS resolver, because the OS answers repeat
//! lookups from its cache and would report "healthy" even when the DNS
//! server is down. No DNS library is pulled in: the query is ~30 bytes and
//! the answer check is a few header fields.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DnsResult {
    /// The server answered with at least one record.
    Ok(Duration),
    /// The server answered but could not resolve the name (SERVFAIL etc.).
    Failed,
    /// No answer from any server within the timeout.
    NoResponse,
    /// No IPv4 DNS server is configured, so the check was skipped.
    Unknown,
}

pub fn check(name: &str, servers: &[Ipv4Addr], timeout: Duration) -> DnsResult {
    if servers.is_empty() {
        return DnsResult::Unknown;
    }
    let mut any_answer = false;
    // Try at most two servers so a dead primary does not mark DNS as down
    // when Windows would fail over to the secondary.
    for &server in servers.iter().take(2) {
        match query(name, server, timeout) {
            Ok(Some(rtt)) => return DnsResult::Ok(rtt),
            Ok(None) => any_answer = true,
            Err(_) => {}
        }
    }
    if any_answer { DnsResult::Failed } else { DnsResult::NoResponse }
}

/// `Ok(Some(rtt))` resolved, `Ok(None)` answered without records, `Err` no answer.
fn query(name: &str, server: Ipv4Addr, timeout: Duration) -> io::Result<Option<Duration>> {
    let id = query_id();
    let pkt = build_query(id, name)?;
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.connect(SocketAddr::from((server, 53)))?;
    let start = Instant::now();
    sock.send(&pkt)?;
    let mut buf = [0u8; 512];
    loop {
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        sock.set_read_timeout(Some(left))?;
        let n = sock.recv(&mut buf)?;
        match parse_response(&buf[..n], id) {
            Some(true) => return Ok(Some(start.elapsed())),
            Some(false) => return Ok(None),
            None => continue, // not our reply
        }
    }
}

fn query_id() -> u16 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (n ^ (n >> 16)) as u16 ^ std::process::id() as u16
}

pub fn build_query(id: u16, name: &str) -> io::Result<Vec<u8>> {
    let mut p = Vec::with_capacity(18 + name.len());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0x01, 0x00]); // standard query, recursion desired
    p.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // 1 question
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad domain name"));
        }
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.push(0);
    p.extend_from_slice(&[0, 1, 0, 1]); // QTYPE A, QCLASS IN
    Ok(p)
}

/// `None` if this is not a response to `id`; otherwise whether it resolved.
pub fn parse_response(b: &[u8], id: u16) -> Option<bool> {
    if b.len() < 12 || u16::from_be_bytes([b[0], b[1]]) != id || b[2] & 0x80 == 0 {
        return None;
    }
    let rcode = b[3] & 0x0f;
    let answers = u16::from_be_bytes([b[6], b[7]]);
    Some(rcode == 0 && answers > 0)
}

/// IPv4 DNS servers configured on this machine.
pub fn system_servers() -> Vec<Ipv4Addr> {
    sys::servers()
}

#[cfg(windows)]
mod sys {
    use std::net::Ipv4Addr;
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetNetworkParams, FIXED_INFO_W2KSP1};

    pub fn servers() -> Vec<Ipv4Addr> {
        let mut len: u32 = 0;
        unsafe { GetNetworkParams(std::ptr::null_mut(), &mut len) };
        if len == 0 {
            return Vec::new();
        }
        // u64 storage keeps the buffer aligned for FIXED_INFO.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let info = buf.as_mut_ptr().cast::<FIXED_INFO_W2KSP1>();
        if unsafe { GetNetworkParams(info, &mut len) } != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut node: *const windows_sys::Win32::NetworkManagement::IpHelper::IP_ADDR_STRING =
            unsafe { &(*info).DnsServerList };
        while !node.is_null() && out.len() < 4 {
            let s = unsafe { &(*node).IpAddress.String };
            let bytes: Vec<u8> = s.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
            if let Ok(ip) = std::str::from_utf8(&bytes).unwrap_or("").parse::<Ipv4Addr>() {
                if !ip.is_unspecified() {
                    out.push(ip);
                }
            }
            node = unsafe { (*node).Next };
        }
        out
    }
}

#[cfg(unix)]
mod sys {
    use std::net::Ipv4Addr;
    pub fn servers() -> Vec<Ipv4Addr> {
        std::fs::read_to_string("/etc/resolv.conf")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver"))
            .filter_map(|s| s.trim().parse().ok())
            .take(4)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_wire_format() {
        let q = build_query(0x1234, "a.bc").unwrap();
        assert_eq!(
            q,
            vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 2, b'b', b'c', 0, 0, 1, 0, 1]
        );
        assert!(build_query(1, "bad..name").is_err());
    }

    #[test]
    fn parses_responses() {
        let mut r = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        assert_eq!(parse_response(&r, 0x1234), Some(true));
        assert_eq!(parse_response(&r, 0x9999), None);
        r[3] = 0x82; // SERVFAIL
        assert_eq!(parse_response(&r, 0x1234), Some(false));
        r[2] = 0x01; // not a response
        assert_eq!(parse_response(&r, 0x1234), None);
    }

    /// End-to-end against a fake DNS server on localhost.
    #[test]
    fn check_against_local_server() {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = srv.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut b = [0u8; 512];
            let (n, from) = srv.recv_from(&mut b).unwrap();
            let mut resp = b[..n].to_vec();
            resp[2] |= 0x80;
            resp[7] = 1;
            srv.send_to(&resp, from).unwrap();
        });
        // `query` targets port 53, so exercise the same steps on the test port.
        let id = 7;
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(("127.0.0.1", port)).unwrap();
        sock.send(&build_query(id, "example.com").unwrap()).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut b = [0u8; 512];
        let n = sock.recv(&mut b).unwrap();
        assert_eq!(parse_response(&b[..n], id), Some(true));
        t.join().unwrap();
    }

    #[test]
    fn no_servers_is_unknown() {
        assert_eq!(check("example.com", &[], Duration::from_millis(10)), DnsResult::Unknown);
    }
}
