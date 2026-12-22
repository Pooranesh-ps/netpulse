<#
.SYNOPSIS
  Build the NetPulse MSIX package for the Microsoft Store.

.DESCRIPTION
  Fills in AppxManifest.template.xml and packs netpulse-core.exe,
  netpulse-agent.exe, netpulse-widget.exe, netpulse-dashboard.exe and the logos with makeappx.exe (Windows SDK).

  The package is NOT signed: the Microsoft Store signs it after certification,
  for free. For a local test install, sign it yourself (see packaging/msix/README.md).

  IdentityName, Publisher and PublisherDisplayName must be copied exactly from
  Partner Center > your app > Product identity, and DisplayName must be one of
  the app's reserved names, or the Store rejects the upload.

.EXAMPLE
  .\packaging\msix\build-msix.ps1 -BinDir core\target\release `
      -IdentityName "12345Example.NetPulse" -Publisher "CN=ABCD-1234" -PublisherDisplayName "Example"
#>
param(
    [Parameter(Mandatory)] [string]$BinDir,
    [Parameter(Mandatory)] [string]$IdentityName,
    [Parameter(Mandatory)] [string]$Publisher,
    [Parameter(Mandatory)] [string]$PublisherDisplayName,
    # Must be one of the app names reserved in Partner Center (App name reservations).
    [string]$DisplayName = "NetPulse",
    [string]$Version = "",
    [string]$OutFile = ""
)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..")

if (-not $Version) {
    $m = Select-String -Path (Join-Path $root "core\Cargo.toml") -Pattern '^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"' | Select-Object -First 1
    if (-not $m) { throw "No x.y.z version in core\Cargo.toml" }
    $g = $m.Matches[0].Groups
    $Version = "$($g[1].Value).$($g[2].Value).$($g[3].Value).0"   # the Store requires the last number to be 0
}
if ($Version -notmatch '^\d+\.\d+\.\d+\.0$') { throw "Version must look like 1.2.3.0, got $Version" }
if (-not $OutFile) { $OutFile = Join-Path $root "dist\NetPulse-$Version-x64.msix" }

$makeappx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $makeappx) { throw "makeappx.exe not found. Install the Windows 10/11 SDK." }

function Escape-Xml([string]$s) { [Security.SecurityElement]::Escape($s) }

$stage = Join-Path ([IO.Path]::GetTempPath()) ("netpulse-msix-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    foreach ($exe in "netpulse-core.exe", "netpulse-agent.exe", "netpulse-widget.exe", "netpulse-dashboard.exe") {
        $src = Join-Path $BinDir $exe
        if (-not (Test-Path $src)) { throw "$src not found. Run: cargo build --release" }
        Copy-Item $src $stage
    }
    # The startup task runs this copy; netpulse-agent starts silently when named *-startup.exe.
    Copy-Item (Join-Path $stage "netpulse-agent.exe") (Join-Path $stage "netpulse-startup.exe")
    Copy-Item -Recurse (Join-Path $PSScriptRoot "Assets") $stage
    Copy-Item (Join-Path $root "LICENSE") $stage
    Copy-Item (Join-Path $root "netpulse.conf.example") $stage

    $manifest = Get-Content -Raw (Join-Path $PSScriptRoot "AppxManifest.template.xml")
    $manifest = $manifest.Replace("{{IDENTITY_NAME}}", (Escape-Xml $IdentityName)).
                          Replace("{{PUBLISHER}}", (Escape-Xml $Publisher)).
                          Replace("{{PUBLISHER_DISPLAY_NAME}}", (Escape-Xml $PublisherDisplayName)).
                          Replace("{{DISPLAY_NAME}}", (Escape-Xml $DisplayName)).
                          Replace("{{VERSION}}", $Version)
    if ($manifest -match '\{\{') { throw "Unfilled value left in the manifest" }
    [xml]$manifest | Out-Null   # must be well-formed
    [IO.File]::WriteAllText((Join-Path $stage "AppxManifest.xml"), $manifest, (New-Object Text.UTF8Encoding $false))

    New-Item -ItemType Directory -Force -Path (Split-Path $OutFile) | Out-Null
    & $makeappx.FullName pack /o /h SHA256 /d $stage /p $OutFile
    if ($LASTEXITCODE -ne 0) { throw "makeappx failed" }
    Write-Host "Built $OutFile (version $Version)"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
