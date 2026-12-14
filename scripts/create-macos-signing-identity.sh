#!/usr/bin/env bash
set -euo pipefail

# Creates a local, self-signed code-signing identity for Rowser in the login keychain.
#
# Ad-hoc signatures change with every build, and macOS privacy permissions (Screen
# Recording, Camera, Microphone, System Audio Recording) are bound to the signature, so
# each rebuild silently loses them ("Failed to match existing code requirement" in tccd).
# Signing with a stable identity keeps the app's designated requirement constant, so
# permissions survive rebuilds. scripts/bundle-macos.sh uses this identity automatically.
#
# Usage: ./scripts/create-macos-signing-identity.sh [IDENTITY_NAME]

NAME="${1:-Rowser Local Code Signing}"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-certificate -c "$NAME" "$KEYCHAIN" >/dev/null 2>&1; then
    echo "[rowser] Signing identity \"$NAME\" already exists."
    exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/openssl.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
CNF

/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -config "$TMP/openssl.cnf" -keyout "$TMP/key.pem" -out "$TMP/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -inkey "$TMP/key.pem" -in "$TMP/cert.pem" \
    -name "$NAME" -passout pass:rowser -out "$TMP/identity.p12"
# -T lets codesign use the private key without a keychain prompt on every build.
security import "$TMP/identity.p12" -k "$KEYCHAIN" -P rowser \
    -T /usr/bin/codesign -T /usr/bin/security >/dev/null

echo "[rowser] Created signing identity \"$NAME\" in the login keychain."
