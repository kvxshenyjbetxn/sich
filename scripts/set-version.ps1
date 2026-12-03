#requires -Version 7
<#
.SYNOPSIS
  Sets [workspace.package] version in Cargo.toml and refreshes Cargo.lock. Used by the release workflow.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Version)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-lib.ps1')
ConvertTo-SemVerParts $Version | Out-Null
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cargoToml = Join-Path $root 'Cargo.toml'
$utf8 = [System.Text.UTF8Encoding]::new($false)
[System.IO.File]::WriteAllText($cargoToml, (Set-WorkspaceVersion (Get-Content $cargoToml -Raw) $Version), $utf8)
Push-Location $root
try {
    cargo update --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo update failed (exit code $LASTEXITCODE)" }
}
finally { Pop-Location }
