#!/usr/bin/env bash
# Builds a macOS Sich.app bundle in target/release/bundle/ (ad-hoc signed by default).
# Usage: scripts/bundle-macos.sh [--zip]
# Env: SICH_TOOLCHAIN (e.g. +1.100.0), SICH_BUNDLE_ID (default dev.sich.app),
#      SICH_SIGN_IDENTITY (codesign identity, default "-" = ad-hoc), SICH_KEYCHAIN (optional keychain),
#      SICH_RELEASE (passed through to cargo untouched; release scripts set it to 1 so the updater is enabled).
set -euo pipefail

ZIP=0
for arg in "$@"; do
    case "$arg" in
        --zip) ZIP=1 ;;
        *) echo "usage: $0 [--zip]" >&2; exit 2 ;;
    esac
done

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BUNDLE_ID="${SICH_BUNDLE_ID:-dev.sich.app}"
# Intentionally unquoted: empty means plain cargo.
TOOLCHAIN="${SICH_TOOLCHAIN:-}"

VERSION="$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p && /^version[[:space:]]*=/{gsub(/[" ]/,"",$3); print $3; exit}' Cargo.toml)"
[ -n "$VERSION" ] || { echo "cannot read version from Cargo.toml" >&2; exit 1; }

# shellcheck disable=SC2086
cargo $TOOLCHAIN build --release -p sich-app
# shellcheck disable=SC2086
cargo $TOOLCHAIN build --release -p icongen

OUT="$ROOT/target/release/bundle"
APP="$OUT/Sich.app"
ICONSET="$OUT/Sich.iconset"
rm -rf "$APP" "$ICONSET"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

"$ROOT/target/release/icongen" --iconset "$ROOT/crates/app/assets/icon.svg" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Sich.icns"
rm -rf "$ICONSET"

cp "$ROOT/target/release/sich" "$APP/Contents/MacOS/sich"
cp "$ROOT/target/release/sich-cli" "$APP/Contents/MacOS/sich-cli"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Sich</string>
    <key>CFBundleDisplayName</key><string>Sich</string>
    <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
    <key>CFBundleExecutable</key><string>sich</string>
    <key>CFBundleIconFile</key><string>Sich</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict>
</plist>
PLIST

SIGN_ARGS=(--force --deep --sign "${SICH_SIGN_IDENTITY:--}")
if [ -n "${SICH_KEYCHAIN:-}" ]; then SIGN_ARGS+=(--keychain "$SICH_KEYCHAIN"); fi
codesign "${SIGN_ARGS[@]}" "$APP"
codesign --verify --deep --strict "$APP"

if [ "$ZIP" = 1 ]; then
    case "$(uname -m)" in arm64) ARCH=arm64 ;; x86_64) ARCH=x64 ;; *) ARCH="$(uname -m)" ;; esac
    ZIPNAME="sich-${VERSION}-macos-${ARCH}.zip"
    ZIPFILE="$OUT/$ZIPNAME"
    rm -f "$ZIPFILE" "$ZIPFILE.sha256"
    # --keepParent keeps Sich.app/ at the zip root (the updater relies on it).
    ditto -c -k --keepParent "$APP" "$ZIPFILE"
    HASH="$(shasum -a 256 "$ZIPFILE" | awk '{print $1}')"
    printf '%s  %s\n' "$HASH" "$ZIPNAME" > "$ZIPFILE.sha256"
    echo "$ZIPFILE"
    echo "$ZIPFILE.sha256"
fi
echo "$APP"
