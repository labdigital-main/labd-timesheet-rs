#!/bin/bash
# The files Lazy's updater reads from the public releases: one plain binary per platform
# (timesheet-vX.Y.Z-<target>) and latest.json, which says the newest version and each binary's
# checksum. Built from the release archives (timesheet-vX.Y.Z-<target>.tar.gz).
#
#   scripts/update-manifest.sh VERSION ARCHIVES_DIR OUT_DIR
set -euo pipefail

version=$1
archives=$2
out=$3
[ -n "$version" ] && [ -d "$archives" ] || { echo "usage: $0 VERSION ARCHIVES_DIR OUT_DIR" >&2; exit 2; }
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

assets=""
for archive in "$archives"/timesheet-v"$version"-*.tar.gz; do
  [ -e "$archive" ] || { echo "no archives for $version in $archives" >&2; exit 1; }
  name=$(basename "$archive" .tar.gz)
  target=${name#timesheet-v"$version"-}
  tar -xzf "$archive" -C "$work" --strip-components 1 "$name/timesheet"
  mv "$work/timesheet" "$out/$name"
  sum=$(shasum -a 256 "$out/$name" | cut -d' ' -f1)
  assets="${assets:+$assets,}\"$target\":{\"file\":\"$name\",\"sha256\":\"$sum\"}"
done
printf '{"version":"%s","assets":{%s}}\n' "$version" "$assets" > "$out/latest.json"
cat "$out/latest.json"
