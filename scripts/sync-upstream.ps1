#Requires -Version 7
# Keep the pinned checkout intact; only network failures switch to the mirror: the source bundles in
# this repository's upstream-models release (scripts/model_catalog/mirror.py), checked by SHA-256.
param([string]$ProjectRoot = (Split-Path $PSScriptRoot -Parent))
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath($ProjectRoot)
$pin = Get-Content -LiteralPath "$root/UPSTREAM.json" -Raw | ConvertFrom-Json
$checkout = Join-Path $root 'upstream/shanjie'
$mirror = 'https://github.com/tavricccc/featherkey/releases/download/upstream-models'
if ((Test-Path -LiteralPath "$checkout/.git") -and (git -C $checkout status --porcelain)) {
    throw 'Upstream checkout must be clean before synchronization.'
}
# A bundle is a local file, which submodule clones refuse unless allowed for this command.
# Git output goes to the host so the function returns only its result.
function Use-Source([string]$Source, [string[]]$Fetch, [string[]]$Allow = @()) {
    if (!(Test-Path -LiteralPath "$checkout/.git")) {
        git -C $root @Allow -c "submodule.upstream/shanjie.url=$Source" submodule update --init --no-fetch -- upstream/shanjie | Out-Host
        if (!(Test-Path -LiteralPath "$checkout/.git")) { return $false }
    }
    git -C $checkout cat-file -e "$($pin.commit)^{commit}" 2>$null
    if ($LASTEXITCODE) {
        git -C $checkout fetch --no-tags $Source @Fetch | Out-Host
        if ($LASTEXITCODE) { return $false }
        git -C $checkout cat-file -e "$($pin.commit)^{commit}" 2>$null
        if ($LASTEXITCODE) { return $false }
    }
    git -C $checkout checkout --detach $pin.commit | Out-Host
    if ($LASTEXITCODE) { throw 'Could not check out the pinned upstream commit.' }
    return $true
}
if (Use-Source "$($pin.repository).git" @($pin.commit)) { return }
$folder = New-Item -ItemType Directory -Path (Join-Path $root 'build/upstream-mirror') -Force
$manifest = Invoke-RestMethod "$mirror/manifest.json"
foreach ($bundle in @($manifest.sources)) {
    if ($bundle.name -notmatch '^source-[0-9a-f]{12}\.bundle$' -or $bundle.digest -notmatch '^sha256:([0-9a-f]{64})$') { continue }
    $hash = $Matches[1]
    $path = Join-Path $folder $bundle.name
    if (!(Test-Path -LiteralPath $path) -or (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant() -ne $hash) {
        Invoke-WebRequest "$mirror/$($bundle.name)" -OutFile $path
        if ((Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant() -ne $hash) { Remove-Item -LiteralPath $path; continue }
    }
    if (Use-Source $path @('+refs/*:refs/mirror/*') @('-c', 'protocol.file.allow=always')) { return }
}
throw 'Neither upstream nor the mirror could provide the pinned commit.'
