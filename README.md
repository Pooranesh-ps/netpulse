# NetPulse

A very lightweight internet connection monitor for Windows. It runs quietly in
the background, notices when your connection drops or gets bad, and keeps a
local history of outages and connection quality so you can see what happened
and when.

## Components

* **NetPulse Core** (`core/`, Rust): the background monitor. A single small
  exe that uses very little CPU and memory.
* **Corner widget**: a tiny always-on-top pill in the bottom-left corner of
  the screen showing the connection status, current ping, live download and
  upload speed, and today's uptime
  (`● 24 ms  ↓ 48 Mbps  ↑ 4.2 Mbps · 99.9% today`). The speed is the traffic
  your PC is already moving, read from Windows' adapter counters; it sends no
  test data. Plain Win32 drawing, a few MB of memory, no taskbar button, and
  it hides itself while a full-screen game or video is in front. Drag it
  anywhere; right-click to hide it or turn the speed off.
* **Dashboard**: opens when you click the widget or start NetPulse from the
  Start menu. History chart, outage list, "check now", and a speed test
  (download, upload, latency) that runs only when you press the button. It
  runs only while it is open.

## Features

* **Multi-signal checks:** route, router, two public hosts by ping, a TCP
  fallback and DNS, combined into a healthy / degraded / offline verdict with
  a likely cause for each outage.
* **Adaptive checking:** every 30 s when healthy, 10 s when unstable, quick
  confirmation checks, and backoff while offline. Windows network-change
  notifications trigger an immediate re-check.
* **Outage history:** confirmed outages, short blips and recoveries are stored
  in a local SQLite database, with sleep and hibernate handled correctly.
* **Very low overhead:** the monitor is one small exe that uses a few MB of
  memory and a tiny fraction of one CPU core.
* **Private by design:** no account, no telemetry; all data stays on your PC.

## Tech stack

* **Rust** (2021 edition) for the monitor, widget and dashboard host.
* **SQLite** via [rusqlite](https://github.com/rusqlite/rusqlite) (bundled) for
  history.
* **Win32 API** via [windows-sys](https://github.com/microsoft/windows-rs) for
  networking, the corner widget and system integration.
* **WebView2** via [wry](https://github.com/tauri-apps/wry) and
  [tao](https://github.com/tauri-apps/tao) for the dashboard, with a plain
  HTML/CSS/JavaScript front end (`core/dashboard/`).
* **PowerShell** installer and packaging scripts, **MSIX** packaging for the
  Microsoft Store, and **GitHub Actions** for CI and releases.

NetPulse is free and open source under the [MIT license](LICENSE).

> **Status: early release.** The monitoring engine is complete and tested
> automatically on Windows, but it has had little real-world use so far.
> Please [open an issue](https://github.com/Pooranesh-ps/netpulse/issues) if
> something doesn't work.

## Install (Windows 10 or 11, 64-bit)

**Recommended: Microsoft Store.** Install
[NetPulse Lite from the Microsoft Store](https://apps.microsoft.com/detail/9NR2P08ZGHR7),
or run this in PowerShell or Terminal:

```powershell
winget install --id 9NR2P08ZGHR7 --source msstore
```

The Store version is signed by Microsoft, so it installs even on Windows 11
PCs with **Smart App Control** turned on. Open **NetPulse Lite** from the
Start menu once to start it; after that it starts by itself when you sign in.
The `netpulse-core` command below works in any Terminal. Uninstall it like any
Store app.

**Without the Store.** No administrator rights are needed: these install for
your Windows user only.

**Option 1: one command** (also works with Smart App Control on). Open PowerShell (press Start, type `PowerShell`,
press Enter) and paste:

```powershell
irm https://raw.githubusercontent.com/Pooranesh-ps/netpulse/main/scripts/install.ps1 | iex
```

**Option 2: download** (blocked when Smart App Control is on, because
Windows then refuses every script downloaded from the internet, including
`install.cmd`; use the Store or Option 1). Go to the
[latest release](https://github.com/Pooranesh-ps/netpulse/releases/latest),
download `NetPulse-<version>-windows-x64.zip`, unzip it, and double-click
`install.cmd` (or right-click `install.ps1` > *Run with PowerShell*).

Either way, the installer:

* copies `netpulse-core.exe`, `netpulse-widget.exe` and
  `netpulse-dashboard.exe` to `%LOCALAPPDATA%\Programs\NetPulse`,
* starts monitoring (no window) and the corner widget now, and every time you
  sign in,
* adds **NetPulse** to the Start menu (opens the dashboard),
* adds **NetPulse** to *Settings > Apps* so you can uninstall it from there.

Running the installer again upgrades NetPulse and keeps your history.

The exe in the download is not code-signed, so Windows SmartScreen or your
antivirus may warn about it the first time (*More info > Run anyway*). On
Windows 11 PCs with **Smart App Control** turned on, whether an unsigned exe
may run depends on Microsoft's cloud check, so the Microsoft Store version is
the dependable choice there (how it is built:
[packaging/msix](packaging/msix/README.md)).
Every release lists SHA-256 checksums in `SHA256SUMS.txt`, and the
one-command installer checks them for you.

## Use

NetPulse works on its own once installed. Glance at the widget in the
bottom-left corner, or click it (or open NetPulse from the Start menu) for
the full history. Hid the widget? Open the dashboard and click
*Show corner widget* at the bottom.

From PowerShell (with the Store version, just type `netpulse-core status`
or `netpulse-core once`):

```powershell
& "$env:LOCALAPPDATA\Programs\NetPulse\netpulse-core.exe" status   # outages and quality, last 24 hours
& "$env:LOCALAPPDATA\Programs\NetPulse\netpulse-core.exe" once     # check the connection right now, explained
& "$env:LOCALAPPDATA\Programs\NetPulse\netpulse-core.exe" export --output outages.csv   # every outage as CSV, e.g. for your provider
& "$env:LOCALAPPDATA\Programs\NetPulse\netpulse-core.exe" stop     # stop it until you next sign in
```

## Uninstall

*Settings > Apps > Installed apps > NetPulse > Uninstall*, or run
`%LOCALAPPDATA%\Programs\NetPulse\uninstall.ps1`. Your history is kept in
`%LOCALAPPDATA%\NetPulse` unless you delete that folder (or run the
uninstaller with `-RemoveData`).

## Privacy, data and settings

Everything stays on your PC in `%LOCALAPPDATA%\NetPulse\`:
`netpulse.db` (history), `netpulse-core.log`, and an optional
`netpulse.conf` (copy [netpulse.conf.example](netpulse.conf.example) there to
change the check intervals or test servers). Your history is
never sent anywhere. In the background, the only network traffic is small
connectivity tests: pings, TCP handshakes, and one DNS lookup per check.

The dashboard's speed test is the one exception: when you press its button, it
downloads and uploads test data to and from `speed.cloudflare.com`, so
Cloudflare sees your IP address, as any website would. It never runs by itself.

## Build from source

```powershell
# Windows (Rust from https://rustup.rs, MSVC or GNU toolchain)
cd core
cargo build --release
.\target\release\netpulse-core.exe once      # one check, explained
.\target\release\netpulse-core.exe run       # monitor until Ctrl+C
.\target\release\netpulse-core.exe status    # history summary
.\target\release\netpulse-core.exe stop      # stop a running instance cleanly
```

Install your own build with
`powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -ExePath core\target\release\netpulse-core.exe`.

Cross-compiling from Linux: `rustup target add x86_64-pc-windows-gnu`, install
`gcc-mingw-w64-x86-64`, then run `cargo build --release --target x86_64-pc-windows-gnu`.

Design notes: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/MILESTONE-1.md](docs/MILESTONE-1.md).

## Test

```sh
cd core
cargo test                                         # unit tests (any OS)
sudo tests/linux/scenario.sh target/debug/netpulse-core   # Linux: simulated outage end-to-end
```

On Windows, measure real resource use with `scripts\measure-windows.ps1`.
GitHub Actions runs the unit tests on Windows and Linux for every change, and
on Windows also installs the built exe, checks it runs in the background and
saves history, then uninstalls it.

## Releasing

1. Set `version` in `core/Cargo.toml` (for example `0.1.0`) and merge to `main`.
2. Tag and push: `git tag v0.1.0 && git push origin v0.1.0`.

The Release workflow builds the exe on Windows, publishes it with the zip and
`SHA256SUMS.txt` as a GitHub release, and then checks that the one-command
installer can install it.

## Contributing

Issues and pull requests are welcome. Please run `cargo test` in `core/`
before opening a pull request.
