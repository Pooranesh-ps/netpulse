//! Minimal file logger with size-based rotation.
//!
//! Deliberately not `env_logger`/`tracing-subscriber`: those pull in regex
//! and formatting machinery we do not need. Log lines are written only for
//! state changes, warnings and errors, never for every routine check, so the
//! disk is not touched every 30 seconds.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 1024 * 1024; // rotate at 1 MiB, keep one old file

struct Sink {
    path: PathBuf,
    file: Option<File>,
    written: u64,
    echo_stderr: bool,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

pub fn init(path: PathBuf, echo_stderr: bool) {
    let (file, written) = open(&path);
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Sink { path, file, written, echo_stderr });
}

fn open(path: &PathBuf) -> (Option<File>, u64) {
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            (Some(f), len)
        }
        Err(_) => (None, 0),
    }
}

pub fn write(level: &str, msg: std::fmt::Arguments) {
    let line = format!("{} {:<5} {}\n", crate::util::fmt_local(crate::util::now_unix()), level, msg);
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_mut() else {
        eprint!("{line}");
        return;
    };
    if s.echo_stderr {
        eprint!("{line}");
    }
    if s.written + line.len() as u64 > MAX_LOG_BYTES {
        s.file = None;
        let old = s.path.with_extension("log.1");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&s.path, &old);
        let (f, w) = open(&s.path);
        s.file = f;
        s.written = w;
    }
    if let Some(f) = s.file.as_mut() {
        if f.write_all(line.as_bytes()).is_ok() {
            s.written += line.len() as u64;
        }
    }
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::logger::write("INFO", format_args!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::logger::write("WARN", format_args!($($t)*)) } }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::logger::write("ERROR", format_args!($($t)*)) } }
