# Writes one dated backup of the tpt-comms database into -Dir and keeps the newest -Keep copies.
# Output is appended to <Dir>\backup.log. Used by the scheduled task (schedule-backup.ps1), or run by hand.
#
#   .\scripts\backup-now.ps1 -Dir D:\backups\tpt-comms
param(
    [Parameter(Mandatory)][string]$Dir,
    [int]$Keep = 14,
    [string]$DbPath = 'data/comms.sqlite3',
    [string]$Exe
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'target\release\tpt-comms-server.exe' }
if (-not (Test-Path $Exe)) { throw "server not found at $Exe (run: cargo build --release)" }

New-Item -ItemType Directory -Force -Path $Dir | Out-Null
$env:TPT_COMMS_DB = $DbPath
$env:TPT_COMMS_BACKUP_KEEP = "$Keep"
$log = Join-Path $Dir 'backup.log'
# Log lines are written as UTF-8 so the file reads the same in any editor.
"$(Get-Date -Format s) backup starting (keep $Keep)" | Out-File -FilePath $log -Append -Encoding utf8
$output = & $Exe backup-to $Dir 2>&1
$output | ForEach-Object { "$_" } | Out-File -FilePath $log -Append -Encoding utf8
$code = $LASTEXITCODE
"$(Get-Date -Format s) exit $code" | Out-File -FilePath $log -Append -Encoding utf8
exit $code
