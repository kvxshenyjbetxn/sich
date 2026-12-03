#!/usr/bin/env bash
# Triggers the release workflow (.github/workflows/release.yml) and watches it. See docs/releasing.md.
# Usage: scripts/release-cloud.sh [--bump patch|minor|major] [--version x.y.z] [--notes TEXT] [--dry-run]
set -euo pipefail

BUMP=patch VERSION="" NOTES="" DRY=false
while [ $# -gt 0 ]; do
    case "$1" in
        --bump) BUMP="${2:?}"; shift 2 ;;
        --version) VERSION="${2:?}"; shift 2 ;;
        --notes) NOTES="${2:?}"; shift 2 ;;
        --dry-run) DRY=true; shift ;;
        *) echo "usage: $0 [--bump patch|minor|major] [--version x.y.z] [--notes TEXT] [--dry-run]" >&2; exit 2 ;;
    esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."
gh auth status
[ -z "$(git status --porcelain)" ] || echo "warning: local working tree is not clean (the workflow builds origin/master anyway)" >&2
git fetch origin master --quiet
if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/master)" ]; then
    echo "warning: local HEAD differs from origin/master; the workflow builds origin/master" >&2
fi

gh workflow run release.yml --ref master -f "bump=$BUMP" -f "version=$VERSION" -f "notes=$NOTES" -f "dry_run=$DRY"

sleep 8
RUN_ID="$(gh run list --workflow release.yml --limit 1 --json databaseId --jq '.[0].databaseId')"
[ -n "$RUN_ID" ] || { echo "could not find the workflow run" >&2; exit 1; }
echo "Watching run $RUN_ID"
gh run watch "$RUN_ID" --exit-status

if [ "$DRY" = true ]; then
    echo "Dry run done. Download artifacts: gh run download $RUN_ID"
else
    TAG="$(gh release list --limit 1 --json tagName --jq '.[0].tagName')"
    echo "Release: $(gh release view "$TAG" --json url --jq .url)"
fi
