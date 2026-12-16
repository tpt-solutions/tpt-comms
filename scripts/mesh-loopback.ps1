# Adds or removes a mesh-range test address (default 100.64.0.1) on this PC's loopback adapter.
# The server only binds to 100.64.0.0/10, so a single PC needs this address to test the mesh bind.
# Needs an Administrator PowerShell. Usage:
#   .\scripts\mesh-loopback.ps1            add the address
#   .\scripts\mesh-loopback.ps1 -Remove    remove it again
# This is a local network change. Remove it when testing is done.
param(
    [string]$Address = '100.64.0.1',
    [switch]$Remove
)

$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this in an Administrator PowerShell (right-click, Run as administrator).'
}

$iface = 'Loopback Pseudo-Interface 1'
$addresses = netsh interface ipv4 show addresses name="$iface" | Out-String
$present = $addresses -match [regex]::Escape($Address)

if ($Remove) {
    if ($present) {
        netsh interface ipv4 delete address name="$iface" address=$Address | Out-Null
        Write-Host "Removed $Address from $iface."
    } else {
        Write-Host "$Address is not on $iface."
    }
} elseif ($present) {
    Write-Host "$Address is already on $iface."
} else {
    netsh interface ipv4 add address name="$iface" address=$Address mask=255.255.255.255 | Out-Null
    Write-Host "Added $Address to $iface."
}

netsh interface ipv4 show addresses name="$iface" | Select-String 'IP Address'
