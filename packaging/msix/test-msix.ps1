<#
.SYNOPSIS
  CI check: build the MSIX with a test identity, sign it with a throwaway
  certificate, install it, and check that it starts, answers on the command
  line and uninstalls. Needs administrator rights (to trust the test
  certificate), as on GitHub's Windows runners.
#>
param([Parameter(Mandatory)] [string]$BinDir)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$name = "NetPulse.Test"
$subject = "CN=NetPulse Test"
$msix = Join-Path $root "dist\NetPulse-test-x64.msix"

& (Join-Path $PSScriptRoot "build-msix.ps1") -BinDir $BinDir -IdentityName $name -Publisher $subject `
    -PublisherDisplayName "NetPulse Test" -OutFile $msix

# Throwaway code signing certificate, trusted on this machine only.
$cert = New-SelfSignedCertificate -Type Custom -Subject $subject -KeyUsage DigitalSignature `
    -CertStoreLocation Cert:\CurrentUser\My -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
$cer = Join-Path ([IO.Path]::GetTempPath()) "netpulse-test.cer"
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
& $signtool.FullName sign /fd SHA256 /sha1 $cert.Thumbprint $msix
if ($LASTEXITCODE -ne 0) { throw "signtool failed" }

Add-AppxPackage -Path $msix
$pkg = Get-AppxPackage -Name $name
if (-not $pkg) { throw "package did not install" }
"Installed $($pkg.PackageFullName)"
try {
    $alias = Join-Path $env:LOCALAPPDATA "Microsoft\WindowsApps\netpulse-core.exe"
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Test-Path $alias) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    $v = & $alias --version
    if ($LASTEXITCODE -ne 0 -or $v -notmatch "^netpulse-core ") { throw "command line alias failed: $v" }
    "Alias OK: $v"

    function Wait-PackagedCore {
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-Date) -lt $deadline) {
            $p = Get-Process netpulse-core -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$($pkg.InstallLocation)*" }
            if ($p) { return $p }
            Start-Sleep -Milliseconds 500
        }
        throw "netpulse-core is not running from the package"
    }
    function Stop-Core {
        & $alias stop
        # A check already under way (pings to a silent router can take seconds) finishes first.
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-Process netpulse-core -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        if (Get-Process netpulse-core -ErrorAction SilentlyContinue) { throw "netpulse-core ignored stop" }
    }

    # The Store rejects hidden entries, so the package must show exactly one app.
    $apps = ([xml](Get-Content -Raw (Join-Path $pkg.InstallLocation "AppxManifest.xml"))).Package.Applications.Application
    if (@($apps).Count -ne 1) { throw "expected one Application in the manifest, found $(@($apps).Count)" }

    # 1. What the sign-in startup task runs: the silent copy, inside the package.
    Invoke-CommandInDesktopPackage -PackageFamilyName $pkg.PackageFamilyName -AppId "NetPulse" `
        -Command (Join-Path $pkg.InstallLocation "netpulse-startup.exe")
    $p = Wait-PackagedCore
    "Startup task program started monitoring: $($p.Path)"
    if (Get-Process netpulse-startup -ErrorAction SilentlyContinue) { Start-Sleep -Seconds 2 }
    if (Get-Process netpulse-startup -ErrorAction SilentlyContinue) { throw "netpulse-startup did not exit (did it show a window?)" }
    $w = Get-Process netpulse-widget -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$($pkg.InstallLocation)*" }
    if (-not $w) { throw "the startup task did not start the corner widget" }
    "Startup task started the corner widget"
    $w | Stop-Process
    Stop-Core
    & $alias status
    if ($LASTEXITCODE -ne 0) { throw "status failed" }

    # 2. The Start menu entry, started the way Windows does. It also opens the dashboard.
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
[ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IApplicationActivationManager {
    int ActivateApplication(string appUserModelId, string arguments, int options, out uint processId);
}
[ComImport, Guid("45BA127D-10A8-46EA-8AB7-56EA9078943C")]
public class ApplicationActivationManager { }
public static class Activator2 {
    public static uint Start(string aumid) {
        var m = (IApplicationActivationManager)new ApplicationActivationManager();
        uint pid; Marshal.ThrowExceptionForHR(m.ActivateApplication(aumid, null, 0, out pid)); return pid;
    }
}
"@
    $agentPid = [Activator2]::Start("$($pkg.PackageFamilyName)!NetPulse")
    "Started the Start menu entry (pid $agentPid)"
    $p = Wait-PackagedCore
    "Start menu entry started monitoring: $($p.Path)"
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Get-Process netpulse-dashboard -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    if (-not (Get-Process netpulse-dashboard -ErrorAction SilentlyContinue)) { throw "the Start menu entry did not open the dashboard" }
    "Start menu entry opened the dashboard"
    Get-Process netpulse-dashboard, netpulse-widget -ErrorAction SilentlyContinue | Stop-Process
    Stop-Core
} finally {
    Remove-AppxPackage -Package $pkg.PackageFullName
    Remove-Item -Path "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)", "Cert:\CurrentUser\My\$($cert.Thumbprint)" -ErrorAction SilentlyContinue
}
if (Get-AppxPackage -Name $name) { throw "package still installed after removal" }
"MSIX install / run / uninstall OK"
