# Builds Hotaru for Windows as a self-contained folder: hotaru.exe, the GStreamer DLLs it needs
# next to it, and only the GStreamer plugins we use in gstreamer-plugins\. Runs on a PC (or GitHub's
# build machine) with Rust, Visual Studio's C++ tools and GStreamer (MSVC, "devel") installed;
# the folder it makes runs without any of them.
#
#   cd native
#   powershell -ExecutionPolicy Bypass -File packaging\windows\bundle.ps1
#
# Result: native\dist\hotaru\  (the installer and the portable zip are made from it)

param(
    [string]$GstRoot = $env:GSTREAMER_1_0_ROOT_MSVC_X86_64,
    [string]$Out = "dist\hotaru",
    [switch]$NoBuild
)
$ErrorActionPreference = "Stop"

# Plugins we use (file names in GStreamer's lib\gstreamer-1.0). Required: the app doesn't work
# without them. GPU: encoders and capture for one kind of GPU each; shipped when the GStreamer
# installation has them.
$Required = @(
    # basics, and what decodebin needs to find decoders
    "coreelements", "app", "playback", "typefindfunctions", "autodetect", "volume", "level",
    "audioconvert", "audioresample", "audiotestsrc", "audiomixer", "videotestsrc", "videoconvertscale",
    # connections: WebRTC, ICE, encryption, chat channel, RTP
    "webrtc", "nice", "dtls", "srtp", "sctp", "rtp", "rtpmanager",
    # codecs: Opus, H.264 (parse, CPU encoder, CPU decoder), VP8 (what browsers send)
    "opus", "videoparsersbad", "x264", "libav", "vpx",
    # Windows: screen capture, D3D11 conversion and decoders, sound in and out
    "d3d11", "wasapi2"
)
$Gpu = @("nvcodec", "qsv", "amfcodec", "mediafoundation", "d3d12", "wasapi", "directsound",
    # not GPU, but just as optional: the microphone's noise suppression (settings menu)
    "webrtcdsp")

# tolerate stray quotes and a trailing backslash (easy to get with setx)
if ($GstRoot) { $GstRoot = $GstRoot.Trim().Trim('"').TrimEnd('\') }
if (-not $GstRoot -or -not (Test-Path -LiteralPath $GstRoot)) {
    throw "GStreamer not found: install it (MSVC x86_64, /TYPE=devel) or pass -GstRoot"
}
$GstRoot = (Resolve-Path $GstRoot).Path
$GstBin = Join-Path $GstRoot "bin"
$GstPlugins = Join-Path $GstRoot "lib\gstreamer-1.0"

# dumpbin (from Visual Studio's C++ tools) lists which DLLs a DLL needs
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$dumpbin = & $vswhere -latest -products * -find "VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" | Select-Object -First 1
if (-not $dumpbin) { throw "dumpbin.exe not found (Visual Studio C++ build tools)" }

if (-not $NoBuild) {
    cargo build --release --features packaged
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
$PluginsOut = Join-Path $Out "gstreamer-plugins"
New-Item -ItemType Directory -Force $PluginsOut | Out-Null
Copy-Item "target\release\hotaru.exe" $Out

$toScan = New-Object System.Collections.Generic.Queue[string]
$toScan.Enqueue((Join-Path $Out "hotaru.exe"))
foreach ($name in $Required + $Gpu) {
    $file = Join-Path $GstPlugins "gst$name.dll"
    if (Test-Path $file) {
        Copy-Item $file $PluginsOut
        $toScan.Enqueue((Join-Path $PluginsOut "gst$name.dll"))
    } elseif ($Required -contains $name) {
        throw "required plugin missing from GStreamer: gst$name.dll (in $GstPlugins)"
    } else {
        Write-Host "note: no gst$name.dll in this GStreamer, skipped"
    }
}

# Every DLL those need (and what those need, and so on) that comes with GStreamer goes next to
# hotaru.exe. Windows' own DLLs aren't in GStreamer's bin and stay where they are.
$copied = @{}
while ($toScan.Count -gt 0) {
    $file = $toScan.Dequeue()
    $deps = & $dumpbin /nologo /dependents $file | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[^\s\\:]+\.dll$' }  # bare DLL names, not the "Dump of file" header
    foreach ($dll in $deps) {
        $key = $dll.ToLowerInvariant()
        if ($copied.ContainsKey($key)) { continue }
        $src = Join-Path $GstBin $dll
        if (Test-Path $src) {
            Copy-Item $src $Out
            $copied[$key] = $true
            $toScan.Enqueue((Join-Path $Out $dll))
        }
    }
}

# Prove the folder works on its own: no installed GStreamer visible to it.
$savedPath = $env:PATH
$savedVars = @{}
foreach ($v in "GSTREAMER_1_0_ROOT_MSVC_X86_64", "GST_PLUGIN_PATH", "GST_PLUGIN_PATH_1_0", "GST_PLUGIN_SYSTEM_PATH", "GST_PLUGIN_SYSTEM_PATH_1_0") {
    $savedVars[$v] = [Environment]::GetEnvironmentVariable($v)
    [Environment]::SetEnvironmentVariable($v, $null)
}
$env:PATH = ($env:PATH -split ';' | Where-Object { $_ -and $_ -notmatch 'gstreamer' }) -join ';'
try {
    $log = Join-Path $env:TEMP "hotaru-selftest.txt"
    $p = Start-Process -FilePath (Join-Path $Out "hotaru.exe") -ArgumentList "selftest" -Wait -PassThru -NoNewWindow `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    $p.WaitForExit()
    Get-Content $log, "$log.err"
    if ($p.ExitCode -ne 0) { throw "selftest failed: the folder is missing something (see above)" }
} finally {
    $env:PATH = $savedPath
    foreach ($v in $savedVars.Keys) { [Environment]::SetEnvironmentVariable($v, $savedVars[$v]) }
}

$size = (Get-ChildItem -Recurse $Out | Measure-Object -Sum Length).Sum / 1MB
Write-Host ("done: {0}  ({1} DLLs, {2} plugins, {3:N0} MB)" -f $Out, $copied.Count, (Get-ChildItem $PluginsOut).Count, $size)
