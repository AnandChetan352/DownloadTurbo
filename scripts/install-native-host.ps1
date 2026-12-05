# install-native-host.ps1 — registers the turbo-dl native messaging host
# with Chromium browsers (Chrome, Edge, Brave, Opera, Vivaldi) on Windows.
#
# Usage:
#   .\install-native-host.ps1 -HostExe "D:\turbo-dl\target\release\turbo-dl-host.exe" [-ExtensionId "abcd..."]
#
# -ExtensionId: the ID Chrome shows for the unpacked extension
# (chrome://extensions -> "ID: ..."). If omitted, the manifest is written
# without allowed_origins and connectNative may be rejected — re-run with
# the ID once you know it.

param(
    [Parameter(Mandatory=$true)][string]$HostExe,
    [string]$ExtensionId = ""
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $HostExe)) { throw "Host executable not found: $HostExe" }
$HostExe = (Resolve-Path $HostExe).Path

$manifestDir = Join-Path $env:LOCALAPPDATA "turbo-dl\NativeMessagingHosts"
New-Item -ItemType Directory -Force -Path $manifestDir | Out-Null
$manifestPath = Join-Path $manifestDir "com.turbodl.host.json"

$allowed = @()
if ($ExtensionId) { $allowed = @("chrome-extension://$ExtensionId/") }

$manifest = @{
    name            = "com.turbodl.host"
    description     = "turbo-dl download accelerator helper"
    path            = $HostExe
    type            = "stdio"
    allowed_origins = $allowed
} | ConvertTo-Json

Set-Content -Path $manifestPath -Value $manifest -Encoding UTF8
Write-Host "Wrote manifest: $manifestPath"

# Registry keys per Chromium browser (HKCU — no admin needed).
$browsers = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.turbodl.host",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.turbodl.host",
    "HKCU:\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.turbodl.host",
    "HKCU:\Software\Opera Software\Opera Stable\NativeMessagingHosts\com.turbodl.host"
)

foreach ($key in $browsers) {
    New-Item -Path $key -Force | Out-Null
    Set-ItemProperty -Path $key -Name "(Default)" -Value $manifestPath
    Write-Host "Registered: $key"
}

# Firefox uses a manifest file instead of the registry.
$ffDir = Join-Path $env:APPDATA "Mozilla\NativeMessagingHosts"
if (Test-Path (Join-Path $env:APPDATA "Mozilla")) {
    New-Item -ItemType Directory -Force -Path $ffDir | Out-Null
    $ffManifest = @{
        name            = "com.turbodl.host"
        description     = "turbo-dl download accelerator helper"
        path            = $HostExe
        type            = "stdio"
        allowed_extensions = @("turbo-dl@turbo-dl.local")
    } | ConvertTo-Json
    Set-Content -Path (Join-Path $ffDir "com.turbodl.host.json") -Value $ffManifest -Encoding UTF8
    Write-Host "Wrote Firefox manifest: $ffDir\com.turbodl.host.json"
}

Write-Host ""
Write-Host "Next steps:"
Write-Host "  1. Build the host:  cargo build --release -p turbo-dl-host"
Write-Host "  2. Load the extension: chrome://extensions -> Developer mode -> Load unpacked -> D:\turbo-dl\extension"
Write-Host "  3. Copy the extension ID and re-run this script with -ExtensionId <id>"
Write-Host "  4. Keep the turbo-dl app running — it hosts the download queue on 127.0.0.1:47831"
