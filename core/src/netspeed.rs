//! Live download and upload speed for the corner widget, like a taskbar
//! speed meter. It measures the traffic this PC is already sending and
//! receiving; it never sends test data of its own.
//!
//! Windows keeps byte counters for every network interface. The widget reads
//! them once a second (`GetIfTable2`) and divides the change by the time
//! between readings.

/// Bytes received and sent so far by all real network adapters.
///
/// Counted: adapters that are up and are hardware (Ethernet, Wi-Fi, mobile
/// broadband). Skipped: loopback, VPN and other virtual adapters, and the
/// "filter" layers Windows stacks on top of Wi-Fi adapters, since their
/// traffic is already counted on the real adapter underneath.
#[cfg(windows)]
pub fn totals() -> Option<(u64, u64)> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    const IF_OPER_STATUS_UP: i32 = 1;
    const HARDWARE_INTERFACE: u8 = 1 << 0;
    const FILTER_INTERFACE: u8 = 1 << 1;
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table) != 0 || table.is_null() {
            return None;
        }
        let n = (*table).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), n);
        let (mut rx, mut tx) = (0u64, 0u64);
        for r in rows {
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            if r.OperStatus as i32 == IF_OPER_STATUS_UP && flags & HARDWARE_INTERFACE != 0 && flags & FILTER_INTERFACE == 0 {
                rx = rx.wrapping_add(r.InOctets);
                tx = tx.wrapping_add(r.OutOctets);
            }
        }
        FreeMibTable(table.cast());
        Some((rx, tx))
    }
}

#[cfg(not(windows))]
pub fn totals() -> Option<(u64, u64)> {
    None
}

/// Speed between two readings `secs` apart, in bytes per second. A counter
/// that went backwards (an adapter was removed or reset) gives 0, not a spike.
pub fn rate(before: (u64, u64), after: (u64, u64), secs: f64) -> (f64, f64) {
    if secs <= 0.0 {
        return (0.0, 0.0);
    }
    let per = |a: u64, b: u64| if b >= a { (b - a) as f64 / secs } else { 0.0 };
    (per(before.0, after.0), per(before.1, after.1))
}

/// Bytes per second as an internet-plan style figure: "640 kbps",
/// "4.2 Mbps", "48 Mbps", "1.2 Gbps".
pub fn fmt_rate(bytes_per_sec: f64) -> String {
    let bits = bytes_per_sec.max(0.0) * 8.0;
    if bits < 1_000.0 {
        "0 kbps".into()
    } else if bits < 999_500.0 {
        format!("{:.0} kbps", bits / 1e3)
    } else if bits < 9.95e6 {
        format!("{:.1} Mbps", bits / 1e6)
    } else if bits < 999.5e6 {
        format!("{:.0} Mbps", bits / 1e6)
    } else {
        format!("{:.1} Gbps", bits / 1e9)
    }
}

/// The widest texts `fmt_rate` produces; the widget sizes each speed slot to
/// fit them all, so its width stays steady while the numbers change.
pub const WIDEST: [&str; 4] = ["888 kbps", "8.8 Mbps", "888 Mbps", "8.8 Gbps"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_an_internet_plan() {
        assert_eq!(fmt_rate(0.0), "0 kbps");
        assert_eq!(fmt_rate(80_000.0), "640 kbps");
        assert_eq!(fmt_rate(525_000.0), "4.2 Mbps");
        assert_eq!(fmt_rate(6_000_000.0), "48 Mbps");
        assert_eq!(fmt_rate(150_000_000.0), "1.2 Gbps");
    }

    #[test]
    fn rate_ignores_counter_resets() {
        assert_eq!(rate((1000, 500), (3000, 700), 2.0), (1000.0, 100.0));
        assert_eq!(rate((5000, 500), (100, 700), 1.0), (0.0, 200.0));
        assert_eq!(rate((0, 0), (10, 10), 0.0), (0.0, 0.0));
    }
}
