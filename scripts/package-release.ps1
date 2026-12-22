<#
.SYNOPSIS
  Build the release files in dist\: the exes, the zip and SHA256SUMS.txt.
  Used by the release workflow, and by CI so packaging is tested on every PR.
#>
param(
    [Parameter(Mandatory)] [string]$Tag,
    [string]$BinDir = "core\target\release"
)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $root
try {
    Remove-Item -Recurse -Force dist\release, dist\stage -ErrorAction SilentlyContinue
    $out = New-Item -ItemType Directory -Force dist\release
    $stage = New-Item -ItemType Directory -Force dist\stage
    $exes = @("netpulse-core.exe", "netpulse-widget.exe", "netpulse-dashboard.exe") | ForEach-Object { Join-Path $BinDir $_ }
    $docs = @("scripts\install.ps1", "scripts\install.cmd", "netpulse.conf.example", "LICENSE", "README.md")
    foreach ($f in $exes) { Copy-Item $f $out }
    foreach ($f in ($exes + $docs)) { Copy-Item $f $stage }
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath (Join-Path $out "NetPulse-$Tag-windows-x64.zip")
    $lines = Get-ChildItem $out | Sort-Object Name | ForEach-Object {
        "{0}  {1}" -f (Get-FileHash -Algorithm SHA256 $_.FullName).Hash.ToLower(), $_.Name
    }
    [IO.File]::WriteAllText((Join-Path $out "SHA256SUMS.txt"), ($lines -join "`n") + "`n")
    Get-Content (Join-Path $out "SHA256SUMS.txt")
    if (@($lines).Count -ne 4) { throw "expected 4 release files, got $(@($lines).Count)" }
} finally {
    Pop-Location
}
