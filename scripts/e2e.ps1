#requires -Version 7
<#
.SYNOPSIS
  End-to-end test with the real program: link, create, change, delete, large
  file, sudden kill, conflict and idle. It only uses ./sandbox/e2e.
#>
[CmdletBinding()]
param([string]$Exe, [int]$Port = 8190)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/devices.ps1"
$root = Split-Path $PSScriptRoot
$box = Join-Path $root "sandbox/e2e/$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Force $box | Out-Null
if ($Exe) { $Exe = (Resolve-Path $Exe).Path } else {
    Push-Location $root
    try { cargo build --release -p rust-box; if ($LASTEXITCODE) { throw "doesn't compile" } } finally { Pop-Location }
    $Exe = "$root/target/release/RustBox.exe"
}
$a = "$box\One"; $b = "$box\Two"
$pc1 = $pc2 = $null

function Wait-For([string]$What, [scriptblock]$Test, [int]$Seconds = 30) {
    $end = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $end) {
        try { if (& $Test) { Write-Host "  ok  $What"; return } } catch { }
        Start-Sleep -Milliseconds 150
    }
    throw "FAILED: $What"
}
function Read-Text([string]$Path) { [IO.File]::ReadAllText($Path) }
function Write-Text([string]$Path, [string]$Text) {
    New-Item -ItemType Directory -Force (Split-Path $Path) | Out-Null
    [IO.File]::WriteAllText($Path, $Text)
}

try {
    $pc1 = Start-Device $Exe $box one $Port
    $pc2 = Start-Device $Exe $box two ($Port + 1)
    Invoke-Panel $pc1 setup @{ role = 'host'; dir = $a; name = 'pc1' } | Out-Null
    Invoke-Panel $pc2 setup @{ role = 'member'; dir = $b; name = 'pc2'; code = (New-LinkCode $pc1) } | Out-Null
    Wait-For 'link: both show as connected' { @((Invoke-Panel $pc1 state).server.devices | Where-Object isConnected).Count -eq 2 }
    Wait-For 'no data without the panel key' { (Invoke-WebRequest "$($pc1.Url)/api/state" -SkipHttpErrorCheck).StatusCode -eq 401 }

    Write-Text "$a/docs/ñandú 1.txt" 'one'
    Wait-For 'create' { (Read-Text "$b/docs/ñandú 1.txt") -eq 'one' }
    Write-Text "$b/docs/ñandú 1.txt" 'two'
    Wait-For 'change' { (Read-Text "$a/docs/ñandú 1.txt") -eq 'two' }
    Remove-Item "$a/docs/ñandú 1.txt"
    Wait-For 'delete' { -not (Test-Path "$b/docs/ñandú 1.txt") }
    Wait-For 'deleted files stay in the trash' { @((Invoke-Panel $pc2 trash).files.path) -contains 'docs/ñandú 1.txt' }

    $bytes = [byte[]]::new(200MB); [Random]::new(1).NextBytes($bytes); [IO.File]::WriteAllBytes("$a/large.bin", $bytes)
    $want = (Get-FileHash "$a/large.bin").Hash
    Wait-For '200 MB file' { (Get-Item "$b/large.bin").Length -eq 200MB -and (Get-FileHash "$b/large.bin").Hash -eq $want } 180
    $pc1.Process.Refresh(); $peak = [math]::Round($pc1.Process.PeakWorkingSet64 / 1MB)
    if ($peak -gt 200) { throw "FAILED: the program used $peak MB of memory" }
    Write-Host "  ok  memory: $peak MB at most"

    Write-Text "$a/note.txt" 'base'
    Wait-For 'base note' { (Read-Text "$b/note.txt") -eq 'base' }
    Stop-Process $pc1.Process -Force; $pc1.Process.WaitForExit() # like a power cut
    Write-Text "$a/note.txt" 'from pc1'; Write-Text "$b/note.txt" 'from pc2'; Write-Text "$b/offline.txt" 'pending'
    Wait-For 'reports being offline' { (Invoke-Panel $pc2 state).sync.phase -eq 'offline' }
    $pc1 = Start-Device $Exe $box one $Port
    Wait-For 'catches up after the cut' { (Read-Text "$a/offline.txt") -eq 'pending' } 60
    Wait-For 'conflict: both versions on both devices' {
        foreach ($d in $a, $b) {
            $copy = @(Get-ChildItem $d -Filter 'note (conflict pc? *).txt')
            if ($copy.Count -ne 1) { return $false }
            $texts = (Read-Text "$d/note.txt"), (Read-Text $copy[0].FullName) | Sort-Object
            if (($texts -join '|') -ne 'from pc1|from pc2') { return $false }
        }
        $true
    } 60
    Start-Sleep 4 # the server summary is cached for 3 s
    $before = (Invoke-Panel $pc1 state).server.activity[0].seq
    Start-Sleep 5
    $after = (Invoke-Panel $pc1 state).server.activity[0].seq
    if ($before -ne $after) { throw 'FAILED: there is a sync loop' }
    Write-Host '  ok  no loops: nothing changes while idle'
    Stop-Device $pc2; Stop-Device $pc1
    if ($pc1.Process.ExitCode -or $pc2.Process.ExitCode) { throw "FAILED: it didn't close properly" }
    Write-Host 'All good.'
} finally {
    foreach ($e in $pc1, $pc2) { if ($e -and -not $e.Process.HasExited) { Stop-Process $e.Process -Force } }
    Get-ChildItem $box -Recurse -File -Force | Where-Object { $_.Length -ge 100MB -or $_.Extension -eq '.exe' } | Remove-Item -Force -ErrorAction SilentlyContinue
}
