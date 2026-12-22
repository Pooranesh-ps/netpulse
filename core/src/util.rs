use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Format unix seconds as `YYYY-MM-DD HH:MM:SSZ` without a date/time crate.
pub fn fmt_utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Format unix seconds in the computer's local time zone, with its UTC offset,
/// e.g. `2026-12-18 22:08:42 +05:30`. Falls back to UTC if the zone is unknown.
pub fn fmt_local(ts: i64) -> String {
    match utc_offset_secs(ts) {
        Some(off) => {
            let base = fmt_utc(ts + off);
            let sign = if off < 0 { '-' } else { '+' };
            let a = off.abs();
            format!("{} {sign}{:02}:{:02}", &base[..base.len() - 1], a / 3600, (a / 60) % 60)
        }
        None => fmt_utc(ts),
    }
}

/// Unix time of the most recent local midnight at or before `ts`
/// (UTC midnight if the time zone is unknown).
pub fn local_midnight(ts: i64) -> i64 {
    let off = utc_offset_secs(ts).unwrap_or(0);
    ts - (ts + off).rem_euclid(86_400)
}

/// Local time minus UTC at `ts`, in seconds (daylight saving included).
#[cfg(windows)]
fn utc_offset_secs(ts: i64) -> Option<i64> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME counts 100 ns ticks since 1601-01-01.
    let ticks = (ts.checked_add(11_644_473_600)?).checked_mul(10_000_000)? as u64;
    let utc_ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        let mut local_ft: FILETIME = std::mem::zeroed();
        if FileTimeToSystemTime(&utc_ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut local_ft) == 0
        {
            return None;
        }
        let local_ticks = ((local_ft.dwHighDateTime as u64) << 32) | local_ft.dwLowDateTime as u64;
        Some((local_ticks as i64 - ticks as i64) / 10_000_000)
    }
}

#[cfg(unix)]
fn utc_offset_secs(ts: i64) -> Option<i64> {
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    Some(tm.tm_gmtoff as i64)
}

pub fn fmt_duration(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, (s / 60) % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_utc() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(fmt_utc(1_766_000_000), "2025-12-17 19:33:20Z");
        assert_eq!(fmt_utc(951_782_400), "2000-02-29 00:00:00Z");
    }
    #[test]
    fn formats_local_with_offset() {
        let s = fmt_local(1_766_000_000);
        // "YYYY-MM-DD HH:MM:SS +HH:MM" (or the UTC fallback).
        assert!(s.len() == 26 || s.ends_with('Z'), "{s}");
    }
    #[cfg(unix)]
    #[test]
    fn local_matches_tz_when_set() {
        // Only meaningful when the test run sets TZ=Asia/Kolkata.
        if std::env::var("TZ").as_deref() == Ok("Asia/Kolkata") {
            assert_eq!(fmt_local(0), "1970-01-01 05:30:00 +05:30");
        }
    }
    #[test]
    fn midnight_is_within_a_day() {
        let t = 1_766_000_000;
        let m = local_midnight(t);
        assert!(m <= t && t - m < 86_400);
        assert_eq!(local_midnight(m), m);
    }
    #[test]
    fn formats_duration() {
        assert_eq!(fmt_duration(42), "42s");
        assert_eq!(fmt_duration(125), "2m 5s");
        assert_eq!(fmt_duration(7260), "2h 1m");
    }
}
