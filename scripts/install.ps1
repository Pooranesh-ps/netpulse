<#
.SYNOPSIS
  Install NetPulse for the current Windows user. No administrator rights needed.

.DESCRIPTION
  * Copies netpulse-core.exe (monitoring), netpulse-widget.exe (the small
    status display in the bottom-left corner) and netpulse-dashboard.exe
    (history window) to %LOCALAPPDATA%\Programs\NetPulse
  * Starts monitoring and the widget now, and every time you sign in
  * Adds NetPulse to the Start menu (opens the dashboard)
  * Adds NetPulse to Settings > Apps so it can be uninstalled from there

  Your history and settings stay in %LOCALAPPDATA%\NetPulse.
  Running the installer again upgrades NetPulse in place and keeps your history.

  Where the program comes from, first match wins:
    1. -ExePath, if given
    2. netpulse-core.exe next to this script (the release zip)
  The widget and dashboard are taken from the same place, if present.
    3. the GitHub release (-Version, default: latest), checked against its SHA256SUMS.txt

.EXAMPLE
  # One-line install of the latest release (paste into PowerShell):
  irm https://raw.githubusercontent.com/Pooranesh-ps/netpulse/main/scripts/install.ps1 | iex

.EXAMPLE
  # From an unzipped release folder:
  powershell -ExecutionPolicy Bypass -File .\install.ps1
#>
param(
    [string]$Version = "latest",
    [string]$ExePath = "",
    [switch]$NoStart
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"   # Invoke-WebRequest is very slow with the progress bar on PowerShell 5.1

$Repo       = "Pooranesh-ps/netpulse"
$AppName    = "NetPulse"
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\NetPulse"
$DataDir    = Join-Path $env:LOCALAPPDATA "NetPulse"
$Exe        = Join-Path $InstallDir "netpulse-core.exe"
$Uninstaller = Join-Path $InstallDir "uninstall.ps1"
$RunKey     = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$UninstKey  = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\NetPulse"
# conhost --headless runs a console program with no window at all.
$Conhost    = Join-Path $env:SystemRoot "System32\conhost.exe"
$StartCmd   = "`"$Conhost`" --headless `"$Exe`" run --quiet"
# Optional companions: installed when they come with netpulse-core.exe.
$Extras     = @("netpulse-widget.exe", "netpulse-dashboard.exe")
$Widget     = Join-Path $InstallDir "netpulse-widget.exe"
$Dashboard  = Join-Path $InstallDir "netpulse-dashboard.exe"
$WidgetRunName = "NetPulse Widget"
$Shortcut   = Join-Path ([Environment]::GetFolderPath("Programs")) "NetPulse.lnk"

function Say($msg) { Write-Host "  $msg" }

function Stop-NetPulse {
    foreach ($n in "netpulse-widget", "netpulse-dashboard") {
        Get-Process -Name $n -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -like "$InstallDir\*" } | Stop-Process -Force
    }
    if (Test-Path $Exe) {
        & $Exe stop *> $null
    }
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        $p = Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue |
             Where-Object { $_.Path -eq $Exe }
        if (-not $p) { return }
        Start-Sleep -Milliseconds 300
    }
    Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $Exe } | Stop-Process -Force
}

Write-Host ""
Write-Host "Installing $AppName" -ForegroundColor Cyan

if ([Environment]::OSVersion.Platform -ne "Win32NT") {
    throw "NetPulse runs on Windows only."
}
if (-not [Environment]::Is64BitOperatingSystem) {
    throw "NetPulse needs 64-bit Windows."
}

# --- 1. Get the program -------------------------------------------------------
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("netpulse-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    if (-not $ExePath -and $PSScriptRoot) {
        $local = Join-Path $PSScriptRoot "netpulse-core.exe"
        if (Test-Path $local) { $ExePath = $local }
    }
    if ($ExePath) {
        $ExePath = (Resolve-Path $ExePath).Path
        Say "Using $ExePath"
        $source = $ExePath
        $extraSources = @{}
        foreach ($x in $Extras) {
            $p = Join-Path (Split-Path $ExePath) $x
            if (Test-Path $p) { $extraSources[$x] = $p }
        }
    } else {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        if ($Version -eq "latest") {
            $base = "https://github.com/$Repo/releases/latest/download"
        } else {
            $tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
            $base = "https://github.com/$Repo/releases/download/$tag"
        }
        Say "Downloading from github.com/$Repo ($Version)..."
        $source = Join-Path $tmp "netpulse-core.exe"
        $sums = Join-Path $tmp "SHA256SUMS.txt"
        Invoke-WebRequest -UseBasicParsing -Uri "$base/netpulse-core.exe" -OutFile $source
        Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS.txt" -OutFile $sums
        $pattern = "^\s*([0-9a-fA-F]{64})\s+\*?netpulse-core\.exe\s*$"
        $line = Get-Content $sums | Where-Object { $_ -match $pattern } | Select-Object -First 1
        if (-not $line -or $line -notmatch $pattern) { throw "SHA256SUMS.txt has no entry for netpulse-core.exe" }
        $expected = $Matches[1].ToLower()
        $actual = (Get-FileHash -Algorithm SHA256 $source).Hash.ToLower()
        if ($actual -ne $expected) { throw "Download is corrupted (checksum mismatch). Nothing was installed." }
        $extraSources = @{}
        foreach ($x in $Extras) {
            $xp = "^\s*([0-9a-fA-F]{64})\s+\*?" + [regex]::Escape($x) + "\s*$"
            $xl = Get-Content $sums | Where-Object { $_ -match $xp } | Select-Object -First 1
            if (-not $xl) { continue }   # older releases have no widget or dashboard
            $null = $xl -match $xp
            $want = $Matches[1].ToLower()
            $dst = Join-Path $tmp $x
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$x" -OutFile $dst
            if ((Get-FileHash -Algorithm SHA256 $dst).Hash.ToLower() -ne $want) { throw "$x download is corrupted (checksum mismatch). Nothing was installed." }
            $extraSources[$x] = $dst
        }
        Say "Checksum OK"
    }

    # --- 2. Copy it into place (stop the old copy first when upgrading) -------
    Stop-NetPulse
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
    if ($source -ne $Exe) { Copy-Item -Force $source $Exe }
    Unblock-File -Path $Exe -ErrorAction SilentlyContinue
    foreach ($x in $extraSources.Keys) {
        $dst = Join-Path $InstallDir $x
        if ($extraSources[$x] -ne $dst) { Copy-Item -Force $extraSources[$x] $dst }
        Unblock-File -Path $dst -ErrorAction SilentlyContinue
    }
    $ver = ((& $Exe --version) -replace "^netpulse-core\s*", "").Trim()
    Say "Installed version $ver to $InstallDir"

    $example = if ($PSScriptRoot) { Join-Path $PSScriptRoot "netpulse.conf.example" } else { "" }
    if ($example -and (Test-Path $example)) {
        Copy-Item -Force $example (Join-Path $InstallDir "netpulse.conf.example")
    }
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

# --- 3. Uninstaller -------------------------------------------------------------
$uninstallScript = @'
<#
.SYNOPSIS
  Remove NetPulse. Your history in %LOCALAPPDATA%\NetPulse is kept unless you pass -RemoveData.
#>
param([switch]$RemoveData)
$ErrorActionPreference = "Continue"
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\NetPulse"
$DataDir    = Join-Path $env:LOCALAPPDATA "NetPulse"
$Exe        = Join-Path $InstallDir "netpulse-core.exe"
Write-Host "Removing NetPulse..."
foreach ($n in "netpulse-widget", "netpulse-dashboard") {
    Get-Process -Name $n -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$InstallDir\*" } | Stop-Process -Force
}
if (Test-Path $Exe) { & $Exe stop *> $null }
$deadline = (Get-Date).AddSeconds(10)
while ((Get-Date) -lt $deadline -and (Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe })) {
    Start-Sleep -Milliseconds 300
}
Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | Stop-Process -Force
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "NetPulse" -ErrorAction SilentlyContinue
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "NetPulse Widget" -ErrorAction SilentlyContinue
Remove-Item -Path (Join-Path ([Environment]::GetFolderPath("Programs")) "NetPulse.lnk") -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\NetPulse" -Recurse -ErrorAction SilentlyContinue
Set-Location $env:TEMP
Remove-Item -Recurse -Force $InstallDir -ErrorAction SilentlyContinue
if ($RemoveData) {
    Remove-Item -Recurse -Force $DataDir -ErrorAction SilentlyContinue
    Write-Host "NetPulse and its history were removed."
} else {
    Write-Host "NetPulse was removed. Your history is still in $DataDir (delete that folder to remove it too)."
}
'@
Set-Content -Path $Uninstaller -Value $uninstallScript -Encoding ASCII

# --- 4. Start at sign-in and list in Settings > Apps ------------------------------
# Only create keys that are missing: New-Item -Force on an existing key wipes its values.
if (-not (Test-Path $RunKey)) { New-Item -Path $RunKey -Force | Out-Null }   # -Force: also create missing parent keys
Set-ItemProperty -Path $RunKey -Name $AppName -Value $StartCmd

if (-not (Test-Path $UninstKey)) { New-Item -Path $UninstKey -Force | Out-Null }
$sizeKb = [int][Math]::Ceiling((Get-Item $Exe).Length / 1KB)
$props = @{
    DisplayName     = "NetPulse"
    DisplayVersion  = $ver
    Publisher       = "NetPulse (open source)"
    DisplayIcon     = $Exe
    InstallLocation = $InstallDir
    URLInfoAbout    = "https://github.com/$Repo"
    UninstallString = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$Uninstaller`""
}
foreach ($k in $props.Keys) { Set-ItemProperty -Path $UninstKey -Name $k -Value $props[$k] }
Set-ItemProperty -Path $UninstKey -Name "NoModify" -Value 1 -Type DWord
Set-ItemProperty -Path $UninstKey -Name "NoRepair" -Value 1 -Type DWord
Set-ItemProperty -Path $UninstKey -Name "EstimatedSize" -Value $sizeKb -Type DWord
if (Test-Path $Widget) {
    Set-ItemProperty -Path $RunKey -Name $WidgetRunName -Value "`"$Widget`""
} else {
    Remove-ItemProperty -Path $RunKey -Name $WidgetRunName -ErrorAction SilentlyContinue
}
if (Test-Path $Dashboard) {
    $ws = New-Object -ComObject WScript.Shell
    $lnk = $ws.CreateShortcut($Shortcut)
    $lnk.TargetPath = $Dashboard
    $lnk.WorkingDirectory = $InstallDir
    $lnk.Description = "NetPulse internet connection history"
    $lnk.Save()
    Say "Added NetPulse to the Start menu"
}
Say "Set to start automatically when you sign in"

# --- 5. Start now -------------------------------------------------------------------
if (-not $NoStart) {
    Start-Process -FilePath $Conhost -ArgumentList "--headless", "`"$Exe`"", "run", "--quiet" -WindowStyle Hidden
    Start-Sleep -Seconds 2
    if (Get-Process -Name "netpulse-core" -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe }) {
        Say "NetPulse is running in the background"
    } else {
        Write-Warning "NetPulse did not stay running. See $DataDir\netpulse-core.log"
    }
    if (Test-Path $Widget) {
        Start-Process -FilePath $Widget
        Say "The NetPulse widget is in the bottom-left corner of your screen (right-click it to hide it)"
    }
}

Write-Host ""
Write-Host "Done. Open NetPulse from the Start menu, or click the corner widget, to see your history." -ForegroundColor Green
Write-Host "Useful commands:"
Write-Host "  & `"$Exe`" status    # outages and connection quality so far"
Write-Host "  & `"$Exe`" once      # check the connection right now"
Write-Host "  Uninstall: Settings > Apps > NetPulse, or run $Uninstaller"
Write-Host ""
