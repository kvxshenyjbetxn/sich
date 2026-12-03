#requires -Version 7
<#
.SYNOPSIS
  Triggers the release workflow (.github/workflows/release.yml) and watches it. See docs/releasing.md.
#>
[CmdletBinding()]
param(
    [ValidateSet('patch', 'minor', 'major')][string]$Bump = 'patch',
    [string]$Version = '',
    [string]$Notes = '',
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
function Invoke-Native([string]$Description, [scriptblock]$Block) {
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "$Description failed (exit code $LASTEXITCODE)" }
}

Set-Location (Join-Path $PSScriptRoot '..')
Invoke-Native 'gh auth status' { gh auth status }
if (git status --porcelain) { Write-Warning 'Local working tree is not clean (the workflow builds origin/master anyway)' }
Invoke-Native 'git fetch' { git fetch origin master --quiet }
$local = (git rev-parse HEAD).Trim()
$remote = (git rev-parse origin/master).Trim()
if ($local -ne $remote) { Write-Warning "Local HEAD ($($local.Substring(0, 7))) differs from origin/master ($($remote.Substring(0, 7))); the workflow builds origin/master" }

$dry = if ($DryRun) { 'true' } else { 'false' }
Invoke-Native 'gh workflow run' {
    gh workflow run release.yml --ref master -f "bump=$Bump" -f "version=$Version" -f "notes=$Notes" -f "dry_run=$dry"
}

Start-Sleep -Seconds 8
$runId = (gh run list --workflow release.yml --limit 1 --json databaseId --jq '.[0].databaseId' | Out-String).Trim()
if (-not $runId) { throw 'Could not find the workflow run' }
Write-Host "Watching run $runId"
Invoke-Native 'gh run watch' { gh run watch $runId --exit-status }

if ($DryRun) { Write-Host "Dry run done. Download artifacts: gh run download $runId" }
else { Write-Host ('Release: ' + (gh release list --limit 1 --json tagName --jq '.[0].tagName' | ForEach-Object { gh release view $_ --json url --jq .url })) }
