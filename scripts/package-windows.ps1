#requires -Version 7
<#
.SYNOPSIS
  Packs target/release Windows binaries into dist/sich-<ver>-windows-x64.zip (+ .sha256).
  Used by release.ps1 and the release workflow. Prints the zip and sha256 paths (zip first).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Version,
    [string]$OutDir = 'dist',
    [string]$BuildDir = ''   # default: <repo>/target/release (override for tests)
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-lib.ps1')

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $BuildDir) { $BuildDir = Join-Path $root 'target/release' }
if (-not [System.IO.Path]::IsPathRooted($OutDir)) { $OutDir = Join-Path $root $OutDir }

$name = "sich-$Version-windows-x64"
$stage = Join-Path $OutDir $name
$zip = Join-Path $OutDir "$name.zip"
$shaFile = "$zip.sha256"
$utf8 = [System.Text.UTF8Encoding]::new($false)

$files = 'sich.exe', 'sich-cli.exe', 'conpty.dll', 'OpenConsole.exe'
foreach ($f in $files) {
    if (-not (Test-Path (Join-Path $BuildDir $f))) { throw "Missing build output: $(Join-Path $BuildDir $f)" }
}
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null
foreach ($f in $files) { Copy-Item (Join-Path $BuildDir $f) $stage }
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path ($files | ForEach-Object { Join-Path $stage $_ }) -DestinationPath $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText($shaFile, "$(Format-Sha256Line $hash "$name.zip")`n", $utf8)

Write-Output $zip
Write-Output $shaFile
