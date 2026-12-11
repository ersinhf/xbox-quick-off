# Stops XboxQuickOff, builds the release binary, and restarts the tray app.
# Run in an elevated (Administrator) PowerShell window, or Exit XboxQuickOff from the tray first.

$ErrorActionPreference = "Continue"

# Stop scheduled task and running process cleanly
if (Get-ScheduledTask -TaskName "XboxQuickOff" -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName "XboxQuickOff" -ErrorAction SilentlyContinue
}
Stop-Process -Name XboxQuickOff, xbox-quick-off -Force -ErrorAction SilentlyContinue

# Wait up to 4 seconds for the process and file handle to release
for ($i = 0; $i -lt 20; $i++) {
    if (-not (Get-Process -Name XboxQuickOff -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}

if (Get-Process -Name XboxQuickOff -ErrorAction SilentlyContinue) {
    Write-Host "[ERROR] XboxQuickOff.exe is still running with Administrator privileges and could not be stopped." -ForegroundColor Red
    Write-Host "Fix: Right-click the Xbox Quick Off icon in the system tray -> Exit (or open PowerShell as Administrator), then re-run this script." -ForegroundColor Yellow
    exit 1
}

$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path
Push-Location $PSScriptRoot
try {
    cargo build --release --offline
    if ($LASTEXITCODE -ne 0) {
        Write-Host "[ERROR] cargo build failed with exit code $LASTEXITCODE" -ForegroundColor Red
        exit $LASTEXITCODE
    }
} finally {
    Pop-Location
}

$ExePath = Join-Path $PSScriptRoot "target\release\XboxQuickOff.exe"

if (Get-ScheduledTask -TaskName "XboxQuickOff" -ErrorAction SilentlyContinue) {
    Start-ScheduledTask -TaskName "XboxQuickOff"
} else {
    Start-Process $ExePath
}

Write-Host "[OK] XboxQuickOff rebuilt and restarted in the system tray." -ForegroundColor Green
