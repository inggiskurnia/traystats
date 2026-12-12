# Installs TrayStats for the current user and makes it start with Windows.
#   - copies dist\traystats.exe to %LOCALAPPDATA%\Programs\TrayStats
#   - adds HKCU\Software\Microsoft\Windows\CurrentVersion\Run\TrayStats
#   - starts the installed copy
# Run again after rebuilding to update. Uninstall: .\install.ps1 -Uninstall

param([switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\TrayStats'
$exe = Join-Path $dir 'traystats.exe'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

# Stop any running copy so the exe can be replaced (and only one instance runs).
Get-Process traystats -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500

if ($Uninstall) {
    Remove-ItemProperty -Path $run -Name 'TrayStats' -ErrorAction SilentlyContinue
    Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host 'TrayStats removed (settings in %APPDATA%\TrayStats were kept).'
    return
}

New-Item -ItemType Directory -Force -Path $dir | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'dist\traystats.exe') $exe -Force
Set-ItemProperty -Path $run -Name 'TrayStats' -Value "`"$exe`""
# Launch through Explorer, not as a child of this shell: a process started
# from a terminal inside another app (an IDE, Claude) belongs to that app's
# job and is closed when the app closes.
Start-Process explorer.exe -ArgumentList "`"$exe`""

Write-Host "Installed: $exe"
Write-Host "Startup entry: $((Get-ItemProperty -Path $run).TrayStats)"
