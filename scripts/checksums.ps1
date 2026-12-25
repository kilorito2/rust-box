#requires -Version 7
# Writes dist/SHA256SUMS.txt. The release runs it again after signing, because a
# signature changes the file.
$ErrorActionPreference = 'Stop'
$dist = Join-Path (Split-Path $PSScriptRoot) 'dist'
# With Linux line endings: otherwise `sha256sum -c` doesn't find the files there.
$sums = Get-ChildItem $dist -File | Where-Object Name -ne 'SHA256SUMS.txt' | Sort-Object Name |
    ForEach-Object { "$((Get-FileHash $_).Hash.ToLower())  $($_.Name)`n" }
-join $sums | Set-Content -NoNewline "$dist/SHA256SUMS.txt"
