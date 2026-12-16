# Registers a daily Windows scheduled task that runs backup-now.ps1.
# Run once, from a normal PowerShell window:
#   .\scripts\schedule-backup.ps1 -Dir D:\backups\tpt-comms -Time 02:00 -Keep 14
# Remove it later with:
#   Unregister-ScheduledTask -TaskName 'tpt-comms backup' -Confirm:$false
param(
    [Parameter(Mandatory)][string]$Dir,
    [string]$Time = '02:00',
    [int]$Keep = 14,
    [string]$DbPath = 'data/comms.sqlite3'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$script = Join-Path $root 'scripts\backup-now.ps1'
$dbFull = if ([System.IO.Path]::IsPathRooted($DbPath)) { $DbPath } else { Join-Path $root $DbPath }

$argument = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$script`" -Dir `"$Dir`" -Keep $Keep -DbPath `"$dbFull`""
$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $argument -WorkingDirectory $root
$trigger = New-ScheduledTaskTrigger -Daily -At $Time
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 30)
Register-ScheduledTask -TaskName 'tpt-comms backup' -Action $action -Trigger $trigger -Settings $settings `
    -Description "Daily backup of the tpt-comms database to $Dir" -Force | Out-Null
"Scheduled 'tpt-comms backup' daily at $Time, keeping the newest $Keep copies in $Dir."
