#!/usr/bin/env bash
# Pure helper functions for release-macos.sh (mirror of release-lib.ps1; tested by release-lib.tests.sh).
# Meant to be sourced. Functions that take TOML read it from stdin.

# semver_valid X -> 0 when X is x.y.z
semver_valid() { [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; }

# semver_cmp A B -> prints -1, 0 or 1
semver_cmp() {
    semver_valid "$1" || { echo "Invalid version '$1' (expected x.y.z)" >&2; return 1; }
    semver_valid "$2" || { echo "Invalid version '$2' (expected x.y.z)" >&2; return 1; }
    local IFS=. i
    local -a a b
    read -r -a a <<<"$1"
    read -r -a b <<<"$2"
    for i in 0 1 2; do
        if ((10#${a[i]} < 10#${b[i]})); then echo -1; return 0; fi
        if ((10#${a[i]} > 10#${b[i]})); then echo 1; return 0; fi
    done
    echo 0
}

# bump_version CURRENT patch|minor|major -> prints the new version
bump_version() {
    semver_valid "$1" || { echo "Invalid version '$1' (expected x.y.z)" >&2; return 1; }
    local IFS=.
    local -a p
    read -r -a p <<<"$1"
    case "$2" in
        major) echo "$((10#${p[0]} + 1)).0.0" ;;
        minor) echo "${p[0]}.$((10#${p[1]} + 1)).0" ;;
        patch) echo "${p[0]}.${p[1]}.$((10#${p[2]} + 1))" ;;
        *) echo "Invalid bump '$2' (expected patch|minor|major)" >&2; return 1 ;;
    esac
}

# get_workspace_version < Cargo.toml -> prints [workspace.package] version
get_workspace_version() {
    local v
    v="$(awk '
        /^[[:space:]]*\[.*\][[:space:]]*\r?$/ { sec = ($0 ~ /^[[:space:]]*\[workspace\.package\][[:space:]]*\r?$/); next }
        sec && /^[[:space:]]*version[[:space:]]*=[[:space:]]*"[^"]+"/ {
            match($0, /"[^"]+"/); print substr($0, RSTART + 1, RLENGTH - 2); exit
        }')"
    [ -n "$v" ] || { echo "No version found in [workspace.package]" >&2; return 1; }
    echo "$v"
}

# set_workspace_version X < Cargo.toml > new Cargo.toml. Replaces only the first version line inside
# [workspace.package]; the rest of the line (comment, CR) is preserved.
set_workspace_version() {
    awk -v BINMODE=3 -v ver="$1" '
        /^[[:space:]]*\[.*\][[:space:]]*\r?$/ { sec = ($0 ~ /^[[:space:]]*\[workspace\.package\][[:space:]]*\r?$/); print; next }
        sec && !done && /^[[:space:]]*version[[:space:]]*=[[:space:]]*"[^"]*"/ {
            match($0, /"[^"]*"/)
            $0 = substr($0, 1, RSTART - 1) "\"" ver "\"" substr($0, RSTART + RLENGTH)
            done = 1
        }
        { print }
        END { if (!done) exit 3 }'
}

# release_mode VERSION BUMP IMPLICIT TAG_EXISTS HEAD_IS_TAG CARGO_MATCHES RELEASE_EXISTS ASSET_EXISTS FORCE
# (all flags 0/1). Sets RELEASE_MODE (create|attach|error) and RELEASE_MSG (error text).
release_mode() {
    local version="$1" bump="$2" implicit="$3" tag_exists="$4" head_is_tag="$5" cargo_matches="$6" \
        release_exists="$7" asset_exists="$8" force="$9"
    local tag="v$version"
    RELEASE_MODE=""; RELEASE_MSG=""
    if [ "$bump" = 1 ]; then
        if [ "$tag_exists" = 1 ]; then RELEASE_MODE=error; RELEASE_MSG="Tag $tag already exists on origin"; return 0; fi
        RELEASE_MODE=create; return 0
    fi
    if [ "$tag_exists" != 1 ]; then
        if [ "$implicit" = 1 ]; then
            RELEASE_MODE=error
            RELEASE_MSG="Tag $tag does not exist on origin; nothing to attach to. Use --version x.y.z or --bump to create a release"
            return 0
        fi
        RELEASE_MODE=create; return 0
    fi
    if [ "$head_is_tag" != 1 ]; then
        RELEASE_MODE=error
        RELEASE_MSG="$tag was released from another commit; run \`git pull\` (or \`git checkout $tag\`) and retry"
        return 0
    fi
    if [ "$cargo_matches" != 1 ]; then
        RELEASE_MODE=error
        RELEASE_MSG="Cargo.toml version does not match $tag; run \`git pull\` (or \`git checkout $tag\`) and retry"
        return 0
    fi
    if [ "$release_exists" != 1 ]; then
        RELEASE_MODE=error
        RELEASE_MSG="Tag $tag exists but the GitHub release does not (the first machine probably died between push and release create). Rerun the create step there or create the release manually, then retry"
        return 0
    fi
    if [ "$asset_exists" = 1 ] && [ "$force" != 1 ]; then
        RELEASE_MODE=error
        RELEASE_MSG="This platform's asset already exists on $tag; use --force to replace it"
        return 0
    fi
    RELEASE_MODE=attach
}

# release_sync_action AHEAD BEHIND -> sets RELEASE_SYNC to up-to-date | fast-forward | diverged
# (behind 0 = up-to-date even when ahead; only behind = fast-forward; both = diverged).
release_sync_action() {
    local ahead="$1" behind="$2"
    if [ "$behind" -le 0 ]; then RELEASE_SYNC=up-to-date
    elif [ "$ahead" -le 0 ]; then RELEASE_SYNC=fast-forward
    else RELEASE_SYNC=diverged
    fi
}

# missing_platforms VERSION < asset names (one per line) -> prints missing platforms, space separated
missing_platforms() {
    local names p out=""
    names="$(cat)"
    for p in windows-x64 macos-arm64; do
        if ! printf '%s\n' "$names" | grep -Fxq "sich-$1-$p.zip"; then out="$out${out:+ }$p"; fi
    done
    echo "$out"
}

platform_hint() {
    if [ "$1" = macos-arm64 ]; then echo "run scripts/release-macos.sh on the Mac"; else echo "run scripts/release.ps1 on Windows"; fi
}
