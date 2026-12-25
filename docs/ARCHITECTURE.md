# NetPulse architecture

NetPulse is two programs that share nothing but a database file and a local pipe.

```
                         ┌──────────────────────────────────────────┐
 Windows sign-in ──────▶ │ netpulse-core.exe  (Rust, always running) │
 (HKCU Run key, M4)      │                                          │
                         │  main thread ── check ── record ── wait ─┐│
                         │      ▲                                   ││
                         │      │ WaitForMultipleObjects            ││
                         │      ├── timeout (adaptive interval)     ││
                         │      ├── network-change event (OS)       ││
                         │      └── stop event                      ││
                         │                                          ││
                         │  IcmpSendEcho · TCP connect · UDP DNS    ││
                         │  SQLite (WAL, batched) ◀─────────────────┘│
                         │  named pipe server (M3, current user only)│
                         └───────────────┬──────────────────────────┘
                                         │ \\.\pipe\NetPulse-<user SID>
                                         │ + read-only SQLite for graphs
                         ┌───────────────▼──────────────────────────┐
 user opens it ────────▶ │ NetPulse Dashboard (Rust + WebView2)      │
                         │ status, graphs, settings, explanations    │
                         │ closing it never stops the Core           │
                         └──────────────────────────────────────────┘
```

## NetPulse Core (Milestone 1, implemented)

| Module | Job |
|---|---|
| `main.rs` | CLI: `run`, `once`, `status`, `export`, `stop`. |
| `export.rs` | Outage history as CSV. |
| `engine.rs` | The loop: check → classify → schedule → record → wait. |
| `monitor.rs` | Runs the probes for one check and turns signals into a verdict. |
| `scheduler.rs` | Pure state machine for adaptive intervals and outage detection. |
| `probe.rs` | ICMP echo via `IcmpSendEcho`, TCP connect probe, default gateway via `GetBestRoute`. |
| `dns.rs` | One raw UDP DNS query to the configured DNS server. |
| `storage.rs` | SQLite schema, batched writes, retention, crash recovery. |
| `platform.rs` | Event-based waiting, network change notifications, stop signal, single instance. |
| `config.rs` | `netpulse.conf` (`key = value`), validated with safe defaults. |
| `logger.rs` | Small rotating log file (1 MiB, one backup). |

### One thread, no busy waiting

The Core runs on a single thread. Between checks it is blocked in
`WaitForMultipleObjects` on two kernel events, so it uses no CPU at all while
waiting. It wakes up for one of three reasons:

1. **Timeout:** the next scheduled check is due.
2. **Network change:** Windows calls our callback (`NotifyIpInterfaceChange`
   and `NotifyRouteChange2`) on a system thread-pool thread, and the callback
   only sets an event. We then wait 2 s for the burst of notifications to
   settle and check once. Plugging in a cable or switching Wi-Fi is therefore
   noticed in about 2 s, without polling.
3. **Stop:** Ctrl+C, console close, logoff, or `netpulse-core stop` (a named
   event in the `Local\` namespace, so only the same user's session can open it).

We do not use an async runtime. Tokio would add worker threads and about
1 to 2 MB of memory to wait on a timer that the OS already gives us.

### What one check does

| Signal | How | Why |
|---|---|---|
| Default route present? | `GetBestRoute` | No route means Wi-Fi off or cable out. That is not an ISP outage. |
| Router answers? | 1 ping to the gateway | Separates "home network problem" from "provider problem". Many routers ignore ping, so this only decides the *cause*, never whether we are online. |
| Internet answers? | 3 pings each to 1.1.1.1 and 8.8.8.8 (two providers) | Gives latency, loss and jitter. One provider failing alone counts as "degraded", not "offline". |
| Ping blocked? | TCP connect to port 443 on the same hosts | Some networks block ping. A TCP handshake, or even a refusal, proves the host is reachable. If ping fails twice in a row while TCP works, we stop pinging (and only retry every 10th check) so we do not wait for timeouts on every check. |
| DNS works? | One UDP query to the configured DNS server | When DNS fails, websites do not load even though the internet is up. We do not use the OS resolver, because its cache would hide a dead DNS server. |

No `ping.exe`, no subprocesses, no raw sockets, no administrator rights.
`IcmpSendEcho` is the same API `ping.exe` uses internally.

### Verdicts

* **Healthy:** everything answered normally.
* **Degraded:** online, but with packet loss, slow responses (> 250 ms),
  uneven responses (jitter > 50 ms), failing DNS, or one test host not answering.
* **Offline:** no external host answered by ping *or* TCP. The cause is one of
  `no_network` (no route), `local_network` (the router did not answer either),
  or `internet` (the router is fine or unknown, but nothing beyond it answers).

### Adaptive schedule and outage confirmation

```
Normal (30 s) ──degraded──▶ Unstable (10 s) ──6 healthy checks──▶ Normal
   │                             │
   └──offline──▶ Suspect (re-check every 3 s, quick mode)
                    ├─ online again ─▶ "blip" event (not an outage) ─▶ Unstable
                    └─ 3 failures in a row ─▶ Offline: outage recorded
                                               retry 5 → 10 → 20 → 30 s
                                               └─ online ─▶ recovery recorded ─▶ Unstable
```

* An outage is recorded only after **3 failed checks in a row**, all of which
  tried both ping and TCP against two providers. This is the main defence
  against false outage reports. Its start time is the *first* failed check.
* While offline, "quick mode" sends one ping per host and stops at the first
  answer. That keeps each retry under about 4 s of waiting. Network change
  events still trigger an immediate re-check, so recovery is usually noticed
  within seconds, not at the next backoff step.
* **Sleep/hibernate:** if the gap between checks is much longer than planned,
  the computer was asleep. Any open outage is closed at the last moment we
  actually observed it (`end_reason = system_sleep`), so an outage never
  silently spans a night of sleep.

### Storage (SQLite)

* File: `%LOCALAPPDATA%\NetPulse\netpulse.db`, WAL mode, `synchronous=NORMAL`,
  256 KiB page cache.
* `samples`: one row per check (verdict, latency min/avg/max, jitter, loss,
  router, DNS, TCP fallback flag). That is about 2,900 rows a day, roughly
  150 KB/day, kept for 30 days.
* `outages`: start, end, cause, end reason. Kept for 365 days.
* `events`: blips, engine start/stop.
* **Batching:** samples are buffered in memory and written in one transaction
  every 10 minutes or every 30 samples. Outage start/end are written
  immediately, together with the buffer, because they matter most after a crash.
* **Crash safety:** an outage left open by a crash or power cut is closed on
  the next start at the last recorded sample.
* **Errors:** a failed write keeps the buffer (capped at 5,000 rows) and retries
  later. If the database cannot be opened, monitoring continues and the open is
  retried every minute. Database problems never stop monitoring.
* Retention runs once a day.

### Dependencies and their memory cost

| Dependency | Why | Cost |
|---|---|---|
| `rusqlite` + bundled SQLite | Required storage. Bundled, so there is no DLL to ship and the version is known. | About 1 MB of code. Heap is capped by the 256 KiB page cache. |
| `windows-sys` | Raw Win32 bindings (IP Helper, events, console). | Zero runtime cost: declarations only. |
| `libc` (Linux dev builds only) | Ping socket, signals. | Zero runtime cost. |

**Deliberately avoided** because each would raise memory, threads or binary size:

| Avoided | Cost it would add | Used instead |
|---|---|---|
| tokio / async-std | One worker thread per core, about 1–2 MB | One blocking thread plus OS events |
| reqwest / hyper / rustls | TLS stack, connection pools, several MB | Raw ICMP/TCP/UDP probes; no HTTP needed |
| trust-dns / hickory | Async runtime and resolver caches | 60 lines of DNS wire format |
| serde + toml / serde_json | Code size, allocations | Hand-parsed `key = value` |
| tracing-subscriber / env_logger | regex, formatting layers | 70-line rotating file logger |
| chrono | Time-zone database | Unix seconds; local-time formatting by hand using the offset from the OS |
| surge-ping / pnet | Raw sockets, which need admin, plus async | `IcmpSendEcho` |

### Security and privacy

* The only traffic the Core sends is pings, TCP handshakes (no data) and one
  DNS question for a fixed name. These go to the configured test hosts and the
  user's own DNS server. No monitoring data ever leaves the machine.
* It does not read browsing history, inspect traffic, or capture packets.
* It runs as the signed-in user and never asks for administrator rights.
* The stop event and single-instance mutex live in the per-session `Local\`
  namespace with the default per-user security descriptor.
* It runs no shell commands and starts no processes.

## Later milestones (designed, not yet built)

### M2: Resource measurement on Windows
Run `scripts/measure-windows.ps1` for 10 to 60 minutes in each state (healthy,
unstable, offline). Check for growth in private bytes (leaks), and look at
handle count and thread count. Profile with Windows Performance Recorder if a
target is missed.

### M3: Dashboard and IPC
* **Transport:** a named pipe, `\\.\pipe\NetPulse-<user SID>`, created with an
  explicit DACL that grants access only to the current user's SID (plus
  SYSTEM), and `PIPE_REJECT_REMOTE_CLIENTS`. The pipe is opened with
  overlapped I/O and its event is added to the same `WaitForMultipleObjects`
  call, so the Core stays single-threaded.
* **Protocol:** newline-delimited JSON, one request and one response:
  `status`, `history{from,to,resolution}`, `outages{limit}`, `get_config`,
  `set_config{...}`, `check_now`. The JSON is hand-written on the Rust side,
  because the messages are tiny and fixed.
* For large graphs the dashboard may also open the SQLite file **read-only**.
  WAL mode lets it read while the Core writes.
* The dashboard is a separate process. Closing it only closes the pipe client.

### M4: Windows integration
* Start at sign-in through `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
  This is per user and needs no admin. There is no service and no scheduled
  task. The dashboard has a toggle for it.
* Build as a windowless GUI-subsystem executable, so no console flashes. Add
  a hidden message-only window to receive `WM_QUERYENDSESSION` and
  `WM_ENDSESSION`, so logoff and shutdown flush the database cleanly. "Safe
  restart" means: stop event, wait for the mutex to be released, then start.
* Interim, until this lands: `scripts/install.ps1` already adds the Run entry
  and launches the console exe through `conhost.exe --headless`, so no window
  appears. Until the message-only window exists, a shutdown may lose checks
  that were not yet flushed (at most `flush_interval_secs`).

### M5: History and diagnostics
Hourly and daily rollup tables for long-range graphs. A "what happened"
explanation for each outage. Uptime per day.

### M6: Packaging
Per-user installer (no admin) or zip, code signing if available, and a GitHub
release with checksums. Done early, except code signing: `scripts/install.ps1`
(per user, no admin, Settings > Apps entry, uninstaller) and
`.github/workflows/release.yml` (zip, exe and `SHA256SUMS.txt` on each `v*` tag).
