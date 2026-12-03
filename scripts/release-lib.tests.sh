#!/usr/bin/env bash
# Self-test for release-lib.sh. Run: bash scripts/release-lib.tests.sh
set -uo pipefail
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release-lib.sh"

FAILS=0
eq() { if [ "$1" != "$2" ]; then echo "FAIL $3: expected '$2', got '$1'"; FAILS=$((FAILS + 1)); fi; }
fails() { # fails WHAT cmd...
    local what="$1"; shift
    if "$@" >/dev/null 2>&1; then echo "FAIL $what: expected failure"; FAILS=$((FAILS + 1)); fi
}

eq "$(semver_cmp 0.0.1 0.0.2)" -1 'cmp lt'
eq "$(semver_cmp 1.0.0 1.0.0)" 0 'cmp eq'
eq "$(semver_cmp 0.10.0 0.9.9)" 1 'cmp numeric not lexical'
eq "$(semver_cmp 2.0.0 1.99.99)" 1 'cmp major'
fails 'cmp invalid' semver_cmp 1.0 1.0.0
fails 'parse v prefix' semver_cmp v1.0.0 1.0.0

eq "$(bump_version 0.0.9 patch)" 0.0.10 'bump patch'
eq "$(bump_version 0.3.9 minor)" 0.4.0 'bump minor'
eq "$(bump_version 1.2.3 major)" 2.0.0 'bump major'
fails 'bump invalid kind' bump_version 1.2.3 huge

TOML=$'[workspace]\nmembers = ["a"]\n\n[package]\nversion = "9.9.9"\n\n[workspace.package]\nedition = "2024"\nversion = "0.0.1" # note\n\n[workspace.dependencies]\nversion = "7"\n'
eq "$(printf '%s' "$TOML" | get_workspace_version)" 0.0.1 'get version in section'
NEW="$(printf '%s' "$TOML" | set_workspace_version 0.1.0; echo x)"; NEW="${NEW%x}"
eq "$(printf '%s' "$NEW" | get_workspace_version)" 0.1.0 'set version'
eq "${NEW//0.1.0/0.0.1}" "$TOML" 'only version line changed'
case "$NEW" in *'version = "9.9.9"'*) ;; *) echo "FAIL other [package] version touched"; FAILS=$((FAILS + 1)) ;; esac
case "$NEW" in *'version = "7"'*) ;; *) echo "FAIL dependencies version touched"; FAILS=$((FAILS + 1)) ;; esac
case "$NEW" in *'"0.1.0" # note'*) ;; *) echo "FAIL trailing comment lost"; FAILS=$((FAILS + 1)) ;; esac
CRLF="${TOML//$'\n'/$'\r\n'}"
NEWC="$(printf '%s' "$CRLF" | set_workspace_version 0.2.0; echo x)"; NEWC="${NEWC%x}"
case "$NEWC" in *$'version = "0.2.0" # note\r\n'*) ;; *) echo "FAIL CRLF not preserved"; FAILS=$((FAILS + 1)) ;; esac
eq "$(printf '%s' "$CRLF" | get_workspace_version)" 0.0.1 'get version with CRLF'
fails 'set without workspace.package' bash -c '. "$1"; printf "[package]\nversion = \"1.0.0\"\n" | set_workspace_version 2.0.0' _ "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release-lib.sh"
fails 'get without workspace.package' bash -c '. "$1"; printf "[package]\nversion = \"1.0.0\"\n" | get_workspace_version' _ "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release-lib.sh"

# release_mode: VERSION BUMP IMPLICIT TAG_EXISTS HEAD_IS_TAG CARGO_MATCHES RELEASE_EXISTS ASSET_EXISTS FORCE
mode() { release_mode "$@"; echo "$RELEASE_MODE"; }
eq "$(mode 0.2.0 0 0 0 0 1 0 0 0)" create 'mode: explicit version, no tag'
eq "$(mode 0.2.0 1 0 0 0 1 0 0 0)" create 'mode: bump, no tag'
eq "$(mode 0.2.0 1 0 1 0 1 0 0 0)" error 'mode: bump but tag exists'
eq "$(mode 0.1.53 1 0 1 1 1 1 0 0)" error 'mode: bump never attaches'
eq "$(mode 0.1.53 0 1 0 0 1 0 0 0)" error 'mode: implicit version without tag'
eq "$(mode 0.1.53 0 0 1 1 1 1 0 0)" attach 'mode: attach'
eq "$(mode 0.1.53 0 1 1 1 1 1 0 0)" attach 'mode: implicit attach'
release_mode 0.1.53 0 0 1 0 1 1 0 0
eq "$RELEASE_MODE" error 'mode: HEAD is not the tag'
case "$RELEASE_MSG" in *'git pull'*) ;; *) echo "FAIL head message lacks git pull hint"; FAILS=$((FAILS + 1)) ;; esac
eq "$(mode 0.1.53 0 0 1 1 0 1 0 0)" error 'mode: cargo version mismatch'
eq "$(mode 0.1.53 0 0 1 1 1 0 0 0)" error 'mode: tag without release'
eq "$(mode 0.1.53 0 0 1 1 1 1 1 0)" error 'mode: asset exists without force'
eq "$(mode 0.1.53 0 0 1 1 1 1 1 1)" attach 'mode: asset exists with force'

sync_of() { release_sync_action "$@"; echo "$RELEASE_SYNC"; }
eq "$(sync_of 0 0)" up-to-date 'sync: 0/0'
eq "$(sync_of 3 0)" up-to-date 'sync: ahead only'
eq "$(sync_of 0 2)" fast-forward 'sync: behind only'
eq "$(sync_of 1 1)" diverged 'sync: 1/1'
eq "$(sync_of 5 7)" diverged 'sync: 5/7'

NAMES=$'sich-1.0.0-windows-x64.zip\nsich-1.0.0-windows-x64.zip.sha256'
eq "$(printf '%s\n' "$NAMES" | missing_platforms 1.0.0)" macos-arm64 'missing: macos'
eq "$(printf 'sich-1.0.0-macos-arm64.zip\n' | missing_platforms 1.0.0)" windows-x64 'missing: windows'
eq "$(printf 'sich-1.0.0-macos-arm64.zip\nsich-1.0.0-windows-x64.zip\n' | missing_platforms 1.0.0)" '' 'missing: none'
eq "$(printf 'sich-0.9.0-macos-arm64.zip\n' | missing_platforms 1.0.0)" 'windows-x64 macos-arm64' 'missing: other version'

if [ "$FAILS" -ne 0 ]; then echo "release-lib.tests.sh: $FAILS failure(s)"; exit 1; fi
echo "release-lib.tests.sh: all checks passed"
