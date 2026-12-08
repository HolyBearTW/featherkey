#Requires -Version 7
param(
    [Parameter(Mandatory)][ValidateSet('Plan','Run')][string]$Phase,
    [ValidatePattern('^[1-9][0-9]*$')][string]$SourceRunId,
    [ValidatePattern('^(x64|x86|core-[1-6])$')][string]$Partition,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$PlanHash,
    [switch]$CargoVerbose
)
$ErrorActionPreference='Stop'
if($env:GITHUB_ACTIONS -ne 'true'){throw 'Resume runs inside GitHub Actions diagnostics.'}
$root=Split-Path $PSScriptRoot -Parent
Import-Module "$PSScriptRoot/release-support.psm1" -ErrorAction Stop
Import-Module "$PSScriptRoot/test-support.psm1" -ErrorAction Stop
Import-Module "$PSScriptRoot/release-ci.psm1" -ErrorAction Stop
Import-Module "$PSScriptRoot/core-shards.psm1" -ErrorAction Stop
$source=Get-ReleaseIdentity $root
if(!$source.clean -or $source.commit -cne $env:GITHUB_SHA){throw 'Resume requires the clean workflow source.'}
$null=Initialize-TestTimings -ProjectRoot $root -Name "resume-$Phase"
$control=Join-Path $root 'build/parallel/diagnostic-control'
$planPath=Join-Path $control 'plan.json'

if($Phase -eq 'Plan'){
    if(!$SourceRunId){throw 'Resume needs a resolved previous run.'}
    $null=New-Item -ItemType Directory -Path $control -Force
    $snapshotId=[guid]::NewGuid().ToString('N')
    $null=New-CiPlan -ProjectRoot $root -Identity $source -SnapshotId $snapshotId -Directory $control -DiagnosticCoreNames (Get-CoreTestNames $root)
    & python "$PSScriptRoot/diagnostic_progress.py" bind --catalog "$control/ci-plan.json" --control $control --run-id $SourceRunId
    if($LASTEXITCODE){throw 'Cannot bind diagnostic progress to current inputs.'}
    $plan=Get-Content -LiteralPath $planPath -Raw | ConvertFrom-Json -AsHashtable
    "has_work=$(([bool]$plan.matrix.Count).ToString().ToLowerInvariant())" >> $env:GITHUB_OUTPUT
    "matrix=$(@{include=@($plan.matrix)} | ConvertTo-Json -Depth 12 -Compress)" >> $env:GITHUB_OUTPUT
    "plan_sha256=$((Get-FileHash -LiteralPath $planPath).Hash.ToLowerInvariant())" >> $env:GITHUB_OUTPUT
    "diagnostic_control=diagnostic-control-${env:GITHUB_RUN_ID}-${env:GITHUB_RUN_ATTEMPT}" >> $env:GITHUB_OUTPUT
    return
}

if((Get-FileHash -LiteralPath $planPath).Hash.ToLowerInvariant() -cne $PlanHash){throw 'Resume plan hash changed.'}
$plan=Get-Content -LiteralPath $planPath -Raw | ConvertFrom-Json -AsHashtable
if(!$plan.resume -or $plan.source.commit -cne $source.commit -or $plan.source.version -cne $source.version -or
    $plan.source.run_id -cne $env:GITHUB_RUN_ID -or [int]$plan.source.run_attempt -gt [int]$env:GITHUB_RUN_ATTEMPT){
    throw 'The Resume plan belongs to another source or workflow run.'
}
$job=@($plan.matrix | Where-Object id -CEQ $Partition)
if($job.Count -ne 1){throw 'Unknown diagnostic partition.'}
$job=$job[0]
$snapshotId=$plan.source.snapshot_id
$snapshotPath=Join-Path $root "build/release-snapshots/$snapshotId"
if(Test-Path -LiteralPath $snapshotPath){throw 'Cannot overwrite the diagnostic snapshot.'}
$null=New-Item -ItemType Directory -Path $snapshotPath
Copy-ReleaseFiles $planPath "$snapshotPath/ci-plan.json"
$evidence=Join-Path $root "build/reports/diagnostic-$snapshotId"

if($job.phase -eq 'Core'){
    $tests=@($job.tests | Where-Object {$_ -cne 'core'})
    & "$PSScriptRoot/test-core.ps1" -PrepareOnly -DiagnosticPrepare -Tests $tests -NoUnitTests:('core' -cnotin $job.tests) -BundleRoot "$snapshotPath/core-tests"
} else {
    $arch=$job.architecture
    if($job.product){
        if($arch -eq 'x86'){
            & "$PSScriptRoot/build.ps1" -Architecture x64 -PackageTargetsOnly -DiagnosticTargets broker -SkipSettings -CargoVerbose:$CargoVerbose
        }
        & "$PSScriptRoot/build.ps1" -Architecture $arch -PackageTargetsOnly -DiagnosticTargets runtime -SkipSettings:(!$job.ui) -SkipSharedData:($arch -eq 'x86') -CargoVerbose:$CargoVerbose
        $target=if($arch -eq 'x64'){'x86_64-pc-windows-msvc'}else{'i686-pc-windows-msvc'}
        Copy-ReleaseFiles "$root/dist/$arch" "$snapshotPath/payload/$arch"
        Copy-ReleaseFiles "$root/dist/tools" "$snapshotPath/payload/tools"
        Copy-ReleaseFiles "$root/windows/target/$target/release/featherkey_windows.lib" "$snapshotPath/native/$arch/featherkey_windows.lib"
        if($arch -eq 'x64'){
            Copy-ReleaseFiles "$root/windows/target/$target/release/shanjie-reliability-check.exe" "$snapshotPath/native/$arch/shanjie-reliability-check.exe"
        }
        if($job.ui){Copy-ReleaseFiles "$root/dist/ui" "$snapshotPath/payload/ui"}
    } elseif($job.data){
        & "$PSScriptRoot/prepare-core.ps1"
        & "$PSScriptRoot/prepare-models.ps1"
        & "$PSScriptRoot/prepare-data.ps1" -Licenses 'dist/LICENSES'
    }
    foreach($name in 'UPSTREAM.json','MODEL-SOURCES.json','MODEL-CATALOG.json','profiles'){
        Copy-ReleaseFiles "$root/$name" "$snapshotPath/payload/$name"
    }
    if($job.data){
        Copy-ReleaseFiles "$root/dist/data" "$snapshotPath/payload/data"
        Copy-ReleaseFiles "$root/dist/LICENSES" "$snapshotPath/payload/LICENSES"
    }
}

$manifest="$snapshotPath/snapshot.json"
$files=Get-RelativeFileEntries -Root $snapshotPath -Paths @('.') -RequirePaths
if(!(Get-ReleaseIdentity $root).clean){throw 'Source changed during Resume preparation.'}
@{schema='diagnostic-1';id=$snapshotId;source=$source;files=$files} |
    ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $manifest -Encoding utf8NoBOM
foreach($file in Get-ChildItem -LiteralPath $snapshotPath -Recurse -File -Force){$file.IsReadOnly=$true}
$hash=(Get-FileHash -LiteralPath $manifest).Hash.ToLowerInvariant()
$snapshot=Get-ReleaseSnapshot $root $snapshotId $hash -VerifyFiles -AllowDiagnostic
if($job.phase -eq 'Core'){
    Invoke-CoreTestShard $root $snapshot $Partition "$evidence/core/$Partition" $job.tests -DiagnosticRun
    return
}

$failed=$false
try {
    foreach($part in $plan.native | Where-Object architecture -CEQ $arch){
        try {
            & "$PSScriptRoot/test.ps1" -Level RELEASE -BaseRef HEAD -CiSafe -ReleaseVerify -Architecture $arch -SnapshotId $snapshotId -SnapshotHash $hash -ReportDirectory "$evidence/verify-$($part.id)" -CiPartition $part.id -DiagnosticRun -FailurePolicy continue
        } catch {
            Write-Warning "$($part.id) diagnostics failed: $($_.Exception.Message)"
            $failed=$true
        }
    }
} finally {
    if($env:SHANJIE_CARGO_CACHE_CONTEXT -and $job.product){
        & "$PSScriptRoot/cargo-input-cache.ps1" -Operation Save -Architecture $arch -Context $env:SHANJIE_CARGO_CACHE_CONTEXT
    }
}
if($failed){throw "Resume $arch reported one or more failures."}
