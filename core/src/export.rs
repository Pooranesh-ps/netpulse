//! `export` command: the outage history as CSV, for a spreadsheet or to show
//! an internet provider.

use crate::util;
use rusqlite::Connection;
use std::fmt::Write;

/// Every stored outage, oldest first. Times are local with their UTC offset.
/// End, duration and end reason are empty while an outage is ongoing.
pub fn outages_csv(conn: &Connection) -> rusqlite::Result<String> {
    let mut st = conn.prepare("SELECT start_ts, end_ts, cause, end_reason FROM outages ORDER BY start_ts, id")?;
    let mut rows = st.query([])?;
    let mut out = String::from("start,end,duration_seconds,cause,end_reason\r\n");
    while let Some(r) = rows.next()? {
        let start: i64 = r.get(0)?;
        let end: Option<i64> = r.get(1)?;
        let cause: String = r.get(2)?;
        let reason: Option<String> = r.get(3)?;
        let _ = write!(
            out,
            "{},{},{},{},{}\r\n",
            util::fmt_local(start),
            end.map(util::fmt_local).unwrap_or_default(),
            end.map(|e| (e - start).max(0).to_string()).unwrap_or_default(),
            field(&cause),
            field(reason.as_deref().unwrap_or("")),
        );
    }
    Ok(out)
}

/// Quotes a CSV field when it needs it (RFC 4180).
fn field(v: &str) -> String {
    if v.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE outages(id INTEGER PRIMARY KEY, start_ts INTEGER, end_ts INTEGER, cause TEXT, end_reason TEXT)")
            .unwrap();
        c
    }

    #[test]
    fn lists_outages_oldest_first() {
        let c = db();
        c.execute_batch(
            "INSERT INTO outages(start_ts, end_ts, cause, end_reason) VALUES
                (5000, NULL, 'router', NULL),
                (1000, 1090, 'internet', 'recovered');",
        )
        .unwrap();
        let expected = format!(
            "start,end,duration_seconds,cause,end_reason\r\n{},{},90,internet,recovered\r\n{},,,router,\r\n",
            util::fmt_local(1000),
            util::fmt_local(1090),
            util::fmt_local(5000),
        );
        assert_eq!(outages_csv(&c).unwrap(), expected);
    }

    #[test]
    fn no_outages_gives_only_the_header() {
        assert_eq!(outages_csv(&db()).unwrap(), "start,end,duration_seconds,cause,end_reason\r\n");
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(field("internet"), "internet");
        assert_eq!(field("a,\"b\""), "\"a,\"\"b\"\"\"");
    }
}
