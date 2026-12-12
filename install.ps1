# Installs TrayStats for the current user and makes it start with Windows.
#   - copies dist\traystats.exe to %LOCALAPPDATA%\Programs\TrayStats
#   - adds a "TrayStats" scheduled task that starts it when you sign in
#     (a sign-in task starts right away; programs in the registry Run key are
#     held back by Windows and can take a minute to appear)
#   - starts the installed copy
# Run again after rebuilding to update. Uninstall: .\install.ps1 -Uninstall

param([switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\TrayStats'
$exe = Join-Path $dir 'traystats.exe'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$user = "$env:USERDOMAIN\$env:USERNAME"

# Stop any running copy so the exe can be replaced (and only one instance runs).
Get-Process traystats -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500

# Older versions started from the Run key; the task replaces it.
Remove-ItemProperty -Path $run -Name 'TrayStats' -ErrorAction SilentlyContinue

if ($Uninstall) {
    Unregister-ScheduledTask -TaskName 'TrayStats' -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host 'TrayStats removed (settings in %APPDATA%\TrayStats were kept).'
    return
}

New-Item -ItemType Directory -Force -Path $dir | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'dist\traystats.exe') $exe -Force

# Same task the app's "Start with Windows" menu item creates: at sign-in, as
# you, normal priority, also on battery, no time limit.
$task = New-ScheduledTask `
    -Action (New-ScheduledTaskAction -Execute $exe) `
    -Trigger (New-ScheduledTaskTrigger -AtLogOn -User $user) `
    -Principal (New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited) `
    -Settings (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -Priority 5 -MultipleInstances IgnoreNew) `
    -Description 'Starts TrayStats when you sign in.'
Register-ScheduledTask -TaskName 'TrayStats' -InputObject $task -Force | Out-Null

# Launch through Explorer, not as a child of this shell: a process started
# from a terminal inside another app (an IDE, Claude) belongs to that app's
# job and is closed when the app closes.
Start-Process explorer.exe -ArgumentList "`"$exe`""

Write-Host "Installed: $exe"
Write-Host "Starts at sign-in via scheduled task: $((Get-ScheduledTask -TaskName 'TrayStats').TaskName)"
