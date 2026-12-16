# Full release gate for tpt-comms: web client, server tests, release build, licence and advisory audit.
# Usage (from anywhere):  powershell -ExecutionPolicy Bypass -File scripts\check.ps1
# Use -SkipDeny when offline (cargo deny needs the advisory database).
param([switch]$SkipDeny)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Invoke-Step([string]$Title, [scriptblock]$Command) {
    Write-Host "==> $Title" -ForegroundColor Cyan
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$Title failed (exit $LASTEXITCODE)" }
}

# Trunk only accepts true/false for NO_COLOR, so a shell that sets NO_COLOR=1 breaks it.
# Clear it for the Trunk call only, and put it back afterwards.
$savedNoColor = $env:NO_COLOR
Push-Location (Join-Path $root 'web')
try {
    $env:NO_COLOR = $null
    Invoke-Step 'Web client: trunk build --release' { trunk build --release }
} finally {
    $env:NO_COLOR = $savedNoColor
    Pop-Location
}

Invoke-Step 'Server: cargo test' { cargo test }
Invoke-Step 'Server: cargo build --release' { cargo build --release }

if (-not $SkipDeny) {
    Invoke-Step 'Audit: cargo deny check (server)' { cargo deny check }
    Invoke-Step 'Audit: licences (web client)' { cargo deny --manifest-path web/Cargo.toml --config deny.toml check licenses }
}

Write-Host 'All checks passed.' -ForegroundColor Green
