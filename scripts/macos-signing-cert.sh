#!/usr/bin/env bash
# One-time: creates a self-signed code-signing certificate for Sich on macOS.
# A STABLE signing identity keeps macOS permission grants across updates; ad-hoc signing changes
# the identity on every build. Usage:
#   scripts/macos-signing-cert.sh [--dir DIR] [--set-secrets] [--import-local]
#     --dir DIR        where to store sich-signing.p12 and its password (default ~/.sich-signing)
#     --set-secrets    upload MACOS_CERT_P12, MACOS_CERT_PASSWORD, MACOS_SIGN_IDENTITY via `gh secret set`
#     --import-local   import the identity into the login keychain for local bundle-macos.sh builds
set -euo pipefail

NAME="Sich Self-Signed"
DIR="$HOME/.sich-signing"
SET_SECRETS=0 IMPORT_LOCAL=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dir) DIR="${2:?}"; shift 2 ;;
        --set-secrets) SET_SECRETS=1; shift ;;
        --import-local) IMPORT_LOCAL=1; shift ;;
        *) echo "usage: $0 [--dir DIR] [--set-secrets] [--import-local]" >&2; exit 2 ;;
    esac
done

mkdir -p "$DIR"
chmod 700 "$DIR"
P12="$DIR/sich-signing.p12"
PWFILE="$DIR/sich-signing.password"
if [ -e "$P12" ]; then echo "$P12 already exists; refusing to overwrite (move it away to create a new identity)" >&2; exit 1; fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
PASSWORD="$(openssl rand -hex 16)"

cat > "$WORK/openssl.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF

openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$WORK/openssl.cnf" \
    -keyout "$WORK/key.pem" -out "$WORK/cert.pem" 2>/dev/null

# macOS `security import` cannot read the PKCS12 encryption of OpenSSL 3 (AES-256 + PBKDF2) and
# needs `-legacy`. LibreSSL (/usr/bin/openssl on macOS) has no such flag and already writes the old format.
LEGACY=()
if openssl version | grep -qE '^OpenSSL ([3-9]|[1-9][0-9])\.'; then LEGACY=(-legacy); fi
openssl pkcs12 -export ${LEGACY[@]+"${LEGACY[@]}"} -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
    -name "$NAME" -out "$P12" -passout "pass:$PASSWORD"
umask 077
printf '%s\n' "$PASSWORD" > "$PWFILE"
chmod 600 "$P12" "$PWFILE"

echo "Created $P12 (password in $PWFILE)"
echo "BACK THESE TWO FILES UP. If they are lost you must create a new identity, and macOS will ask"
echo "for permissions (files, folders, notifications) again after the next update."

if [ "$IMPORT_LOCAL" = 1 ]; then
    security import "$P12" -k "$HOME/Library/Keychains/login.keychain-db" -P "$PASSWORD" -T /usr/bin/codesign
    echo "Imported into the login keychain. Local builds: SICH_SIGN_IDENTITY=\"$NAME\" scripts/bundle-macos.sh --zip"
fi

if [ "$SET_SECRETS" = 1 ]; then
    command -v gh >/dev/null || { echo "gh not found; cannot set secrets" >&2; exit 1; }
    base64 < "$P12" | tr -d '\n' | gh secret set MACOS_CERT_P12
    printf '%s' "$PASSWORD" | gh secret set MACOS_CERT_PASSWORD
    printf '%s' "$NAME" | gh secret set MACOS_SIGN_IDENTITY
    echo "GitHub secrets set."
else
    cat <<MSG

Set these repository secrets (Settings > Secrets and variables > Actions), or re-run with --set-secrets:
  MACOS_CERT_P12        base64 of the p12:  base64 < "$P12" | tr -d '\n'
  MACOS_CERT_PASSWORD   the contents of $PWFILE
  MACOS_SIGN_IDENTITY   $NAME
MSG
fi
