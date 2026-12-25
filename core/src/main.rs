//! NetPulse Core — lightweight background internet connection monitor.

use netpulse_core::config::{self, Config};
use netpulse_core::{dns, engine, export, logger, platform, report, storage, util};
use netpulse_core::{error, info, warn};
use netpulse_core::monitor::{degraded, Mode, Monitor, Verdict};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "NetPulse Core — lightweight internet connection monitor

USAGE:
    netpulse-core [COMMAND] [--data-dir <DIR>] [--quiet] [--output <FILE>]

COMMANDS:
    run       Monitor in the foreground until stopped (default)
    once      Run one check now and explain the result, then exit
    status    Summarise the stored history (last 24 hours, recent outages)
    export    Write all recorded outages as CSV (to --output <FILE>, or the screen)
    stop      Ask the running NetPulse Core to shut down cleanly
    help      Show this message

Data, settings (netpulse.conf) and logs live in %LOCALAPPDATA%\\NetPulse
on Windows unless --data-dir is given.";

fn main() -> ExitCode {
    let mut cmd = "run".to_string();
    let mut data_dir = config::default_data_dir();
    let mut quiet = false;
    let mut output: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => match args.next() {
                Some(d) => data_dir = PathBuf::from(d),
                None => return fail("--data-dir needs a folder"),
            },
            "--quiet" => quiet = true,
            "--output" => match args.next() {
                Some(f) => output = Some(PathBuf::from(f)),
                None => return fail("--output needs a file name"),
            },
            "-h" | "--help" | "help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("netpulse-core {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "run" | "once" | "status" | "export" | "stop" | "report" => cmd = a,
            other => return fail(&format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    if output.is_some() && cmd != "export" {
        return fail("--output only works with the export command");
    }
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        return fail(&format!("cannot create data folder {}: {e}", data_dir.display()));
    }
    let (cfg, warnings) = Config::load(&data_dir.join("netpulse.conf"));

    match cmd.as_str() {
        "run" => {
            logger::init(data_dir.join("netpulse-core.log"), !quiet);
            for w in &warnings {
                warn!("netpulse.conf {w} (using the default for that setting)");
            }
            run(cfg, data_dir)
        }
        "once" => {
            for w in &warnings {
                eprintln!("netpulse.conf {w}");
            }
            once(&cfg)
        }
        "status" => status(&data_dir),
        "export" => export_outages(&data_dir, output.as_deref()),
        // Undocumented: the dashboard's data as JSON, for troubleshooting.
        "report" => {
            let running = platform::is_running(&data_dir);
            let now = util::now_unix();
            let path = data_dir.join("netpulse.db");
            let doc = if path.exists() {
                match rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .and_then(|c| report::build(&c, now, running, env!("CARGO_PKG_VERSION")))
                {
                    Ok(d) => d,
                    Err(e) => return fail(&format!("cannot read history: {e}")),
                }
            } else {
                report::empty(now, running, env!("CARGO_PKG_VERSION"))
            };
            println!("{doc}");
            ExitCode::SUCCESS
        }
        "stop" => match platform::request_stop_of_running_instance(&data_dir) {
            Ok(true) => {
                println!("Stop requested.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("NetPulse Core is not running.");
                ExitCode::from(1)
            }
            Err(e) => fail(&format!("could not signal NetPulse Core: {e}")),
        },
        _ => unreachable!(),
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(2)
}

fn run(cfg: Config, data_dir: PathBuf) -> ExitCode {
    let _instance = match platform::Instance::acquire(&data_dir) {
        Ok(Some(i)) => i,
        Ok(None) => {
            info!("another NetPulse Core is already running; exiting");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            error!("single-instance check failed: {e}");
            return ExitCode::from(1);
        }
    };
    let waiter = match platform::Waiter::new() {
        Ok(w) => w,
        Err(e) => {
            error!("cannot set up wait handles: {e}");
            return ExitCode::from(1);
        }
    };
    engine::run(&cfg, data_dir.join("netpulse.db"), &waiter);
    ExitCode::SUCCESS
}

fn once(cfg: &Config) -> ExitCode {
    let mut m = Monitor::new();
    let s = m.check(cfg, Mode::Full, util::now_unix());
    let sig = &s.signals;
    println!("Result: {}", engine::describe(&s));
    match s.verdict {
        Verdict::Healthy => println!("  Your internet connection is working normally."),
        Verdict::Offline(c) => println!("  {}", c.explain()),
        Verdict::Degraded(f) => {
            println!("  Your internet works, but:");
            if f & degraded::PACKET_LOSS != 0 {
                println!("   - some test messages were lost (calls and games may stutter)");
            }
            if f & degraded::HIGH_LATENCY != 0 {
                println!("   - responses are slow (pages may feel sluggish)");
            }
            if f & degraded::HIGH_JITTER != 0 {
                println!("   - response times are uneven (video calls may break up)");
            }
            if f & degraded::DNS_FAILING != 0 {
                println!("   - website name lookup (DNS) is failing, so sites may not open");
            }
            if f & degraded::PARTIAL_REACH != 0 {
                println!("   - one of the test servers did not answer");
            }
        }
    }
    println!();
    println!("Details:");
    println!("  network route:   {}", if sig.has_route { "yes" } else { "no" });
    match (sig.gateway, sig.gateway_rtt_ms) {
        (Some(gw), Some(Some(ms))) => println!("  router {gw}:  answered in {ms:.1} ms"),
        (Some(gw), Some(None)) => println!("  router {gw}:  no answer to ping (many routers ignore ping)"),
        (Some(gw), None) => println!("  router {gw}:  not tested (ping unavailable)"),
        (None, _) => println!("  router:          none detected"),
    }
    println!("  ping:            {}/{} replies", sig.received, sig.sent);
    if let Some(t) = sig.tcp_rtt_ms {
        match t {
            Some(ms) => println!("  TCP fallback:    connected in {ms:.1} ms"),
            None => println!("  TCP fallback:    no answer"),
        }
    }
    if let (Some(a), Some(lo), Some(hi)) = (s.latency_ms, s.latency_min_ms, s.latency_max_ms) {
        println!("  response time:   avg {a:.1} ms (min {lo:.1}, max {hi:.1})");
    }
    if let Some(j) = s.jitter_ms {
        println!("  jitter:          {j:.1} ms");
    }
    if let Some(l) = s.loss_pct {
        println!("  packet loss:     {l:.0}%");
    }
    let dns = match sig.dns {
        Some(dns::DnsResult::Ok(t)) => format!("working ({:.0} ms)", t.as_secs_f64() * 1000.0),
        Some(dns::DnsResult::Failed) => "the DNS server answered but could not look up the test name".to_string(),
        Some(dns::DnsResult::NoResponse) => "no answer from your DNS server".to_string(),
        Some(dns::DnsResult::Unknown) => "not tested (no IPv4 DNS server configured)".to_string(),
        None => "not tested".to_string(),
    };
    println!("  DNS:             {dns}");
    if s.verdict.is_online() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn status(data_dir: &std::path::Path) -> ExitCode {
    let path = data_dir.join("netpulse.db");
    if !path.exists() {
        println!("No history yet. Start monitoring with: netpulse-core run");
        return ExitCode::SUCCESS;
    }
    let conn = match rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(c) => c,
        Err(e) => return fail(&format!("cannot open {}: {e}", path.display())),
    };
    let now = util::now_unix();
    let s = match storage::summary(&conn, now) {
        Ok(s) => s,
        Err(e) => return fail(&format!("cannot read history: {e}")),
    };
    match &s.last {
        Some((ts, v, lat, loss)) => {
            print!("Last check: {} — {v}", util::fmt_local(*ts));
            if let Some(l) = lat {
                print!(", {l:.0} ms");
            }
            if let Some(p) = loss {
                print!(", {p:.0}% loss");
            }
            println!();
        }
        None => println!("Last check: none written yet (samples are saved in batches)"),
    }
    println!("Last 24 hours: {} checks", s.checks_24h);
    if let Some(p) = s.online_pct_24h {
        println!("  online:         {p:.2}% of the time");
    }
    if let Some(l) = s.avg_latency_24h {
        println!("  response time:  {l:.1} ms average");
    }
    if let Some(l) = s.avg_loss_24h {
        println!("  packet loss:    {l:.2}% average");
    }
    if s.recent_outages.is_empty() {
        println!("No outages recorded.");
    } else {
        println!("Recent outages:");
        for (start, end, cause, reason) in &s.recent_outages {
            match end {
                Some(e) => println!(
                    "  {}  lasted {:<8} cause: {cause:<14} ended: {}",
                    util::fmt_local(*start),
                    util::fmt_duration(e - start),
                    reason.as_deref().unwrap_or("?")
                ),
                None => println!("  {}  ONGOING           cause: {cause}", util::fmt_local(*start)),
            }
        }
    }
    ExitCode::SUCCESS
}

fn export_outages(data_dir: &std::path::Path, output: Option<&std::path::Path>) -> ExitCode {
    let path = data_dir.join("netpulse.db");
    if !path.exists() {
        return fail("no history yet. Start monitoring with: netpulse-core run");
    }
    let csv = match rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| export::outages_csv(&c))
    {
        Ok(c) => c,
        Err(e) => return fail(&format!("cannot read history: {e}")),
    };
    match output {
        Some(file) => {
            if let Err(e) = std::fs::write(file, &csv) {
                return fail(&format!("cannot write {}: {e}", file.display()));
            }
            println!("Saved {} outage(s) to {}", csv.lines().count() - 1, file.display());
        }
        None => print!("{csv}"),
    }
    ExitCode::SUCCESS
}
