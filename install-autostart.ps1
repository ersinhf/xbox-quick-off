# Run in an elevated (Administrator) PowerShell window.
# Installs XboxQuickOff to Windows autostart (no UAC at logon), creates the Start Menu / Windows Search shortcut, and launches it in the system tray.

$ErrorActionPreference = "Stop"

$ExePath = Join-Path $PSScriptRoot "target\release\XboxQuickOff.exe"
$IcoPath = Join-Path $PSScriptRoot "target\release\XboxQuickOff.ico"
if (-not (Test-Path $ExePath)) {
    Write-Error "Build the project first: cargo build --release ($ExePath not found)"
    exit 1
}

$TaskName = "XboxQuickOff"
$Action = New-ScheduledTaskAction -Execute $ExePath
$Trigger = New-ScheduledTaskTrigger -AtLogOn
$Principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest
$Settings = New-ScheduledTaskSettingsSet `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1)

Stop-Process -Name xbox-quick-off, XboxQuickOff -ErrorAction SilentlyContinue

Register-ScheduledTask `
    -TaskName $TaskName `
    -Action $Action `
    -Trigger $Trigger `
    -Principal $Principal `
    -Settings $Settings `
    -Force | Out-Null

& $ExePath --write-ico $IcoPath
Start-ScheduledTask -TaskName $TaskName

$StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$ShortcutPath = Join-Path $StartMenuDir "Xbox Quick Off.lnk"
$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut($ShortcutPath)
$Shortcut.TargetPath = $ExePath
$Shortcut.Arguments = "--show"
$Shortcut.WorkingDirectory = Split-Path $ExePath
$Shortcut.Description = "Quickly power off a Bluetooth Xbox Wireless Controller"
$Shortcut.IconLocation = "$IcoPath,0"
$Shortcut.Save()

Write-Host "[OK] '$TaskName' installed, launched in the system tray, and added to Windows Search."
