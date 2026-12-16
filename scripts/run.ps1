# Starts tpt-comms for local use: builds the server, runs `doctor`, optionally seeds an admin, then serves.
#
# Examples:
#   .\scripts\run.ps1 -Bind 100.64.0.1:8080 -Seed you@example.com
#   .\scripts\run.ps1 -Bind 100.64.0.1:8080 -DevLogin      # dev sign-in by email, for testing only
#
# -Bind must be a tpt-mesh address (100.64.0.0/10). The server refuses anything else by design.
param(
    [string]$Bind = '100.64.0.1:8080',
    [string]$Db = 'data/comms.sqlite3',
    [string]$Seed,
    [switch]$DevLogin
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$env:TPT_COMMS_BIND = $Bind
$env:TPT_COMMS_DB = $Db
if ($DevLogin) { $env:TPT_COMMS_DEV_LOGIN = '1' } else { Remove-Item Env:TPT_COMMS_DEV_LOGIN -ErrorAction SilentlyContinue }

cargo build
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
$exe = Join-Path $root 'target\debug\tpt-comms-server.exe'

if ($Seed) {
    & $exe seed $Seed
    if ($LASTEXITCODE -ne 0) { throw 'seed failed' }
}

& $exe doctor
if ($LASTEXITCODE -ne 0) { throw 'doctor found a failure; fix it above, then run again' }

& $exe
