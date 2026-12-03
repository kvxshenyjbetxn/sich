#!/usr/bin/env bash
# Local macOS release (arm64): creates the GitHub release, or attaches the macOS assets to a release
# another machine (e.g. Windows via scripts/release.ps1) already created. See docs/releasing.md.
# Usage: scripts/release-macos.sh [--version X | --bump patch|minor|major] [--notes TEXT] [--force] [--dry-run]
#   --version X / --bump K : create when tag vX is not on origin, attach when it already is.
#   (no version/bump)      : attach to the current Cargo.toml version.
# Env: SICH_TOOLCHAIN (e.g. +1.100.0), SICH_SIGN_IDENTITY (default "Sich Self-Signed"), SICH_KEYCHAIN.
set -euo pipefail

usage() { echo "usage: $0 [--version X | --bump patch|minor|major] [--notes TEXT] [--force] [--dry-run]" >&2; exit 2; }

VERSION=""; BUMP=""; NOTES=""; FORCE=0; DRY_RUN=0
while [ $# -gt 0 ]; do
    case "$1" in
        --version) [ $# -ge 2 ] || usage; VERSION="$2"; shift 2 ;;
        --bump) [ $# -ge 2 ] || usage; BUMP="$2"; shift 2 ;;
        --notes) [ $# -ge 2 ] || usage; NOTES="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        *) usage ;;
    esac
done

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

die() { echo "error: $*" >&2; exit 1; }

PLATFORM=macos-arm64
# Intentionally unquoted below: empty means plain cargo.
TOOLCHAIN="${SICH_TOOLCHAIN:-}"

# 1. Preconditions common to both modes
[ -n "$VERSION" ] && [ -n "$BUMP" ] && die "specify only one of --version and --bump"
case "$BUMP" in ""|patch|minor|major) ;; *) die "--bump must be patch, minor or major" ;; esac
[ "$(uname -m)" = arm64 ] || die "official macOS assets are arm64 only (this machine is $(uname -m))"

IDENTITY_NAME="${SICH_SIGN_IDENTITY:-Sich Self-Signed}"
# No -v: the self-signed identity is untrusted. Official releases are never ad-hoc signed (the
# updater checks that the new app has the same designated requirement as the installed one).
SIGN_HASH="$(security find-identity -p codesigning | awk -v n="\"$IDENTITY_NAME\"" 'index($0, n) { print $2; exit }')"
[ -n "$SIGN_HASH" ] || die "signing identity \"$IDENTITY_NAME\" not found; run scripts/macos-signing-cert.sh --import-local"

[ -z "$(git status --porcelain)" ] || die "working tree is not clean"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
[ "$BRANCH" = master ] || die "must be on master (currently '$BRANCH')"
git fetch origin --tags || die "git fetch failed"
# Sync first: a pull changes Cargo.toml, which the version logic below reads.
COUNTS="$(git rev-list --left-right --count HEAD...origin/master)" || die "git rev-list failed"
read -r AHEAD BEHIND <<<"$COUNTS"
release_sync_action "$AHEAD" "$BEHIND"
case "$RELEASE_SYNC" in
    fast-forward)
        git merge --ff-only origin/master || die "git merge --ff-only origin/master failed"
        echo "Synced with origin/master (+$BEHIND commits)" ;;
    diverged)
        die "local master and origin/master have diverged (ahead $AHEAD, behind $BEHIND); resolve manually (e.g. git pull --rebase) and rerun" ;;
esac

CURRENT="$(get_workspace_version < Cargo.toml)"
IMPLICIT=0
if [ -z "$VERSION" ] && [ -z "$BUMP" ]; then IMPLICIT=1; VERSION="$CURRENT"; fi
if [ -n "$BUMP" ]; then
    VERSION="$(bump_version "$CURRENT" "$BUMP")"
    if [ -n "$(git ls-remote --tags origin "refs/tags/v$CURRENT")" ]; then
        echo "warning: --bump creates a NEW version $VERSION. To add $PLATFORM assets to v$CURRENT, run without --bump." >&2
    fi
fi
semver_valid "$VERSION" || die "invalid version '$VERSION' (expected x.y.z)"

TAG="v$VERSION"
ZIPNAME="sich-$VERSION-$PLATFORM.zip"
gh auth status >/dev/null 2>&1 || die "gh is not authenticated; run gh auth login"
REMOTE_TAG="$(git ls-remote --tags origin "refs/tags/$TAG")" || die "git ls-remote failed"
TAG_EXISTS=0; [ -n "$REMOTE_TAG" ] && TAG_EXISTS=1

# 2. Facts for attach mode, then decide
HEAD_IS_TAG=0; CARGO_MATCHES=1; RELEASE_EXISTS=0; ASSET_EXISTS=0; BUMP_FLAG=0
[ -n "$BUMP" ] && BUMP_FLAG=1
if [ "$TAG_EXISTS" = 1 ] && [ "$BUMP_FLAG" = 0 ]; then
    HEAD_SHA="$(git rev-parse HEAD)"
    TAG_COMMIT="$(git rev-parse --verify --quiet "$TAG^{commit}" || true)"
    [ -n "$TAG_COMMIT" ] && [ "$HEAD_SHA" = "$TAG_COMMIT" ] && HEAD_IS_TAG=1
    [ "$CURRENT" = "$VERSION" ] || CARGO_MATCHES=0
    if [ "$HEAD_IS_TAG" = 1 ] && [ "$CARGO_MATCHES" = 1 ]; then
        if NAMES="$(gh release view "$TAG" --json assets --jq '.assets[].name' 2>/dev/null)"; then
            RELEASE_EXISTS=1
            if printf '%s\n' "$NAMES" | grep -Fxq "$ZIPNAME"; then ASSET_EXISTS=1; fi
        fi
    fi
fi
release_mode "$VERSION" "$BUMP_FLAG" "$IMPLICIT" "$TAG_EXISTS" "$HEAD_IS_TAG" "$CARGO_MATCHES" "$RELEASE_EXISTS" "$ASSET_EXISTS" "$FORCE"
[ "$RELEASE_MODE" != error ] || die "$RELEASE_MSG"
MODE="$RELEASE_MODE"
DRY_NOTE=""; [ "$DRY_RUN" = 1 ] && DRY_NOTE=" (dry run)"

if [ "$MODE" = create ]; then
    [ "$(semver_cmp "$VERSION" "$CURRENT")" = 1 ] || die "new version $VERSION must be greater than current $CURRENT"
    [ -z "$(git tag --list "$TAG")" ] || die "tag $TAG already exists locally"
    echo "Mode: create. Releasing $CURRENT -> $VERSION$DRY_NOTE"
else
    echo "Mode: attach. Adding $PLATFORM assets to existing release $TAG$DRY_NOTE"
fi

START_SHA="$(git rev-parse HEAD)"
URL="(dry run, not published)"
COMMITTED=0; MASTER_PUSHED=0

restore_cargo() { git checkout -- Cargo.toml Cargo.lock; }
if [ "$DRY_RUN" = 1 ] && [ "$MODE" = create ]; then trap restore_cargo EXIT; fi

if [ "$MODE" = create ]; then
    # 3. Version bump
    TMP_TOML="$(mktemp)"
    set_workspace_version "$VERSION" < Cargo.toml > "$TMP_TOML"
    cat "$TMP_TOML" > Cargo.toml
    rm -f "$TMP_TOML"
    # shellcheck disable=SC2086
    cargo $TOOLCHAIN update --workspace
fi

# 4. Checks and tests
# shellcheck disable=SC2086
cargo $TOOLCHAIN check --workspace --all-targets
# shellcheck disable=SC2086
cargo $TOOLCHAIN test --workspace

# 5. Release build + bundle + zip + sha256 (SICH_RELEASE enables the updater)
SICH_RELEASE=1 SICH_SIGN_IDENTITY="$SIGN_HASH" "$ROOT/scripts/bundle-macos.sh" --zip >/dev/null
ZIP="$ROOT/target/release/bundle/$ZIPNAME"
SHA_FILE="$ZIP.sha256"
[ -f "$ZIP" ] && [ -f "$SHA_FILE" ] || die "bundle-macos.sh did not produce $ZIPNAME"
HASH="$(awk '{print $1}' "$SHA_FILE")"

# 6. Publish
retry() { # retry DESCRIPTION cmd...
    local what="$1" attempt; shift
    for attempt in 1 2 3; do
        if "$@"; then return 0; fi
        [ "$attempt" = 3 ] && die "$what failed after 3 attempts"
        sleep $((5 * attempt))
    done
}

publish_git() {
    git commit -am "release v$VERSION" && COMMITTED=1 &&
        git tag "$TAG" &&
        git push origin master && MASTER_PUSHED=1 &&
        git push origin "$TAG"
}

if [ "$DRY_RUN" = 1 ]; then
    if [ "$MODE" = create ]; then
        echo "Would run: git commit -am 'release v$VERSION'; git tag $TAG; git push origin master; git push origin $TAG; gh release create $TAG <zip> <sha256> --title 'Sich v$VERSION'"
    else
        echo "Would run: gh release upload $TAG <zip> <sha256>$([ "$FORCE" = 1 ] && echo ' --clobber')"
    fi
elif [ "$MODE" = create ]; then
    if ! publish_git; then
        LEFT=""
        if [ -n "$(git tag --list "$TAG")" ]; then git tag -d "$TAG" >/dev/null; fi
        if [ "$COMMITTED" = 1 ] && [ "$MASTER_PUSHED" = 0 ] && [ "$(git rev-parse HEAD)" != "$START_SHA" ]; then
            # Only our own release commit (Cargo.toml + Cargo.lock) is dropped.
            git reset --hard "$START_SHA" >/dev/null
            LEFT="local release commit dropped; Cargo.toml/Cargo.lock restored"
        elif [ "$MASTER_PUSHED" = 1 ]; then
            LEFT="master with the release commit WAS pushed; the local release commit is kept"
        else
            LEFT="nothing changed locally beyond the version bump in Cargo.toml/Cargo.lock"
        fi
        if [ -n "$(git ls-remote --tags origin "refs/tags/$TAG")" ]; then
            die "$TAG was just created elsewhere; \`git reset --hard origin/master\` and rerun to attach. ($LEFT)"
        fi
        die "publish failed. ($LEFT)"
    fi
    if [ -n "$NOTES" ]; then NOTES_ARGS=(--notes "$NOTES"); else NOTES_ARGS=(--generate-notes); fi
    # GitHub sometimes fails right after the tag push; retry a few times.
    retry "gh release create" gh release create "$TAG" "$ZIP" "$SHA_FILE" --title "Sich v$VERSION" "${NOTES_ARGS[@]}"
else
    CLOBBER=(); [ "$FORCE" = 1 ] && CLOBBER=(--clobber)
    retry "gh release upload" gh release upload "$TAG" "$ZIP" "$SHA_FILE" ${CLOBBER[@]+"${CLOBBER[@]}"}
fi
[ "$DRY_RUN" = 1 ] || URL="$(gh release view "$TAG" --json url --jq .url)"

# 7. Summary
SIZE="$(du -h "$ZIP" | awk '{print $1}')"
echo
echo "Mode    : $MODE"
echo "Version : $VERSION"
echo "Zip     : $ZIP ($SIZE)"
echo "SHA256  : $HASH"
echo "Release : $URL"
if [ "$DRY_RUN" = 0 ] || [ "$MODE" = attach ]; then
    if NAMES="$(gh release view "$TAG" --json assets --jq '.assets[].name' 2>/dev/null)"; then
        MISSING="$(printf '%s\n' "$NAMES" | missing_platforms "$VERSION")"
        if [ "$DRY_RUN" = 1 ]; then MISSING="$(echo "$MISSING" | tr ' ' '\n' | grep -vFx "$PLATFORM" | tr '\n' ' ' | sed 's/ *$//' || true)"; fi
        if [ -z "$MISSING" ]; then
            echo "Platforms: windows-x64, macos-arm64 (complete)"
        else
            OUT=""
            for p in $MISSING; do OUT="$OUT${OUT:+; }$p - $(platform_hint "$p")"; done
            echo "Platforms missing: $OUT"
        fi
    fi
fi
