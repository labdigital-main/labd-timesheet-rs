#!/bin/bash
# Sign latest.json for Lazy's updater: writes latest.json.sig (an Ed25519 signature of the file's
# exact bytes) next to it. The private key (PEM) comes from the SIGNING_KEY environment variable
# (the repository secret RELEASE_SIGNING_KEY); the matching public key is built into the app
# (SIGNING_KEY in src/update.rs). Refuses to sign with a key the app doesn't have: such a release
# would be refused by every installed Lazy.
#
#   SIGNING_KEY="$(cat release-key.pem)" scripts/sign-manifest.sh dist/latest.json
set -euo pipefail

manifest=${1:?usage: sign-manifest.sh LATEST_JSON}
: "${SIGNING_KEY:?SIGNING_KEY (the private key, PEM) is not set}"
source_file=${UPDATE_RS:-$(dirname "$0")/../src/update.rs}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
umask 077
printf '%s\n' "$SIGNING_KEY" > "$work/key.pem"

# the public key, as the app has it: the 32 raw bytes, in hexadecimal
public=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n')
built_in=$(sed -n 's/^pub const SIGNING_KEY: &str = "\(.*\)";/\1/p' "$source_file")
if [ "$public" != "$built_in" ]; then
  echo "the signing key's public half ($public) is not the one built into the app (${built_in:-none}): set SIGNING_KEY in src/update.rs" >&2
  exit 1
fi

openssl pkeyutl -sign -rawin -inkey "$work/key.pem" -in "$manifest" -out "$manifest.sig"
openssl pkey -in "$work/key.pem" -pubout -out "$work/pub.pem"
openssl pkeyutl -verify -rawin -pubin -inkey "$work/pub.pem" -in "$manifest" -sigfile "$manifest.sig"
echo "signed $manifest"
