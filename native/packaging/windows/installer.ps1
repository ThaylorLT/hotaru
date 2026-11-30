# Builds Telinha's Windows installer: bundle.ps1's folder, packed by Inno Setup.
#
#   cd native
#   powershell -ExecutionPolicy Bypass -File packaging\windows\installer.ps1
#
# Needs what bundle.ps1 needs, plus Inno Setup 6 (winget install JRSoftware.InnoSetup).
# Result: native\dist\telinha-setup-<version>.exe  (version: Cargo.toml's)

param(
    [switch]$NoBundle  # use the dist\telinha folder as it is
)
$ErrorActionPreference = "Stop"
Set-Location (Resolve-Path "$PSScriptRoot\..\..")  # native\

if (-not $NoBundle) {
    & "$PSScriptRoot\bundle.ps1"
}
if (-not (Test-Path "dist\telinha\telinha.exe")) { throw "dist\telinha is missing: run without -NoBundle" }

$version = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source }
if (-not $iscc) { throw "Inno Setup not found (winget install JRSoftware.InnoSetup)" }

$source = (Resolve-Path "dist\telinha").Path
$out = (Resolve-Path "dist").Path
& $iscc /Qp "/DAppVersion=$version" "/DSourceDir=$source" "/O$out" "$PSScriptRoot\telinha.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed (see above)" }

$setup = Join-Path $out "telinha-setup-$version.exe"
Write-Host ("done: {0}  ({1:N0} MB)" -f $setup, ((Get-Item $setup).Length / 1MB))
