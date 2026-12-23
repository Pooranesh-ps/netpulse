<#
.SYNOPSIS
  Measure the memory and disk use of a published NetPulse release on this PC.
  Installs the release from GitHub (checksums verified), then samples every
  NetPulse process, including the dashboard's WebView2 helper processes.

  Figures per process (from Windows performance counters):
    Memory (Task Manager)  private working set: what Task Manager's Details tab shows
    Working set            includes shared pages (DLLs also used by other programs)
    Private bytes          memory committed for this process alone
#>
param([string]$Version = "latest")
$ErrorActionPreference = "Stop"

function Tree([int]$rootPid) {
    $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name
    $ids = @($rootPid); $added = $true
    while ($added) {
        $added = $false
        foreach ($p in $all) { if ($ids -contains $p.ParentProcessId -and $ids -notcontains $p.ProcessId) { $ids += $p.ProcessId; $added = $true } }
    }
    $ids
}
function Sample([int[]]$ids) {
    $perf = Get-CimInstance Win32_PerfRawData_PerfProc_Process | Where-Object { $ids -contains $_.IDProcess }
    [pscustomobject]@{
        Count   = @($perf).Count
        Private = ($perf | Measure-Object WorkingSetPrivate -Sum).Sum / 1MB
        WS      = ($perf | Measure-Object WorkingSet -Sum).Sum / 1MB
        Commit  = ($perf | Measure-Object PrivateBytes -Sum).Sum / 1MB
    }
}
function Watch([string]$label, [scriptblock]$ids, [int]$seconds, [int]$every = 5) {
    $s = @()
    for ($t = 0; $t -lt $seconds; $t += $every) { $s += Sample (& $ids); Start-Sleep -Seconds $every }
    $f = { param($p) "{0:N1}-{1:N1} MB" -f ($s | Measure-Object $p -Minimum).Minimum, ($s | Measure-Object $p -Maximum).Maximum }
    "{0,-34} processes {1}  |  Task Manager memory {2}  |  working set {3}  |  private bytes {4}" -f $label, ($s | Measure-Object Count -Maximum).Maximum, (& $f Private), (& $f WS), (& $f Commit)
}

$os = Get-CimInstance Win32_OperatingSystem; $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
"Machine: $($os.Caption) $($os.Version), $($cpu.Name), $([math]::Round($os.TotalVisibleMemorySize / 1MB, 1)) GB RAM"

& ([scriptblock]::Create((Invoke-WebRequest -UseBasicParsing https://raw.githubusercontent.com/Pooranesh-ps/netpulse/main/scripts/install.ps1).Content)) -Version $Version
$dir = Join-Path $env:LOCALAPPDATA "Programs\NetPulse"
& (Join-Path $dir "netpulse-core.exe") --version
"Installed size: {0:N2} MB ({1})" -f ((Get-ChildItem $dir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB), (((Get-ChildItem $dir -File) | ForEach-Object { "{0} {1:N2} MB" -f $_.Name, ($_.Length / 1MB) }) -join ", ")

Start-Sleep -Seconds 60   # let monitoring settle (first checks, database open)
$core = (Get-Process netpulse-core).Id; $widget = (Get-Process netpulse-widget).Id
""
"--- Always running (sampled every 5 s for 2 minutes) ---"
Watch "Background monitor (netpulse-core)" { @($core) } 120
Watch "Corner bar (netpulse-widget)" { @($widget) } 60

""
"--- Dashboard (only while open) ---"
$d = Start-Process (Join-Path $dir "netpulse-dashboard.exe") -PassThru
Start-Sleep -Seconds 15
Watch "Dashboard open, idle" { Tree $d.Id } 30
$names = (Get-CimInstance Win32_Process | Where-Object { (Tree $d.Id) -contains $_.ProcessId } | Group-Object Name | ForEach-Object { "$($_.Count) x $($_.Name)" }) -join ", "
"  processes: $names"
Get-Process -Id $d.Id | ForEach-Object { $_.CloseMainWindow() | Out-Null }
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Process netpulse-dashboard, msedgewebview2 -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dir*" -or $_.Id -eq $d.Id }) -and (Get-Date) -lt $deadline) { Start-Sleep 1 }
$left = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "msedgewebview2.exe" -and $_.CommandLine -like "*NetPulse*" }).Count + @(Get-Process netpulse-dashboard -ErrorAction SilentlyContinue).Count
"Dashboard closed: $left NetPulse dashboard/WebView2 processes left running"

$d = Start-Process (Join-Path $dir "netpulse-dashboard.exe") -ArgumentList "--speedtest" -PassThru
Start-Sleep -Seconds 3
Watch "Dashboard during a speed test" { Tree $d.Id } 30 2
Get-Process -Id $d.Id | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Start-Sleep -Seconds 10

""
Watch "Corner bar after dashboard use" { @($widget) } 10
