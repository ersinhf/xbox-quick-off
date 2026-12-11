# Run in an elevated (Administrator) PowerShell window.
$TaskName = "XboxQuickOff"
Stop-Process -Name xbox-quick-off, XboxQuickOff -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
$ShortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Xbox Quick Off.lnk"
Remove-Item $ShortcutPath -Force -ErrorAction SilentlyContinue
Write-Host "[OK] '$TaskName' stopped and removed from startup and Windows Search."
