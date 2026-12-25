#requires -Version 7
<#
.SYNOPSIS
  Shows Rust Box with two simulated devices inside ./sandbox/demo, without
  installing anything. Close it with Ctrl+C.
.EXAMPLE
  ./demo.ps1
  ./demo.ps1 -Port 8090 -NoBrowser
#>
[CmdletBinding()]
param([int]$Port = 8080, [switch]$NoBrowser)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/scripts/devices.ps1"
$box = Join-Path $PSScriptRoot 'sandbox/demo'
$exe = Join-Path $PSScriptRoot 'target/release/RustBox.exe'
$devices = @()

Write-Host 'Building...'
Push-Location $PSScriptRoot
try {
    cargo build --release -p rust-box
    if ($LASTEXITCODE) { throw "Couldn't build." }
} finally { Pop-Location }

try {
    $desktop = Start-Device $exe $box desktop $Port
    $devices += $desktop
    $laptop = Start-Device $exe $box laptop ($Port + 1)
    $devices += $laptop
    if (-not (Invoke-Panel $desktop state).role) {
        Invoke-Panel $desktop setup @{ role = 'host'; dir = "$box\Desktop folder"; name = 'Home PC' } | Out-Null
    }
    if (-not (Invoke-Panel $laptop state).role) {
        Invoke-Panel $laptop setup @{ role = 'member'; dir = "$box\Laptop folder"; name = 'Laptop'; code = (New-LinkCode $desktop) } | Out-Null
    }

    Write-Host "`nHome PC panel:   $($desktop.Url)"
    Write-Host "Laptop panel:    $($laptop.Url)"
    Write-Host "Folders:         $box\Desktop folder"
    Write-Host "                  $box\Laptop folder"
    Write-Host "`nPut a file in one folder and it shows up in the other. Ctrl+C to close."
    foreach ($e in $devices) {
        $entry = (Invoke-Panel $e code @{}).url # works only once
        if ($NoBrowser) { Write-Host "Entry for $($e.Name): $entry" } else { Start-Process $entry }
    }
    while (-not ($devices.Process | Where-Object HasExited)) { Start-Sleep 1 }
    Write-Warning "A device closed. Details in $box\config-*\logs"
} finally {
    $devices | ForEach-Object { Stop-Device $_ }
}
