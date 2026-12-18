# Milestone 1: Rust background monitoring engine

## Delivered

* `netpulse-core` with the `run`, `once`, `status` and `stop` commands.
* Multi-signal connectivity checks: route, router, two public hosts by ping,
  TCP fallback, and DNS. These produce healthy / degraded / offline verdicts,
  with a cause for offline.
* Adaptive scheduling: 30 s when healthy, 10 s when unstable, 3 s
  confirmation, and 5→30 s backoff while offline. Windows network-change
  notifications trigger an immediate re-check.
* Outage detection with a 3-check confirmation, blip detection, recovery
  recording, and sleep/hibernate handling.
* SQLite history with batched writes, immediate outage writes, crash
  recovery, retention, and error tolerance.
* Clean shutdown on Ctrl+C, console close or `stop`. Single instance per user.
* A rotating log that records state changes only.

## Tests

| Suite | Result |
|---|---|
| `cargo test`: 31 unit tests (config, DNS wire format, ICMP checksum, TCP probe, verdicts, scheduler state machine, storage batching/outages/crash recovery/retention/error handling, formatting) | **31 passed**, 1 ignored (needs a real network that drops TEST-NET traffic) |
| `tests/linux/scenario.sh`: the real engine in a private network namespace: healthy → internet gone → adapter gone → restored → `stop` | **Passed**: outage confirmed 7 s after the drop, recovery noticed about 1 s after restore, one outage recorded (`internet`, 26 s, `recovered`), clean stop recorded |
| `cargo clippy` for Linux and `x86_64-pc-windows-gnu` | Clean |
| Windows cross-compile (`x86_64-pc-windows-gnu`, release) | Builds, 1.3 MB `.exe` |

## Measurements (Linux, release build, 5-minute windows)

| Scenario | RSS | Threads | CPU | Disk writes |
|---|---|---|---|---|
| Healthy network, 30 s interval, ping available | 3.6 MB (peak 3.6) | 1 | 0.02 s in 301 s = **0.007 %** of one core | 24 KB |
| Sandbox network: ping blocked (TCP fallback), DNS broken (unstable, 10 s interval) | 3.6 MB (peak 3.6) | 1 | 0.01 s in 301 s = **0.003 %** of one core | 24 KB |

Binary size: 1.48 MB on Linux, 1.33 MB on Windows (`opt-level="s"`, LTO,
stripped, `panic=abort`).

**These are Linux numbers.** Windows working set will be higher, because
every Windows process maps more system DLLs (iphlpapi, ws2_32 and so on). The
Windows executable has been cross-compiled but **not yet run on Windows**. The
Windows-only code paths (`IcmpSendEcho`, `GetBestRoute`, `GetNetworkParams`,
network change notifications, named events) still need checking on a real
machine. Milestone 2 starts with that, using `scripts/measure-windows.ps1`.

## Known limitations (planned fixes)

* Console-subsystem `.exe`. Logoff/shutdown flushing through `WM_ENDSESSION`
  and a windowless build come in M4. A hard kill can lose up to 10 minutes of
  buffered samples. Outage start/end records are written immediately and are
  not affected.
* IPv4 only. IPv6-only networks get the TCP fallback, and the DNS check is
  skipped when no IPv4 DNS server is configured.
* The outage cause stays as first detected (for example `internet`), even if
  it later becomes `no_network`. The log records the change.
* Times in the log and `status` are shown in your local time, with the UTC offset (for example `+05:30`). The database stores UTC.
