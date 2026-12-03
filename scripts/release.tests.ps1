# Self-test for release-lib.ps1. Run: pwsh scripts/release.tests.ps1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-lib.ps1')

function Assert-Equal($Actual, $Expected, [string]$What) {
    if ($Actual -ne $Expected) { throw "FAIL $What : expected '$Expected', got '$Actual'" }
}
function Assert-Throws([scriptblock]$Block, [string]$What) {
    $threw = $false
    try { & $Block } catch { $threw = $true }
    if (-not $threw) { throw "FAIL $What : expected an exception" }
}

Assert-Equal (Compare-SemVer '0.0.1' '0.0.2') -1 'cmp lt'
Assert-Equal (Compare-SemVer '1.0.0' '1.0.0') 0 'cmp eq'
Assert-Equal (Compare-SemVer '0.10.0' '0.9.9') 1 'cmp numeric not lexical'
Assert-Equal (Compare-SemVer '2.0.0' '1.99.99') 1 'cmp major'
Assert-Throws { Compare-SemVer '1.0' '1.0.0' } 'cmp invalid'
Assert-Throws { ConvertTo-SemVerParts 'v1.0.0' } 'parse v prefix'

Assert-Equal (Get-BumpedVersion '0.0.9' 'patch') '0.0.10' 'bump patch'
Assert-Equal (Get-BumpedVersion '0.3.9' 'minor') '0.4.0' 'bump minor'
Assert-Equal (Get-BumpedVersion '1.2.3' 'major') '2.0.0' 'bump major'

$toml = "[workspace]`nmembers = [`"a`"]`n`n[package]`nversion = `"9.9.9`"`n`n[workspace.package]`nedition = `"2024`"`nversion = `"0.0.1`"`n`n[workspace.dependencies]`nversion = `"7`"`n"
Assert-Equal (Get-WorkspaceVersion $toml) '0.0.1' 'get version in section'
$new = Set-WorkspaceVersion $toml '0.1.0'
Assert-Equal (Get-WorkspaceVersion $new) '0.1.0' 'set version'
Assert-Equal ($new -replace '0\.1\.0', '0.0.1') $toml 'only version line changed'
if ($new -notmatch 'version = "9\.9\.9"') { throw 'FAIL other [package] version touched' }
if ($new -notmatch 'version = "7"') { throw 'FAIL dependencies version touched' }
$crlf = $toml -replace "`n", "`r`n"
$newCrlf = Set-WorkspaceVersion $crlf '0.2.0'
if ($newCrlf -notmatch "version = `"0\.2\.0`"`r`n") { throw 'FAIL CRLF not preserved' }
Assert-Throws { Set-WorkspaceVersion "[package]`nversion = `"1.0.0`"`n" '2.0.0' } 'no workspace.package'

Assert-Equal (Format-Sha256Line 'ABCDEF01' 'x.zip') 'abcdef01  x.zip' 'sha line'

$gen = @(Get-ReleaseNotesArgs '')
Assert-Equal $gen.Count 1 'generate-notes is one argument'
Assert-Equal $gen[0] '--generate-notes' 'generate-notes flag'
$own = @(Get-ReleaseNotesArgs 'Fix things')
Assert-Equal $own.Count 2 'notes are two arguments'
Assert-Equal ($own -join '|') '--notes|Fix things' 'notes flag and text'

# Get-ReleaseMode decision table
function Mode([hashtable]$a) { $r = Get-ReleaseMode @a; return $r.Mode }
Assert-Equal (Mode @{ Version = '0.2.0' }) 'create' 'mode: explicit version, no tag'
Assert-Equal (Mode @{ Version = '0.2.0'; Bump = $true }) 'create' 'mode: bump, no tag'
Assert-Equal (Mode @{ Version = '0.2.0'; Bump = $true; TagExists = $true }) 'error' 'mode: bump but tag exists'
Assert-Equal (Mode @{ Version = '0.1.53'; Bump = $true; TagExists = $true; HeadIsTag = $true; ReleaseExists = $true }) 'error' 'mode: bump never attaches'
Assert-Equal (Mode @{ Version = '0.1.53'; VersionImplicit = $true }) 'error' 'mode: implicit version without tag'
$ok = @{ Version = '0.1.53'; TagExists = $true; HeadIsTag = $true; CargoMatches = $true; ReleaseExists = $true }
Assert-Equal (Mode $ok) 'attach' 'mode: attach'
Assert-Equal (Mode ($ok + @{ VersionImplicit = $true })) 'attach' 'mode: implicit attach'
$bad = $ok.Clone(); $bad.HeadIsTag = $false
$r = Get-ReleaseMode @bad
Assert-Equal $r.Mode 'error' 'mode: HEAD is not the tag'
if ($r.Message -notmatch 'git pull') { throw 'FAIL mode: head message lacks git pull hint' }
$bad = $ok.Clone(); $bad.CargoMatches = $false
Assert-Equal (Mode $bad) 'error' 'mode: cargo version mismatch'
$bad = $ok.Clone(); $bad.ReleaseExists = $false
Assert-Equal (Mode $bad) 'error' 'mode: tag without release'
$bad = $ok.Clone(); $bad.AssetExists = $true
Assert-Equal (Mode $bad) 'error' 'mode: asset exists without force'
$bad.Force = $true
Assert-Equal (Mode $bad) 'attach' 'mode: asset exists with force'

Assert-Equal (Get-SyncAction -Ahead 0 -Behind 0) 'up-to-date' 'sync: 0/0'
Assert-Equal (Get-SyncAction -Ahead 3 -Behind 0) 'up-to-date' 'sync: ahead only'
Assert-Equal (Get-SyncAction -Ahead 0 -Behind 2) 'fast-forward' 'sync: behind only'
Assert-Equal (Get-SyncAction -Ahead 1 -Behind 1) 'diverged' 'sync: 1/1'
Assert-Equal (Get-SyncAction -Ahead 5 -Behind 7) 'diverged' 'sync: 5/7'

$names = @('sich-1.0.0-windows-x64.zip', 'sich-1.0.0-windows-x64.zip.sha256')
Assert-Equal ((Get-MissingPlatforms $names '1.0.0') -join ',') 'macos-arm64' 'missing: macos'
Assert-Equal ((Get-MissingPlatforms @('sich-1.0.0-macos-arm64.zip') '1.0.0') -join ',') 'windows-x64' 'missing: windows'
Assert-Equal @(Get-MissingPlatforms @('sich-1.0.0-macos-arm64.zip', 'sich-1.0.0-windows-x64.zip') '1.0.0').Count 0 'missing: none'
Assert-Equal @(Get-MissingPlatforms @('sich-0.9.0-macos-arm64.zip') '1.0.0').Count 2 'missing: other version'

# package-windows.ps1 with fake build outputs in temp dirs
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) "sich-pkg-test-$([guid]::NewGuid().ToString('N'))"
try {
    $build = Join-Path $tmp 'build'
    New-Item -ItemType Directory -Path $build -Force | Out-Null
    $pkg = Join-Path $PSScriptRoot 'package-windows.ps1'
    Assert-Throws { & $pkg -Version '1.2.3' -OutDir (Join-Path $tmp 'out') -BuildDir $build } 'package: missing outputs'
    foreach ($f in 'sich.exe', 'sich-cli.exe', 'conpty.dll', 'OpenConsole.exe') { Set-Content (Join-Path $build $f) "fake $f" }
    $res = @(& $pkg -Version '1.2.3' -OutDir (Join-Path $tmp 'out') -BuildDir $build)
    Assert-Equal $res.Count 2 'package: prints zip and sha'
    Assert-Equal (Split-Path $res[0] -Leaf) 'sich-1.2.3-windows-x64.zip' 'package: zip name'
    Assert-Equal $res[1] "$($res[0]).sha256" 'package: sha path'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $z = [System.IO.Compression.ZipFile]::OpenRead($res[0])
    try { $entries = ($z.Entries | ForEach-Object FullName | Sort-Object) -join '|' } finally { $z.Dispose() }
    Assert-Equal $entries (('OpenConsole.exe', 'conpty.dll', 'sich-cli.exe', 'sich.exe' | Sort-Object) -join '|') 'package: files at zip root'
    $bytes = [System.IO.File]::ReadAllBytes($res[1])
    if ($bytes[-1] -ne 10 -or $bytes[-2] -eq 10) { throw 'FAIL package: sha must end with a single LF' }
    $want = (Get-FileHash $res[0] -Algorithm SHA256).Hash.ToLowerInvariant() + '  sich-1.2.3-windows-x64.zip' + "`n"
    Assert-Equal ([System.Text.Encoding]::UTF8.GetString($bytes)) $want 'package: sha content'
}
finally { Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue }

Write-Host 'release.tests.ps1: all checks passed'
