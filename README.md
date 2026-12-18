# NetPulse

A very lightweight Windows internet connection monitor.

* **NetPulse Core** (`core/`, Rust): runs quietly in the background, checks
  your connection, and records outages and connection quality locally.
* **NetPulse Dashboard** (Python + PySide6): planned for Milestone 3. Shows
  the history in plain English. It runs only when you open it.

Status: **Milestone 1 (monitoring engine) complete.** See
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/MILESTONE-1.md](docs/MILESTONE-1.md).

## Build

```powershell
# Windows (Rust from https://rustup.rs, MSVC or GNU toolchain)
cd core
cargo build --release
.\target\release\netpulse-core.exe once      # one check, explained
.\target\release\netpulse-core.exe run       # monitor until Ctrl+C
.\target\release\netpulse-core.exe status    # history summary
.\target\release\netpulse-core.exe stop      # stop a running instance cleanly
```

Cross-compiling from Linux: `rustup target add x86_64-pc-windows-gnu`, install
`gcc-mingw-w64-x86-64`, then run `cargo build --release --target x86_64-pc-windows-gnu`.

## Test

```sh
cd core
cargo test                                         # unit tests (any OS)
sudo tests/linux/scenario.sh target/debug/netpulse-core   # Linux: simulated outage end-to-end
```

On Windows, measure real resource use with `scripts\measure-windows.ps1`.

## Data and settings

Everything is stored in `%LOCALAPPDATA%\NetPulse\`:
`netpulse.db` (history), `netpulse-core.log`, and an optional
`netpulse.conf` (see `netpulse.conf.example`). Nothing is sent anywhere.
The only network traffic is small connectivity tests: pings, TCP handshakes,
and one DNS lookup per check.
