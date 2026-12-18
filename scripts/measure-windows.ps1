<#
.SYNOPSIS
  Measure NetPulse Core's real resource usage on Windows.

.DESCRIPTION
  Samples the running netpulse-core.exe every few seconds for the given
  duration and reports working set, private memory, threads, handles,
  average CPU and bytes written. Starts the engine first if it is not
  running (pass -ExePath). Read-only: it never changes system settings.

.EXAMPLE
  .\scripts\measure-windows.ps1 -ExePath .\netpulse-core.exe -Minutes 10
#>
param(
    [string]$ExePath = "",
    [int]$Minutes = 10,
    [int]$SampleSeconds = 5
)

$proc = Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) {
    if (-not $ExePath) { Write-Error "netpulse-core is not running; pass -ExePath to start it."; exit 1 }
    $proc = Start-Process -FilePath $ExePath -ArgumentList "run","--quiet" -WindowStyle Hidden -PassThru
    Write-Host "Started netpulse-core (PID $($proc.Id)); letting it settle for 30 s..."
    Start-Sleep -Seconds 30
}
$id = $proc.Id
$cpus = [Environment]::ProcessorCount

function Snap {
    $p = Get-Process -Id $id -ErrorAction Stop
    $w = Get-CimInstance Win32_Process -Filter "ProcessId=$id"
    [pscustomobject]@{
        Time      = Get-Date
        CpuSec    = $p.TotalProcessorTime.TotalSeconds
        WorkingMB = $p.WorkingSet64 / 1MB
        PrivateMB = $p.PrivateMemorySize64 / 1MB
        Threads   = $p.Threads.Count
        Handles   = $p.HandleCount
        WriteKB   = $w.WriteTransferCount / 1KB
    }
}

$first = Snap
$samples = @($first)
$end = (Get-Date).AddMinutes($Minutes)
Write-Host "Measuring PID $id for $Minutes minute(s)..."
while ((Get-Date) -lt $end) {
    Start-Sleep -Seconds $SampleSeconds
    $samples += Snap
}
$last = $samples[-1]
$wall = ($last.Time - $first.Time).TotalSeconds
$cpu = $last.CpuSec - $first.CpuSec

"{0,-28} {1}" -f "Window:", ("{0:N0} s" -f $wall)
"{0,-28} {1}" -f "Working set (now / peak):", ("{0:N1} MB / {1:N1} MB" -f $last.WorkingMB, ($samples | Measure-Object WorkingMB -Maximum).Maximum)
"{0,-28} {1}" -f "Private memory (now / peak):", ("{0:N1} MB / {1:N1} MB" -f $last.PrivateMB, ($samples | Measure-Object PrivateMB -Maximum).Maximum)
"{0,-28} {1}" -f "Private memory growth:", ("{0:N2} MB" -f ($last.PrivateMB - $first.PrivateMB))
"{0,-28} {1}" -f "Threads (min / max):", ("{0} / {1}" -f ($samples | Measure-Object Threads -Minimum).Minimum, ($samples | Measure-Object Threads -Maximum).Maximum)
"{0,-28} {1}" -f "Handles (now):", $last.Handles
"{0,-28} {1}" -f "CPU time used:", ("{0:N3} s" -f $cpu)
"{0,-28} {1}" -f "Average CPU (whole machine):", ("{0:N4} %" -f (100 * $cpu / $wall / $cpus))
"{0,-28} {1}" -f "Average CPU (one core):", ("{0:N4} %" -f (100 * $cpu / $wall))
"{0,-28} {1}" -f "Bytes written:", ("{0:N1} KB" -f ($last.WriteKB - $first.WriteKB))
