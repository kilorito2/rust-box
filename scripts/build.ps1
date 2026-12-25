#requires -Version 7
<#
.SYNOPSIS
  Builds the programs to publish in ./dist, with their SHA-256 checksums.
.EXAMPLE
  ./scripts/build.ps1 -Version 1.0.0
#>
[CmdletBinding()]
param([ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '0.0.0')

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path $PSScriptRoot)
$saved = $env:GOOS, $env:GOARCH, $env:CGO_ENABLED
try {
    $env:CGO_ENABLED = '0'
    New-Item -ItemType Directory -Force dist | Out-Null
    Get-ChildItem dist -File | Where-Object Name -match '^(RustBox.*\.exe|rust-box-.*|SHA256SUMS\.txt|LICENSES\.txt)$' | Remove-Item

    # The executable's icon, version and manifest.
    $env:GOOS = ''; $env:GOARCH = ''
    go run github.com/tc-hib/go-winres@v0.3.3 make --in cmd/rust-box/winres/winres.json --out cmd/rust-box/rsrc `
        --arch amd64,arm64 --file-version "$Version.0" --product-version "$Version.0"

    # Windows builds keep their symbols: without them, several antivirus engines are more suspicious.
    $flags = "-X main.version=$Version"
    $env:GOOS = 'windows'
    $env:GOARCH = 'amd64'; go build -trimpath -ldflags "$flags -H windowsgui" -o dist/RustBox.exe ./cmd/rust-box
    $env:GOARCH = 'arm64'; go build -trimpath -ldflags "$flags -H windowsgui" -o dist/RustBox-arm64.exe ./cmd/rust-box
    $env:GOOS = 'linux'
    foreach ($arch in 'amd64', 'arm64') {
        $env:GOARCH = $arch
        go build -trimpath -ldflags '-s -w' -o "dist/rust-box-server-linux-$arch" ./cmd/server
        go build -trimpath -ldflags '-s -w' -o "dist/rust-box-client-linux-$arch" ./cmd/client
    }

    # The licenses of everything inside have to travel with the program.
    $env:GOARCH = 'amd64'
    $modules = foreach ($os in 'windows', 'linux') {
        $env:GOOS = $os
        go list -deps -f '{{with .Module}}{{if not .Main}}{{.Path}}|{{.Version}}|{{.Dir}}{{end}}{{end}}' ./cmd/...
    }
    $modules = $modules | Sort-Object -Unique
    $text = @("=== Rust Box ===", (Get-Content -Raw LICENSE), "Rust Box includes the following third-party software.", "", "=== Go ===", (Get-Content -Raw "$(go env GOROOT)/LICENSE"))
    foreach ($m in $modules) {
        $path, $ver, $dir = $m -split '\|'
        $files = Get-ChildItem $dir -File | Where-Object Name -match '^(LICEN[CS]E|COPYING|NOTICE)'
        if (-not $files) { throw "Can't find the license of $path" }
        $text += "=== $path $ver ==="
        $text += $files | ForEach-Object { Get-Content -Raw $_ }
    }
    $text -join "`n" | Set-Content dist/LICENSES.txt

    & "$PSScriptRoot/checksums.ps1"
    Get-ChildItem dist -File | Format-Table Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
} finally {
    $env:GOOS, $env:GOARCH, $env:CGO_ENABLED = $saved
    Pop-Location
}
