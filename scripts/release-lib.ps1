# Pure helper functions for release.ps1 (no side effects; unit-tested by release.tests.ps1).

function ConvertTo-SemVerParts([string]$Version) {
    if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { throw "Invalid version '$Version' (expected x.y.z)" }
    return @([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
}

# Returns -1, 0 or 1 like a comparer.
function Compare-SemVer([string]$A, [string]$B) {
    $pa = ConvertTo-SemVerParts $A
    $pb = ConvertTo-SemVerParts $B
    for ($i = 0; $i -lt 3; $i++) {
        if ($pa[$i] -lt $pb[$i]) { return -1 }
        if ($pa[$i] -gt $pb[$i]) { return 1 }
    }
    return 0
}

function Get-BumpedVersion([string]$Current, [ValidateSet('patch', 'minor', 'major')][string]$Bump) {
    $p = ConvertTo-SemVerParts $Current
    switch ($Bump) {
        'major' { return "$($p[0] + 1).0.0" }
        'minor' { return "$($p[0]).$($p[1] + 1).0" }
        'patch' { return "$($p[0]).$($p[1]).$($p[2] + 1)" }
    }
}

# Reads the version line inside [workspace.package] from Cargo.toml text.
function Get-WorkspaceVersion([string]$Toml) {
    $inSection = $false
    foreach ($line in ($Toml -split "`r?`n")) {
        if ($line -match '^\s*\[(.+?)\]\s*$') { $inSection = ($Matches[1] -eq 'workspace.package'); continue }
        if ($inSection -and $line -match '^\s*version\s*=\s*"([^"]+)"') { return $Matches[1] }
    }
    throw 'No version found in [workspace.package]'
}

# Replaces only the version line inside [workspace.package]; preserves line endings.
function Set-WorkspaceVersion([string]$Toml, [string]$Version) {
    $inSection = $false
    $done = $false
    $parts = [regex]::Split($Toml, '(?<=\n)')
    for ($i = 0; $i -lt $parts.Length; $i++) {
        $line = $parts[$i]
        if ($line -match '^\s*\[(.+?)\]\s*$') { $inSection = ($Matches[1] -eq 'workspace.package'); continue }
        if ($inSection -and -not $done -and $line -match '^(\s*version\s*=\s*)"[^"]*"([^\r\n]*)(\r?\n?)$') {
            $parts[$i] = "$($Matches[1])`"$Version`"$($Matches[2])$($Matches[3])"
            $done = $true
        }
    }
    if (-not $done) { throw 'No version line found in [workspace.package]' }
    return ($parts -join '')
}

# Release-notes arguments for `gh release create`. Callers must wrap the call in @(...): a
# one-element array returned from a function unrolls to a plain string, and splatting a string
# passes its characters one by one (gh then fails with "no matches found for `-`").
function Get-ReleaseNotesArgs([string]$Notes) {
    if ($Notes) { return @('--notes', $Notes) }
    return @('--generate-notes')
}

# sha256sum format line (without trailing newline).
function Format-Sha256Line([string]$Hash, [string]$FileName) {
    return "$($Hash.ToLowerInvariant())  $FileName"
}

# Decides what a local release run does. Inputs are plain facts gathered by the caller:
#   TagExists      tag v<Version> exists on origin
#   HeadIsTag      local HEAD is the commit of v<Version> (only meaningful when TagExists)
#   CargoMatches   Cargo.toml version == Version (only meaningful when TagExists)
#   ReleaseExists  the GitHub release for the tag exists
#   AssetExists    this platform's zip is already attached to that release
#   VersionImplicit no -Version/-Bump was given: Version is the current Cargo.toml version
# Returns an object with Mode = 'create' | 'attach' | 'error' and Message (error text).
function Get-ReleaseMode(
    [string]$Version,
    [switch]$Bump,
    [switch]$VersionImplicit,
    [bool]$TagExists = $false,
    [bool]$HeadIsTag = $false,
    [bool]$CargoMatches = $true,
    [bool]$ReleaseExists = $false,
    [bool]$AssetExists = $false,
    [switch]$Force
) {
    $tag = "v$Version"
    $r = { param($m, $msg) [pscustomobject]@{ Mode = $m; Message = $msg } }
    if ($Bump) {
        if ($TagExists) { return (& $r 'error' "Tag $tag already exists on origin") }
        return (& $r 'create' '')
    }
    if (-not $TagExists) {
        if ($VersionImplicit) {
            return (& $r 'error' "Tag $tag does not exist on origin; nothing to attach to. Use -Version x.y.z or -Bump to create a release")
        }
        return (& $r 'create' '')
    }
    if (-not $HeadIsTag) {
        return (& $r 'error' "$tag was released from another commit; run ``git pull`` (or ``git checkout $tag``) and retry")
    }
    if (-not $CargoMatches) {
        return (& $r 'error' "Cargo.toml version does not match $tag; run ``git pull`` (or ``git checkout $tag``) and retry")
    }
    if (-not $ReleaseExists) {
        return (& $r 'error' "Tag $tag exists but the GitHub release does not (the first machine probably died between push and release create). Rerun the create step there or create the release manually, then retry")
    }
    if ($AssetExists -and -not $Force) {
        return (& $r 'error' "This platform's asset already exists on $tag; use -Force to replace it")
    }
    return (& $r 'attach' '')
}

# Decides how local master relates to origin/master: 'up-to-date' (behind = 0, ahead is fine),
# 'fast-forward' (only behind) or 'diverged' (both ahead and behind).
function Get-SyncAction([int]$Ahead, [int]$Behind) {
    if ($Behind -le 0) { return 'up-to-date' }
    if ($Ahead -le 0) { return 'fast-forward' }
    return 'diverged'
}

# Platforms (windows-x64, macos-arm64) whose zip is missing from a release's asset names.
function Get-MissingPlatforms([string[]]$AssetNames, [string]$Version) {
    $missing = @()
    foreach ($p in 'windows-x64', 'macos-arm64') {
        if ($AssetNames -notcontains "sich-$Version-$p.zip") { $missing += $p }
    }
    return $missing
}

function Get-PlatformHint([string]$Platform) {
    if ($Platform -eq 'macos-arm64') { return 'run scripts/release-macos.sh on the Mac' }
    return 'run scripts/release.ps1 on Windows'
}
