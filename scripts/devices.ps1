#requires -Version 7
# Functions shared by demo.ps1 and e2e.ps1: each "device" is the real program with
# its own configuration folder, driven through its panel. Nothing leaves 127.0.0.1.

function Start-Device([string]$Exe, [string]$Box, [string]$Name, [int]$Port) {
    $config = "$Box/config-$Name"
    New-Item -ItemType Directory -Force $config | Out-Null
    Remove-Item "$config/panel.json" -ErrorAction SilentlyContinue
    $p = Start-Process $Exe -PassThru -WindowStyle Hidden -ArgumentList @(
        '-home', "`"$config`"", '-panel', "127.0.0.1:$Port", '-lan', '127.0.0.1', '-background', '-no-tray')
    foreach ($i in 1..100) {
        if ($p.HasExited) { throw "$Name didn't start. Details in $config/logs" }
        if (Test-Path "$config/panel.json") {
            $panel = Get-Content -Raw "$config/panel.json" | ConvertFrom-Json
            $d = [pscustomobject]@{ Name = $Name; Process = $p; Url = "http://$($panel.addr)"; Key = $panel.key; Config = $config }
            try { Invoke-Panel $d state | Out-Null; return $d } catch { }
        }
        Start-Sleep -Milliseconds 100
    }
    throw "$Name didn't respond. Details in $config/logs"
}

# Invoke-Panel does the same as a click in the panel: GET without a body, POST with one.
function Invoke-Panel($Device, [string]$Route, $Body = $null) {
    $h = @{ 'X-Rustbox-Panel' = $Device.Key }
    if ($null -eq $Body) { return Invoke-RestMethod "$($Device.Url)/api/$Route" -Headers $h -TimeoutSec 30 }
    Invoke-RestMethod "$($Device.Url)/api/$Route" -Method Post -Headers $h -Body ($Body | ConvertTo-Json) -TimeoutSec 60
}

function New-LinkCode($Device) {
    Invoke-Panel $Device settings @{ lan = $true } | Out-Null
    foreach ($i in 1..50) {
        try { return (Invoke-Panel $Device invite @{}).code } catch { Start-Sleep -Milliseconds 200 }
    }
    throw "Couldn't create the link code."
}

function Stop-Device($Device) {
    if ($Device.Process.HasExited) { return }
    try { Invoke-Panel $Device quit @{} | Out-Null } catch { }
    if (-not $Device.Process.WaitForExit(10000)) { Stop-Process $Device.Process -Force }
}
