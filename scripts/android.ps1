#requires -Version 7
<#
.SYNOPSIS
  Builds the Android app in ./dist/RustBox.apk.
.DESCRIPTION
  It needs the Android SDK (platform 36, build-tools 36 and an NDK) and a JDK 17 or later,
  but not Gradle: the app has no Java libraries. It's signed with the key in
  ANDROID_KEYSTORE (with ANDROID_KEYSTORE_PASSWORD), or with one for testing that is
  created in target/android.
.EXAMPLE
  ./scripts/android.ps1 -Targets x86_64 -Fast
#>
[CmdletBinding()]
param(
    [ValidateSet('arm64-v8a', 'x86_64', 'armeabi-v7a')][string[]]$Targets = @('arm64-v8a', 'armeabi-v7a', 'x86_64'),
    # Without optimizing, and open to debugging, to try something.
    [switch]$Fast
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path $PSScriptRoot)
$before = @{}
function Set-BuildVariable([string]$Name, [string]$Value) {
    if (-not $before.ContainsKey($Name)) { $before[$Name] = [Environment]::GetEnvironmentVariable($Name) }
    [Environment]::SetEnvironmentVariable($Name, $Value)
}
try {
    $sdk = $env:ANDROID_HOME ? $env:ANDROID_HOME : $env:ANDROID_SDK_ROOT
    if (-not $sdk) { throw 'Set ANDROID_HOME to the Android SDK.' }
    $tools = Join-Path $sdk 'build-tools/36.0.0'
    $platform = Join-Path $sdk 'platforms/android-36/android.jar'
    $ndk = Get-ChildItem (Join-Path $sdk 'ndk') -Directory | Sort-Object { [version]$_.Name } | Select-Object -Last 1
    $bin = Join-Path (Get-ChildItem (Join-Path $ndk 'toolchains/llvm/prebuilt') -Directory)[0] 'bin'
    $exe = $IsWindows ? '.exe' : ''
    $cmd = $IsWindows ? '.cmd' : ''
    $bat = $IsWindows ? '.bat' : ''
    $jdk = $env:JAVA_HOME ? (Join-Path $env:JAVA_HOME "bin/{0}$exe") : "{0}$exe"
    $min = 29

    $work = Join-Path $PWD 'target/android'
    if (Test-Path "$work/apk") { Remove-Item "$work/apk" -Recurse }
    New-Item -ItemType Directory -Force "$work/apk/classes", "$work/apk/java", 'dist' | Out-Null

    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+)\.(\d+)\.(\d+)"')
    $name = $version.Groups[1..3].Value -join '.'
    $number = [int]$version.Groups[1].Value * 1000000 + [int]$version.Groups[2].Value * 1000 + [int]$version.Groups[3].Value

    $triples = @{ 'arm64-v8a' = 'aarch64-linux-android'; 'x86_64' = 'x86_64-linux-android'; 'armeabi-v7a' = 'armv7-linux-androideabi' }
    $cargoHome = $env:CARGO_HOME ? $env:CARGO_HOME : (Join-Path $HOME '.cargo')
    # Android 15 may use memory pages of 16 KB.
    $flags = @('-C', 'link-arg=-Wl,-z,max-page-size=16384', "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$PWD=rust-box")
    Set-BuildVariable 'CARGO_ENCODED_RUSTFLAGS' ($flags -join [char]0x1f)
    Set-BuildVariable 'ANDROID_NDK_HOME' $ndk.FullName
    Set-BuildVariable 'ANDROID_NDK_ROOT' $ndk.FullName
    $libraries = @()
    foreach ($abi in $Targets) {
        $triple = $triples[$abi]
        $clang = Join-Path $bin ($triple.Replace('armv7-', 'armv7a-') + "$min-clang")
        $key = $triple.Replace('-', '_')
        Set-BuildVariable "CC_$key" "$clang$cmd"
        Set-BuildVariable "CXX_$key" "$clang++$cmd"
        Set-BuildVariable "AR_$key" (Join-Path $bin "llvm-ar$exe")
        Set-BuildVariable "CARGO_TARGET_$($key.ToUpper())_LINKER" "$clang$cmd"
        cargo build --locked --target $triple -p rustbox-phone --lib @($Fast ? @() : '--release')
        $out = New-Item -ItemType Directory -Force "$work/apk/lib/$abi"
        & (Join-Path $bin "llvm-strip$exe") --strip-unneeded -o "$out/librustbox_phone.so" "target/$triple/$($Fast ? 'debug' : 'release')/librustbox_phone.so"
        $libraries += "lib/$abi/librustbox_phone.so"
    }

    New-Item -ItemType Directory -Force "$work/apk/assets" | Out-Null
    Copy-Item crates/app/web/icon.svg "$work/apk/assets/" # the same logo as the panel
    & "$tools/aapt2$exe" compile --dir android/res -o "$work/apk/res.zip"
    $link = @('link', '-o', "$work/apk/base.apk", '-I', $platform, '--manifest', 'android/AndroidManifest.xml', '--java', "$work/apk/java", '-A', 'android/assets', '-A', "$work/apk/assets",
        '--min-sdk-version', $min, '--target-sdk-version', 35, '--version-code', $number, '--version-name', $name, '--auto-add-overlay')
    if ($Fast) { $link += '--debug-mode' }
    & "$tools/aapt2$exe" @link "$work/apk/res.zip"

    $sources = (Get-ChildItem android/java, "$work/apk/java" -Recurse -Filter *.java).FullName
    & ($jdk -f 'javac') -nowarn -Xlint:-options -encoding UTF-8 --release 17 -classpath $platform -d "$work/apk/classes" @sources
    & ($jdk -f 'jar') --create --file "$work/apk/classes.jar" -C "$work/apk/classes" .
    & "$tools/d8$bat" --release --min-api $min --lib $platform --output "$work/apk" "$work/apk/classes.jar"

    # The libraries go without compressing, so that Android uses them from the file itself.
    Push-Location "$work/apk"
    try {
        & ($jdk -f 'jar') --update --no-manifest --file base.apk classes.dex
        & ($jdk -f 'jar') --update --no-manifest --no-compress --file base.apk @libraries
    } finally { Pop-Location }
    & "$tools/zipalign$exe" -f -P 16 4 "$work/apk/base.apk" "$work/apk/aligned.apk"

    $store = $env:ANDROID_KEYSTORE
    $password = $env:ANDROID_KEYSTORE_PASSWORD
    if (-not $store) {
        Write-Warning 'Signed with a key for testing: a phone with the published app would not accept it as an update.'
        ($store, $password) = "$work/testing.p12", 'testing'
        if (-not (Test-Path $store)) {
            & ($jdk -f 'keytool') -genkeypair -keystore $store -storetype PKCS12 -storepass $password -alias rustbox -keyalg RSA -keysize 2048 -validity 10000 -dname 'CN=Rust Box testing'
        }
    }
    Set-BuildVariable 'RUSTBOX_KEY_PASSWORD' $password
    & "$tools/apksigner$bat" sign --ks $store --ks-pass env:RUSTBOX_KEY_PASSWORD --ks-key-alias rustbox --v4-signing-enabled false --out dist/RustBox.apk "$work/apk/aligned.apk"
    & "$tools/apksigner$bat" verify --min-sdk-version $min dist/RustBox.apk
    Get-Item dist/RustBox.apk | Format-Table Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
} finally {
    foreach ($n in $before.Keys) { [Environment]::SetEnvironmentVariable($n, $before[$n]) }
    Pop-Location
}
