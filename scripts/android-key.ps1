#requires -Version 7
<#
.SYNOPSIS
  Creates the key that signs the Android app and leaves it in the secrets of the repository.
.DESCRIPTION
  It's done once. Android only accepts updates signed with the same key, so if the file or
  its password is lost, nobody who has the app can update it: keep a copy of both.
  It needs a JDK, and GitHub's `gh` with the session open.
.EXAMPLE
  ./scripts/android-key.ps1
#>
[CmdletBinding()]
param(
    [string]$Path = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Rust Box app key/rustbox-app.p12'),
    [string]$Repo = 'kilorito2/rust-box',
    [securestring]$Password
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (Test-Path $Path) { throw "There is already a key in $Path. It isn't replaced: the app would stop updating." }
$has = gh secret list --repo $Repo --json name --jq '.[].name'
if ($has -contains 'ANDROID_KEYSTORE') { throw 'The repository already has a key. Replacing it would leave the app without updates.' }
if (-not $Password) {
    $Password = Read-Host 'Password for the key (12 characters or more, and save it in your password manager)' -AsSecureString
    $again = Read-Host 'Once more' -AsSecureString
    if ((ConvertFrom-SecureString $Password -AsPlainText) -cne (ConvertFrom-SecureString $again -AsPlainText)) { throw "They aren't the same. Nothing was created." }
}
$plain = ConvertFrom-SecureString $Password -AsPlainText
if ($plain.Length -lt 12) { throw 'It needs 12 characters or more. Nothing was created.' }

New-Item -ItemType Directory -Force (Split-Path $Path) | Out-Null
$keytool = $env:JAVA_HOME ? (Join-Path $env:JAVA_HOME 'bin/keytool') : 'keytool'
$env:RUSTBOX_NEW_KEY = $plain # not in the command, where other programs could see it
try {
    & $keytool -genkeypair -keystore $Path -storetype PKCS12 -storepass:env RUSTBOX_NEW_KEY -alias rustbox -keyalg RSA -keysize 4096 -validity 18250 -dname 'CN=Rust Box'
} finally { Remove-Item Env:RUSTBOX_NEW_KEY }
[Convert]::ToBase64String([IO.File]::ReadAllBytes($Path)) | gh secret set ANDROID_KEYSTORE --repo $Repo
$plain | gh secret set ANDROID_KEYSTORE_PASSWORD --repo $Repo
gh variable set ANDROID_APP --repo $Repo --body yes
Write-Host "Done. Now copy this file somewhere else too, such as a USB drive: $Path"
