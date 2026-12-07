#requires -Version 5.1
<#
.SYNOPSIS
  Builds the portable Windows zip of NewModem V5.

.DESCRIPTION
  Release-builds the GUI (cargo tauri build --no-bundle, so the frontend is
  embedded) and the CLI, then stages in dist\portable\ a folder holding:
    - v5-modem-gui.exe       GUI (entry point)
    - v5-modem.exe           command-line modem
    - rtlsdr.dll             RTL-SDR runtime library
    - portable.txt           portable-mode marker
    - README-portable.txt    user notice

  The portable.txt marker makes settings::portable_root() keep all state
  (settings, received files, journals, overlays) under <exe_dir>\data\.

  The collector HMAC secret is embedded at build time (secret.txt), so the
  zip shares it with the collector server.

.PARAMETER Version
  Zip name suffix. Default: the version in apps\gui\src-tauri\tauri.conf.json.

.PARAMETER SkipBuild
  Reuse the binaries already in target\release.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

$RepoRoot  = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$GuiDir    = Join-Path $RepoRoot 'apps\gui\src-tauri'
$TargetDir = Join-Path $RepoRoot 'target\release'
$DistRoot  = Join-Path $RepoRoot 'dist\portable'

if (-not $Version) {
    $Conf = Get-Content (Join-Path $GuiDir 'tauri.conf.json') -Raw | ConvertFrom-Json
    $Version = $Conf.version
}

$StageName = "newmodem-v5-portable-$Version"
$StageDir  = Join-Path $DistRoot $StageName
$ZipPath   = Join-Path $DistRoot "$StageName.zip"

Write-Host "[portable] version = $Version"
Write-Host "[portable] staging = $StageDir"

if (-not (Test-Path (Join-Path $GuiDir 'secret.txt'))) {
    throw "apps\gui\src-tauri\secret.txt missing (collector HMAC secret)"
}

if (-not $SkipBuild) {
    Push-Location $GuiDir
    try {
        Write-Host "[portable] cargo tauri build --no-bundle"
        & cargo tauri build --no-bundle
        if ($LASTEXITCODE -ne 0) { throw "GUI build failed" }
    } finally { Pop-Location }
    Push-Location $RepoRoot
    try {
        Write-Host "[portable] cargo build --release -p v5-cli"
        & cargo build --release -p v5-cli
        if ($LASTEXITCODE -ne 0) { throw "CLI build failed" }
    } finally { Pop-Location }
}

$GuiExe = Join-Path $TargetDir 'v5-modem-gui.exe'
$CliExe = Join-Path $TargetDir 'v5-modem.exe'
$RtlDll = Join-Path $GuiDir 'rtlsdr.dll'
$Readme = Join-Path $RepoRoot 'apps\gui\portable\README-portable.txt'
foreach ($p in @($GuiExe, $CliExe, $RtlDll, $Readme)) {
    if (-not (Test-Path $p)) { throw "Missing: $p" }
}

if (Test-Path $StageDir) { Remove-Item $StageDir -Recurse -Force }
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

Copy-Item $GuiExe $StageDir
Copy-Item $CliExe $StageDir
Copy-Item $RtlDll $StageDir
Copy-Item $Readme $StageDir
# Presence is what matters; the content is ignored.
Set-Content -Path (Join-Path $StageDir 'portable.txt') -Value '' -Encoding ascii -NoNewline

if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }
# The zip holds the folder itself, so unzipping gives one directory.
Compress-Archive -Path $StageDir -DestinationPath $ZipPath -CompressionLevel Optimal

$Size = [math]::Round((Get-Item $ZipPath).Length / 1MB, 2)
Write-Host "[portable] OK: $ZipPath ($Size MB)"
