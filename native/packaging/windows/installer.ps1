# Builds Hotaru's Windows installer: bundle.ps1's folder, packed by Inno Setup.
#
#   cd native
#   powershell -ExecutionPolicy Bypass -File packaging\windows\installer.ps1
#
# Needs what bundle.ps1 needs, plus Inno Setup 6 (winget install JRSoftware.InnoSetup).
# Result: native\dist\hotaru-setup-<version>.exe and native\dist\hotaru-portable-<version>.zip
# (version: Cargo.toml's)

param(
    [switch]$NoBundle  # use the dist\hotaru folder as it is
)
$ErrorActionPreference = "Stop"
Set-Location (Resolve-Path "$PSScriptRoot\..\..")  # native\

if (-not $NoBundle) {
    & "$PSScriptRoot\bundle.ps1"
}
if (-not (Test-Path "dist\hotaru\hotaru.exe")) { throw "dist\hotaru is missing: run without -NoBundle" }

$version = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source }
if (-not $iscc) { throw "Inno Setup not found (winget install JRSoftware.InnoSetup)" }

$source = (Resolve-Path "dist\hotaru").Path
$out = (Resolve-Path "dist").Path
& $iscc /Qp "/DAppVersion=$version" "/DSourceDir=$source" "/O$out" "$PSScriptRoot\hotaru.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed (see above)" }

$setup = Join-Path $out "hotaru-setup-$version.exe"
Write-Host ("done: {0}  ({1:N0} MB)" -f $setup, ((Get-Item $setup).Length / 1MB))

# the portable zip: the same folder plus the marker that keeps settings next to the exe
$staging = Join-Path $out "portable\hotaru"
if (Test-Path (Join-Path $out "portable")) { Remove-Item -Recurse -Force (Join-Path $out "portable") }
New-Item -ItemType Directory -Force $staging | Out-Null
Copy-Item -Recurse "$source\*" $staging
Set-Content -Path (Join-Path $staging "portable.txt") -Encoding ASCII `
    -Value "This copy of hotaru is portable: it keeps its settings in this folder."
$zip = Join-Path $out "hotaru-portable-$version.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $staging -DestinationPath $zip
Remove-Item -Recurse -Force (Join-Path $out "portable")
Write-Host ("done: {0}  ({1:N0} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))
