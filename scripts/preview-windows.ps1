<#
.SYNOPSIS
  CI check and preview: run NetPulse Core with the corner widget and the
  dashboard from a build folder, check they start, measure their memory and
  save screenshots to dist\preview.
#>
param([Parameter(Mandatory)] [string]$BinDir)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..")
$out = Join-Path $root "dist\preview"
New-Item -ItemType Directory -Force $out | Out-Null
$BinDir = Resolve-Path $BinDir

Add-Type -AssemblyName System.Drawing, System.Windows.Forms
function Save-Screen([string]$file, [System.Drawing.Rectangle]$area) {
    $bmp = New-Object System.Drawing.Bitmap $area.Width, $area.Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $bmp.Save((Join-Path $out $file), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}
function Memory([string]$name) {
    $p = Get-Process $name -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $p) { return "not running" }
    $p.Refresh()
    "{0:N1} MB working set, {1:N1} MB private" -f ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB)
}

Remove-Item (Join-Path $env:LOCALAPPDATA "NetPulse\widget-hidden"), (Join-Path $env:LOCALAPPDATA "NetPulse\widget-position") -ErrorAction SilentlyContinue

# The widget starts monitoring itself if it is not running.
Start-Process (Join-Path $BinDir "netpulse-widget.exe")
$deadline = (Get-Date).AddSeconds(20)
while (-not (Get-Process netpulse-core -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
if (-not (Get-Process netpulse-widget -ErrorAction SilentlyContinue)) { throw "netpulse-widget is not running" }
if (-not (Get-Process netpulse-core -ErrorAction SilentlyContinue)) { throw "the widget did not start netpulse-core" }
# A second copy must not open a second widget.
Start-Process (Join-Path $BinDir "netpulse-widget.exe")
Start-Sleep -Seconds 2
if (@(Get-Process netpulse-widget).Count -ne 1) { throw "a second widget opened" }

# Let a few checks run so there is something to show.
Start-Sleep -Seconds 40
$screen = [System.Windows.Forms.Screen]::PrimaryScreen
"Screen $($screen.Bounds.Width)x$($screen.Bounds.Height), work area $($screen.WorkingArea)"
Save-Screen "screen-with-widget.png" $screen.Bounds
$wa = $screen.WorkingArea
Save-Screen "widget-corner.png" (New-Object System.Drawing.Rectangle $wa.Left, ($wa.Bottom - 90), 360, 90)
$widgetMem = Memory "netpulse-widget"
$coreMem = Memory "netpulse-core"

# Hiding: the widget must exit and stay away until asked back.
New-Item -ItemType File -Force (Join-Path $env:LOCALAPPDATA "NetPulse\widget-hidden") | Out-Null
Get-Process netpulse-widget | Stop-Process
Start-Process (Join-Path $BinDir "netpulse-widget.exe")
Start-Sleep -Seconds 2
if (Get-Process netpulse-widget -ErrorAction SilentlyContinue) { throw "widget showed although hidden" }
Start-Process (Join-Path $BinDir "netpulse-widget.exe") -ArgumentList "--show"
Start-Sleep -Seconds 2
if (-not (Get-Process netpulse-widget -ErrorAction SilentlyContinue)) { throw "--show did not bring the widget back" }

# The speed test runs in the dashboard page and calls Cloudflare's speed test
# servers from a page with no web origin, so they must allow any origin.
$r = Invoke-WebRequest -UseBasicParsing -Uri "https://speed.cloudflare.com/__down?bytes=0" -Headers @{ Origin = "null" }
if ($r.Headers["Access-Control-Allow-Origin"] -ne "*") { throw "speed test server does not allow cross-origin requests: '$($r.Headers["Access-Control-Allow-Origin"])'" }
"Speed test server allows cross-origin requests"

# Dashboard: needs the WebView2 runtime (part of Windows 11 and the runner).
# --speedtest runs a speed test right away, so the screenshot shows real results.
Start-Process (Join-Path $BinDir "netpulse-dashboard.exe") -ArgumentList "--speedtest"
Start-Sleep -Seconds 45
if (-not (Get-Process netpulse-dashboard -ErrorAction SilentlyContinue)) { throw "the dashboard did not stay open" }
$dashMem = Memory "netpulse-dashboard"
Save-Screen "dashboard.png" $screen.Bounds
Get-Process netpulse-dashboard | ForEach-Object { $_.CloseMainWindow() | Out-Null }
# The embedded browser can take a few seconds to shut down.
$deadline = (Get-Date).AddSeconds(15)
while ((Get-Process netpulse-dashboard -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
if (Get-Process netpulse-dashboard -ErrorAction SilentlyContinue) { throw "the dashboard did not close (memory not freed)" }

$report = @(
    "netpulse-widget:    $widgetMem",
    "netpulse-core:      $coreMem",
    "netpulse-dashboard: $dashMem (own process only; WebView2 runs in helper processes and all exit on close)"
)
$report | Tee-Object -FilePath (Join-Path $out "memory.txt")

Get-Process netpulse-widget -ErrorAction SilentlyContinue | Stop-Process
& (Join-Path $BinDir "netpulse-core.exe") stop
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Process netpulse-core -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
"Widget and dashboard OK"

# Print the screenshots into the log as well (base64), so they can be read
# where artifact downloads are not available.
foreach ($f in Get-ChildItem $out -Filter *.png) {
    "----- BEGIN $($f.Name) -----"
    [Convert]::ToBase64String([IO.File]::ReadAllBytes($f.FullName)) -split "(.{1,16000})" | Where-Object { $_ }
    "----- END $($f.Name) -----"
}
