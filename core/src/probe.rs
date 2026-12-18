//! Low-level network probes: ICMP echo (ping), TCP connect, and default
//! gateway lookup.
//!
//! On Windows, ping uses the IP Helper API (`IcmpSendEcho`): no `ping.exe`
//! subprocess, no raw sockets, no administrator rights. One ICMP handle is
//! opened at start-up and reused for every probe.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PingResult {
    Reply(Duration),
    /// No reply within the timeout (or an ICMP error such as "unreachable").
    Lost,
}

pub struct Pinger {
    inner: Option<sys::IcmpHandle>,
}

impl Pinger {
    pub fn new() -> Pinger {
        let inner = match sys::IcmpHandle::open() {
            Ok(h) => Some(h),
            Err(e) => {
                crate::warn!("ICMP ping unavailable ({e}); using TCP connect probes only");
                None
            }
        };
        Pinger { inner }
    }

    /// `false` when this system does not allow unprivileged ping, so callers
    /// should rely on TCP probes instead.
    pub fn available(&self) -> bool {
        self.inner.is_some()
    }

    pub fn ping(&mut self, addr: Ipv4Addr, timeout: Duration, seq: u16) -> PingResult {
        match self.inner.as_mut() {
            Some(h) => h.echo(addr, timeout, seq),
            None => PingResult::Lost,
        }
    }
}

/// TCP connect probe. A completed handshake *or* an immediate "connection
/// refused" both prove the host answered, so both count as reachable.
pub fn tcp_probe(addr: Ipv4Addr, port: u16, timeout: Duration) -> Option<Duration> {
    let start = Instant::now();
    match TcpStream::connect_timeout(&SocketAddr::from((addr, port)), timeout) {
        Ok(_) => Some(start.elapsed()),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => Some(start.elapsed()),
        Err(_) => None,
    }
}

/// The IPv4 default gateway the system would use to reach `towards`.
/// `Ok(None)` means there is a route but it is on-link (no gateway);
/// `Err` means there is no usable route at all (adapter down, Wi-Fi off).
pub fn default_gateway(towards: Ipv4Addr) -> io::Result<Option<Ipv4Addr>> {
    sys::default_gateway(towards)
}

#[cfg_attr(windows, allow(dead_code))] // Windows builds the packet inside IcmpSendEcho
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for chunk in data.chunks(2) {
        let word = if chunk.len() == 2 {
            u16::from_be_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_be_bytes([chunk[0], 0])
        };
        sum += word as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(windows)]
mod sys {
    use super::PingResult;
    use std::io;
    use std::net::Ipv4Addr;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetBestRoute, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY,
        MIB_IPFORWARDROW,
    };

    const PAYLOAD: &[u8] = b"NetPulse-connectivity-check-0000";
    const IP_SUCCESS: u32 = 0;

    pub struct IcmpHandle {
        h: HANDLE,
        reply: Vec<u8>,
    }

    impl IcmpHandle {
        pub fn open() -> io::Result<IcmpHandle> {
            let h = unsafe { IcmpCreateFile() };
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Room for one reply + payload + an ICMP error message, as documented.
            let size = std::mem::size_of::<ICMP_ECHO_REPLY>() + PAYLOAD.len() + 8 + 64;
            Ok(IcmpHandle { h, reply: vec![0u8; size] })
        }

        pub fn echo(&mut self, addr: Ipv4Addr, timeout: Duration, _seq: u16) -> PingResult {
            let dest = u32::from_ne_bytes(addr.octets());
            let start = Instant::now();
            let n = unsafe {
                IcmpSendEcho(
                    self.h,
                    dest,
                    PAYLOAD.as_ptr().cast(),
                    PAYLOAD.len() as u16,
                    std::ptr::null(),
                    self.reply.as_mut_ptr().cast(),
                    self.reply.len() as u32,
                    timeout.as_millis().clamp(1, u32::MAX as u128) as u32,
                )
            };
            let elapsed = start.elapsed();
            if n == 0 {
                return PingResult::Lost;
            }
            // SAFETY: the buffer is larger than one ICMP_ECHO_REPLY and n >= 1.
            let r: ICMP_ECHO_REPLY =
                unsafe { std::ptr::read_unaligned(self.reply.as_ptr().cast()) };
            if r.Status != IP_SUCCESS || r.Address != dest {
                return PingResult::Lost;
            }
            // RoundTripTime has 1 ms resolution and reads 0 on fast links;
            // fall back to our own sub-millisecond measurement in that case.
            let rtt = if r.RoundTripTime == 0 {
                elapsed.min(Duration::from_millis(1))
            } else {
                Duration::from_millis(r.RoundTripTime as u64)
            };
            PingResult::Reply(rtt)
        }
    }

    impl Drop for IcmpHandle {
        fn drop(&mut self) {
            unsafe { IcmpCloseHandle(self.h) };
        }
    }

    pub fn default_gateway(towards: Ipv4Addr) -> io::Result<Option<Ipv4Addr>> {
        let mut row: MIB_IPFORWARDROW = unsafe { std::mem::zeroed() };
        let rc = unsafe { GetBestRoute(u32::from_ne_bytes(towards.octets()), 0, &mut row) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let hop = Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes());
        Ok(if hop.is_unspecified() || hop == towards { None } else { Some(hop) })
    }
}

#[cfg(unix)]
mod sys {
    use super::{checksum, PingResult};
    use std::io;
    use std::net::{Ipv4Addr, UdpSocket};
    use std::os::fd::FromRawFd;
    use std::time::{Duration, Instant};

    /// Linux/macOS unprivileged "ping socket" (SOCK_DGRAM + IPPROTO_ICMP).
    /// Used for development and tests; Windows is the shipping target.
    pub struct IcmpHandle {
        sock: UdpSocket,
    }

    impl IcmpHandle {
        pub fn open() -> io::Result<IcmpHandle> {
            let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // A datagram socket of any protocol supports send_to/recv_from,
            // so std's UdpSocket wrapper works and closes the fd on drop.
            let sock = unsafe { UdpSocket::from_raw_fd(fd) };
            Ok(IcmpHandle { sock })
        }

        pub fn echo(&mut self, addr: Ipv4Addr, timeout: Duration, seq: u16) -> PingResult {
            let mut pkt = [0u8; 40];
            pkt[0] = 8; // echo request
            pkt[6..8].copy_from_slice(&seq.to_be_bytes());
            pkt[8..].copy_from_slice(b"NetPulse-connectivity-check-0000");
            let c = checksum(&pkt);
            pkt[2..4].copy_from_slice(&c.to_be_bytes());
            let start = Instant::now();
            if self.sock.send_to(&pkt, (addr, 0)).is_err() {
                return PingResult::Lost;
            }
            let mut buf = [0u8; 128];
            loop {
                let left = timeout.saturating_sub(start.elapsed());
                if left.is_zero() || self.sock.set_read_timeout(Some(left)).is_err() {
                    return PingResult::Lost;
                }
                match self.sock.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        if n >= 8
                            && buf[0] == 0
                            && from.ip() == std::net::IpAddr::V4(addr)
                            && buf[6..8] == seq.to_be_bytes()
                        {
                            return PingResult::Reply(start.elapsed());
                        }
                        // stale reply from an earlier probe: keep waiting
                    }
                    Err(_) => return PingResult::Lost,
                }
            }
        }
    }

    pub fn default_gateway(_towards: Ipv4Addr) -> io::Result<Option<Ipv4Addr>> {
        let text = std::fs::read_to_string("/proc/net/route")?;
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() > 3 && f[1] == "00000000" {
                let flags = u16::from_str_radix(f[3], 16).unwrap_or(0);
                if flags & 0x1 == 0 {
                    continue; // route not up
                }
                let gw = u32::from_str_radix(f[2], 16).unwrap_or(0);
                let gw = Ipv4Addr::from(gw.to_le_bytes());
                return Ok(if gw.is_unspecified() { None } else { Some(gw) });
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "no default route"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn checksum_known_value() {
        // Echo request, id 0, seq 1, no payload.
        let pkt = [8u8, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(checksum(&pkt), 0xf7fe);
    }

    #[test]
    fn tcp_probe_open_port_is_reachable() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(tcp_probe(Ipv4Addr::LOCALHOST, port, Duration::from_secs(1)).is_some());
    }

    #[test]
    fn tcp_probe_refused_port_counts_as_reachable() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        // Windows re-sends the SYN after a refusal and reports it only after
        // about 2 s, so give it longer than the 1 s used elsewhere.
        let timeout = if cfg!(windows) { Duration::from_secs(5) } else { Duration::from_secs(1) };
        assert!(tcp_probe(Ipv4Addr::LOCALHOST, port, timeout).is_some());
    }

    #[test]
    #[ignore = "needs a real network that silently drops TEST-NET traffic; sandboxed CI may reject it instantly"]
    fn tcp_probe_blackhole_times_out() {
        // TEST-NET-1 is reserved and never routed.
        let r = tcp_probe(Ipv4Addr::new(192, 0, 2, 1), 9, Duration::from_millis(300));
        assert!(r.is_none());
    }
}
