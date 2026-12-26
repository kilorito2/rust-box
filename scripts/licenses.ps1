#requires -Version 7
<#
.SYNOPSIS
  Writes dist/LICENSES.txt: the license of everything inside the programs has to travel
  with them.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path $PSScriptRoot)
try {
    # What ends up in some program; tools and tests don't count.
    $programs = @{
        'x86_64-pc-windows-msvc' = @('rust-box'); 'aarch64-pc-windows-msvc' = @('rust-box')
        'x86_64-unknown-linux-musl' = @('rust-box-server', 'rust-box-client'); 'aarch64-unknown-linux-musl' = @('rust-box-server', 'rust-box-client')
        'aarch64-linux-android' = @('rustbox-phone'); 'armv7-linux-androideabi' = @('rustbox-phone'); 'x86_64-linux-android' = @('rustbox-phone')
    }
    $used = foreach ($target in $programs.Keys) {
        foreach ($program in $programs[$target]) {
            cargo tree --locked --target $target --edges normal --prefix none --format '{p}' -p $program | ForEach-Object { ($_ -split ' ')[0..1] -join ' ' }
        }
    }
    $used = [Collections.Generic.HashSet[string]]@($used)
    $packages = (cargo metadata --locked --format-version 1 | ConvertFrom-Json -Depth 100).packages |
        Where-Object { $_.source -and $used.Contains("$($_.name) v$($_.version)") } | Sort-Object name, version

    $seen = @{}
    # The same long text appears dozens of times: once is enough.
    function Add-Once([string]$Body, [string]$From) {
        $body = $Body.Trim()
        $id = $body -replace '\s+', ' '
        if ($seen[$id]) { return "The same text as in $($seen[$id])." }
        $seen[$id] = $From
        $body, ''
    }
    $text = @('=== Rust Box ===', (Get-Content -Raw LICENSE), 'Rust Box includes the following third-party software.', '', '=== The Rust standard library ===')
    # Rust brings its notices as a page: headings, paragraphs and licenses inside <pre>.
    $page = Get-Content -Raw (Join-Path (rustc --print sysroot) 'share/doc/rust/COPYRIGHT-library.html')
    foreach ($m in [regex]::Matches($page, '(?s)<(h2|h3|p|pre)\b[^>]*>(.*?)</\1>')) {
        $line = [Net.WebUtility]::HtmlDecode(($m.Groups[2].Value -replace '<[^>]+>', '')).Trim()
        $text += $m.Groups[1].Value -eq 'pre' ? (Add-Once $line 'the Rust standard library') : $line
    }
    $mit = "Permission is hereby granted" + ((Get-Content -Raw LICENSE) -split 'Permission is hereby granted', 2)[1]
    foreach ($p in $packages) {
        $text += "=== $($p.name) $($p.version) ($($p.license)) ==="
        $files = Get-ChildItem (Split-Path $p.manifest_path) -File | Where-Object Name -match '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)'
        # Of those that let you choose, the MIT license is the short one.
        $files = ($files | Where-Object Name -match 'MIT') ?? $files
        if (-not $files) {
            # Some leave the file out of what they publish and only name the license.
            if ($p.license -notmatch '\bMIT\b') { throw "Can't find the license of $($p.name)" }
            $who = if ($p.authors) { $p.authors -join ', ' } else { "the authors of $($p.name), $($p.repository)" }
            $text += "Copyright (c) $who", '', $mit
        }
        foreach ($f in $files) {
            $text += Add-Once (Get-Content -Raw $f) $p.name
        }
    }
    New-Item -ItemType Directory -Force dist | Out-Null
    $text -join "`n" | Set-Content dist/LICENSES.txt
    Write-Host "Licenses of $($packages.Count) packages."
} finally { Pop-Location }
