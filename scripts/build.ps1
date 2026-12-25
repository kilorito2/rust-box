#requires -Version 7
<#
.SYNOPSIS
  Builds the programs for this system in ./dist, with their licenses and SHA-256 checksums.
.DESCRIPTION
  On Windows it builds RustBox.exe and, with -Arm, RustBox-arm64.exe (it needs clang). On
  Linux, the server and the client without an interface, for this processor.
.EXAMPLE
  ./scripts/build.ps1
#>
[CmdletBinding()]
param([switch]$Arm)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path $PSScriptRoot)
$saved = $env:CARGO_ENCODED_RUSTFLAGS
$savedC = $env:CFLAGS_x86_64_pc_windows_msvc
try {
    New-Item -ItemType Directory -Force dist | Out-Null
    Get-ChildItem dist -File | Where-Object Name -match '^(RustBox.*\.exe|rust-box-.*|SHA256SUMS\.txt|LICENSES\.txt)$' | Remove-Item

    # The paths of whoever builds it have no business inside the program.
    $cargo = $env:CARGO_HOME ? $env:CARGO_HOME : (Join-Path $HOME '.cargo')
    $flags = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$PWD=rust-box")
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
    $env:CFLAGS_x86_64_pc_windows_msvc = "/d1trimfile:$cargo\" # the same for the C code of the encryption

    if ($IsWindows) {
        $targets = @{ 'x86_64-pc-windows-msvc' = 'RustBox.exe' }
        if ($Arm) { $targets['aarch64-pc-windows-msvc'] = 'RustBox-arm64.exe' }
        foreach ($t in $targets.Keys) {
            cargo build --release --locked --target $t -p rust-box
            Copy-Item "target/$t/release/RustBox.exe" "dist/$($targets[$t])"
        }
    } else {
        # musl: a single file that works on any distribution.
        $cpu = (uname -m)
        $t = "$cpu-unknown-linux-musl"
        cargo build --release --locked --target $t -p rust-box-server -p rust-box-client
        foreach ($p in 'server', 'client') { Copy-Item "target/$t/release/rust-box-$p" "dist/rust-box-$p-linux-$($cpu -replace 'x86_64', 'amd64' -replace 'aarch64', 'arm64')" }
    }
    & "$PSScriptRoot/licenses.ps1"
    & "$PSScriptRoot/checksums.ps1"
    Get-ChildItem dist -File | Format-Table Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $saved
    $env:CFLAGS_x86_64_pc_windows_msvc = $savedC
    Pop-Location
}
