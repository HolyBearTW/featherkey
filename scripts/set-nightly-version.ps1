#Requires -Version 7
# Nightly builds only: stamps X.Y.Z-nightly.N into the four version files and commits it in the
# throwaway Actions checkout, so release identity checks see one consistent, clean version.
# X.Y.Z is the next release (the beta's own version, or the patch after the stable one); N is the
# workflow run number, which only grows. Never run it in a working copy that is pushed.
param([Parameter(Mandatory)][ValidateRange(1,[int]::MaxValue)][int]$RunNumber)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Nightly versions are stamped only in GitHub Actions checkouts.' }
$channelPath = Join-Path $root 'RELEASE-CHANNEL.json'
$channel = Get-Content -LiteralPath $channelPath -Raw | ConvertFrom-Json
$match = [regex]::Match($channel.version, '^(\d+)\.(\d+)\.(\d+)(?:-beta\.\d+)?$')
if (!$match.Success) { throw "Unexpected release version: $($channel.version)" }
$patch = [int]$match.Groups[3].Value + ($(if ($channel.prerelease) { 0 } else { 1 }))
$version = "$($match.Groups[1].Value).$($match.Groups[2].Value).$patch-nightly.$RunNumber"

function Set-VersionText([string]$Path, [string]$Pattern, [string]$Replacement) {
    $full = Join-Path $root $Path
    $text = [IO.File]::ReadAllText($full)
    $updated = [regex]::Replace($text, $Pattern, $Replacement, [Text.RegularExpressions.RegexOptions]::Multiline)
    if ($updated -ceq $text) { throw "Version not found in $Path" }
    [IO.File]::WriteAllText($full, $updated, [Text.UTF8Encoding]::new($false))
}
Set-VersionText 'windows/Cargo.toml' '(?<=^\[package\][^\[]*?^version = ")[^"]+' $version
Set-VersionText 'windows/Cargo.lock' '(?<=name = "shanjie-windows"\r?\nversion = ")[^"]+' $version
Set-VersionText 'ui/Shanjie.UI.csproj' '(?<=<Version>)[^<]+(?=</Version>)' $version
$channel.version = $version
$channel.prerelease = $true
[IO.File]::WriteAllText($channelPath, (($channel | ConvertTo-Json) -replace "`r`n", "`n") + "`n", [Text.UTF8Encoding]::new($false))

Import-Module "$PSScriptRoot/release-support.psm1" -ErrorAction Stop
& git -C $root -c user.name=featherkey-nightly -c user.email=nightly@localhost commit --quiet -m "chore: nightly $version" -- windows/Cargo.toml windows/Cargo.lock ui/Shanjie.UI.csproj RELEASE-CHANNEL.json
if ($LASTEXITCODE) { throw 'Cannot commit the nightly version stamp.' }
$identity = Get-ReleaseIdentity $root
if ($identity.version -cne $version -or !$identity.clean) { throw 'The nightly version stamp is inconsistent.' }
if ($env:GITHUB_OUTPUT) { "version=$version" >> $env:GITHUB_OUTPUT }
$version
