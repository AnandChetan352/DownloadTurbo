# Requires elevation. Removes all DownloadTurbo machine-level leftovers.
$ErrorActionPreference = 'SilentlyContinue'

# 1. Kill any running processes
Get-Process downloadturbo, downloadturbo-host, turbo-dl-app, turbo-dl-host -ErrorAction SilentlyContinue |
    Stop-Process -Force
Start-Sleep -Seconds 1

# 2. Program Files install
Remove-Item -LiteralPath 'C:\Program Files\DownloadTurbo' -Recurse -Force

# 3. Per-machine uninstall registry entry (orphaned — msiexec reports 1605)
Remove-Item -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{BF6129CE-9BF8-4858-9314-73054AD84281}' -Recurse -Force
Remove-Item -LiteralPath 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{BF6129CE-9BF8-4858-9314-73054AD84281}' -Recurse -Force

# 4. Start Menu shortcuts
Get-ChildItem 'C:\ProgramData\Microsoft\Windows\Start Menu\Programs' -Recurse -Filter '*DownloadTurbo*' |
    Remove-Item -Force
Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Recurse -Filter '*DownloadTurbo*' |
    Remove-Item -Force

Write-Output 'machine cleanup done'
