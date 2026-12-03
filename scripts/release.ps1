#requires -Version 7
<#
.SYNOPSIS
  Cut a Sich release to GitHub Releases (kvxshenyjbetxn/sich), or attach the Windows assets to a
  release another machine already created. See docs/releasing.md.
.DESCRIPTION
  -Version X / -Bump: create mode when tag vX is not on origin; attach mode when it already is.
  No -Version/-Bump: attach to the current Cargo.toml version.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [ValidateSet('patch', 'minor', 'major')][string]$Bump,
    [string]$Notes,
    [switch]$Force,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-lib.ps1')

function Invoke-Native([string]$Description, [scriptblock]$Block) {
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "$Description failed (exit code $LASTEXITCODE)" }
}

$platform = 'windows-x64'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$cargoToml = Join-Path $root 'Cargo.toml'

# 1. Preconditions common to both modes
if ($Version -and $Bump) { throw 'Specify only one of -Version and -Bump' }
$status = git status --porcelain
if ($LASTEXITCODE -ne 0) { throw 'git status failed' }
if ($status) { throw 'Working tree is not clean' }
$branch = (git rev-parse --abbrev-ref HEAD).Trim()
if ($LASTEXITCODE -ne 0) { throw 'git rev-parse failed' }
if ($branch -ne 'master') { throw "Must be on master (currently '$branch')" }
Invoke-Native 'git fetch' { git fetch origin --tags }
# Sync first: a pull changes Cargo.toml, which the version logic below reads.
$counts = (git rev-list --left-right --count HEAD...origin/master | Out-String).Trim() -split '\s+'
if ($LASTEXITCODE -ne 0 -or $counts.Count -ne 2) { throw 'git rev-list failed' }
$ahead = [int]$counts[0]; $behind = [int]$counts[1]
switch (Get-SyncAction -Ahead $ahead -Behind $behind) {
    'fast-forward' {
        Invoke-Native 'git merge --ff-only origin/master' { git merge --ff-only origin/master }
        Write-Host "Synced with origin/master (+$behind commits)"
    }
    'diverged' { throw "local master and origin/master have diverged (ahead $ahead, behind $behind); resolve manually (e.g. git pull --rebase) and rerun" }
}
$current = Get-WorkspaceVersion (Get-Content $cargoToml -Raw)
$implicit = (-not $Version -and -not $Bump)
if ($implicit) { $Version = $current }
if ($Bump) {
    $Version = Get-BumpedVersion $current $Bump
    $curTag = "v$current"
    if (git ls-remote --tags origin "refs/tags/$curTag") {
        Write-Warning "Bump creates a NEW version $Version. To add $platform assets to $curTag, run without -Bump."
    }
}
ConvertTo-SemVerParts $Version | Out-Null

$tag = "v$Version"
$zipName = "sich-$Version-$platform.zip"
Invoke-Native 'gh auth status' { gh auth status }
$remoteTag = git ls-remote --tags origin "refs/tags/$tag"
if ($LASTEXITCODE -ne 0) { throw 'git ls-remote failed' }
$tagExists = [bool]$remoteTag

# 2. Facts for attach mode, then decide
$headIsTag = $false; $cargoMatches = $true; $releaseExists = $false; $assetExists = $false
if ($tagExists -and -not $Bump) {
    $head = (git rev-parse HEAD).Trim()
    $tagCommit = (git rev-parse --verify --quiet "$tag^{commit}" | Out-String).Trim()
    $headIsTag = ($tagCommit -ne '' -and $head -eq $tagCommit)
    $cargoMatches = ($current -eq $Version)
    if ($headIsTag -and $cargoMatches) {
        $json = gh release view $tag --json assets 2>$null
        if ($LASTEXITCODE -eq 0) {
            $releaseExists = $true
            $names = @(($json | ConvertFrom-Json).assets | ForEach-Object name)
            $assetExists = ($names -contains $zipName)
        }
    }
}
$decision = Get-ReleaseMode -Version $Version -Bump:([bool]$Bump) -VersionImplicit:$implicit -TagExists $tagExists `
    -HeadIsTag $headIsTag -CargoMatches $cargoMatches -ReleaseExists $releaseExists -AssetExists $assetExists -Force:$Force
if ($decision.Mode -eq 'error') { throw $decision.Message }
$mode = $decision.Mode

if ($mode -eq 'create') {
    if ((Compare-SemVer $Version $current) -le 0) { throw "New version $Version must be greater than current $current" }
    if (git tag --list $tag) { throw "Tag $tag already exists locally" }
    Write-Host "Mode: create. Releasing $current -> $Version$(if ($DryRun) { ' (dry run)' })"
}
else {
    Write-Host "Mode: attach. Adding $platform assets to existing release $tag$(if ($DryRun) { ' (dry run)' })"
}

$dist = Join-Path $root 'dist'
$utf8 = [System.Text.UTF8Encoding]::new($false)
$startSha = (git rev-parse HEAD).Trim()
$url = '(dry run, not published)'

try {
    if ($mode -eq 'create') {
        # 3. Version bump
        $toml = Get-Content $cargoToml -Raw
        [System.IO.File]::WriteAllText($cargoToml, (Set-WorkspaceVersion $toml $Version), $utf8)
        Invoke-Native 'cargo update' { cargo update --workspace }
    }

    # 4. Checks and tests
    Invoke-Native 'cargo check' { cargo check --workspace --all-targets }
    Invoke-Native 'cargo test' { cargo test --workspace }

    # 5. Release build (SICH_RELEASE enables the updater)
    $env:SICH_RELEASE = '1'
    try { Invoke-Native 'cargo build --release' { cargo build --release } }
    finally { Remove-Item Env:SICH_RELEASE -ErrorAction SilentlyContinue }

    # 6. Stage + zip + sha256
    $packed = @(& (Join-Path $PSScriptRoot 'package-windows.ps1') -Version $Version -OutDir $dist)
    $zip = $packed[0]
    $shaFile = $packed[1]
    $hash = ((Get-Content $shaFile -Raw) -split '\s+')[0]

    # 7. Publish
    if ($DryRun) {
        if ($mode -eq 'create') {
            Write-Host "Would run: git commit -am 'release v$Version'; git tag $tag; git push origin master; git push origin $tag; gh release create $tag <zip> <sha256> --title 'Sich v$Version'"
        }
        else {
            Write-Host "Would run: gh release upload $tag <zip> <sha256>$(if ($Force) { ' --clobber' })"
        }
    }
    elseif ($mode -eq 'create') {
        $committed = $false; $masterPushed = $false
        try {
            Invoke-Native 'git commit' { git commit -am "release v$Version" }
            $committed = $true
            Invoke-Native 'git tag' { git tag $tag }
            Invoke-Native 'git push master' { git push origin master }
            $masterPushed = $true
            Invoke-Native 'git push tag' { git push origin $tag }
        }
        catch {
            $err = $_
            $left = @()
            if (git tag --list $tag) { git tag -d $tag | Out-Null }
            if ($committed -and -not $masterPushed -and (git rev-parse HEAD).Trim() -ne $startSha) {
                # Only our own release commit (Cargo.toml + Cargo.lock) is dropped.
                git reset --hard $startSha | Out-Null
                $left += 'local release commit dropped; Cargo.toml/Cargo.lock restored'
            }
            elseif ($masterPushed) { $left += "master with the release commit WAS pushed; the local release commit is kept" }
            $state = if ($left) { $left -join '; ' } else { 'nothing changed locally beyond the version bump in Cargo.toml/Cargo.lock' }
            if (git ls-remote --tags origin "refs/tags/$tag") {
                throw "$tag was just created elsewhere; ``git reset --hard origin/master`` and rerun to attach. ($state)"
            }
            throw "Publish failed: $($err.Exception.Message). ($state)"
        }
        $notesArgs = @(Get-ReleaseNotesArgs $Notes)
        # GitHub sometimes fails right after the tag push; retry a few times.
        foreach ($attempt in 1..3) {
            gh release create $tag $zip $shaFile --title "Sich v$Version" @notesArgs
            if ($LASTEXITCODE -eq 0) { break }
            if ($attempt -eq 3) { throw "gh release create failed (exit code $LASTEXITCODE)" }
            Start-Sleep -Seconds (5 * $attempt)
        }
    }
    else {
        $clobber = @(); if ($Force) { $clobber = @('--clobber') }
        foreach ($attempt in 1..3) {
            gh release upload $tag $zip $shaFile @clobber
            if ($LASTEXITCODE -eq 0) { break }
            if ($attempt -eq 3) { throw "gh release upload failed (exit code $LASTEXITCODE)" }
            Start-Sleep -Seconds (5 * $attempt)
        }
    }
    if (-not $DryRun) { $url = (gh release view $tag --json url --jq .url | Out-String).Trim() }
}
finally {
    if ($DryRun -and $mode -eq 'create') {
        git checkout -- Cargo.toml Cargo.lock
    }
}

# 8. Summary
$size = '{0:N1} MB' -f ((Get-Item $zip).Length / 1MB)
Write-Host ''
Write-Host "Mode    : $mode"
Write-Host "Version : $Version"
Write-Host "Zip     : $zip ($size)"
Write-Host "SHA256  : $hash"
Write-Host "Release : $url"
if (-not $DryRun -or $mode -eq 'attach') {
    $json = gh release view $tag --json assets 2>$null
    if ($LASTEXITCODE -eq 0) {
        $names = @(($json | ConvertFrom-Json).assets | ForEach-Object name)
        $missing = @(Get-MissingPlatforms $names $Version)
        if ($DryRun) { $missing = @($missing | Where-Object { $_ -ne $platform }) }
        if ($missing.Count -eq 0) { Write-Host 'Platforms: windows-x64, macos-arm64 (complete)' }
        else {
            Write-Host "Platforms missing: $(($missing | ForEach-Object { "$_ - $(Get-PlatformHint $_)" }) -join '; ')"
        }
    }
}
