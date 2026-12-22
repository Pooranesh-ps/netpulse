# Microsoft Store package (MSIX)

Windows 11's Smart App Control blocks programs that are not signed by a
publisher Windows trusts. Code signing certificates cost money, but apps
published in the Microsoft Store are signed by Microsoft for free, and
individual developers can publish there for free. So NetPulse is offered in
the Store as an MSIX package.

What the package contains (one app: the Store rejects hidden entries):

| Part | What it runs | Purpose |
|---|---|---|
| Start menu entry | `netpulse-agent.exe` | Starts monitoring and the corner widget, and opens the dashboard (`netpulse-dashboard.exe`) |
| Startup task | `netpulse-startup.exe` | Starts monitoring and the corner widget (`netpulse-widget.exe`) at every sign-in (Settings > Apps > Startup can turn it off) |
| Command alias | `netpulse-core.exe` | Makes `netpulse-core status` / `once` / `stop` work in Terminal |

`netpulse-agent.exe` (`core/src/bin/netpulse-agent.rs`) is a small windowless
launcher. It is needed because a packaged startup task cannot pass arguments and
would otherwise open a console window. `netpulse-startup.exe` is a copy of it:
it starts silently because of its file name.

Inside the package, Windows keeps NetPulse's `%LOCALAPPDATA%\NetPulse` folder
(history, settings, log) in the package's private storage and deletes it when
the app is uninstalled. `netpulse-core` run from Terminal sees the same folder.

## Building

`build-msix.ps1` builds the package from `cargo build --release` output. It
needs the Windows SDK (`makeappx.exe`). The `Microsoft Store package` GitHub
Actions workflow runs it on every release tag and offers the result as the
`NetPulse-store-upload` artifact. Each GitHub release also carries the
package as `NetPulse-Lite-<version>-x64-for-Microsoft-Store.msix`.

## Uploading a new version

1. Download `NetPulse-Lite-<version>-x64-for-Microsoft-Store.msix` from the
   [release page](https://github.com/Pooranesh-ps/netpulse/releases/latest).
2. Partner Center > Apps and games > NetPulse Lite > *Start update* (or
   *Update* on the current submission).
3. *Packages*: remove the old package if you like, drag in the new `.msix`,
   wait for validation, *Save*.
4. *Store listings* (optional): update the description and screenshots.
5. *Submit to the Store*. Certification usually takes a few hours to 3 days.

The identity values in that workflow are copied from Partner Center (*Product
management > Product identity*) and must match it exactly. The app name shown
to users must be one of the names reserved under *App name reservations*.
Repository variables (`MSIX_IDENTITY_NAME`, `MSIX_PUBLISHER`,
`MSIX_PUBLISHER_DISPLAY_NAME`, `MSIX_DISPLAY_NAME`) override them.

## Testing locally

CI runs `test-msix.ps1`, which builds the package with a test identity, signs
it with a throwaway certificate, installs it, checks it runs, and removes it.
Run it yourself from an administrator PowerShell after `cargo build --release`:

```powershell
.\packaging\msix\test-msix.ps1 -BinDir core\target\release
```
