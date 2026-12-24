#!/bin/sh
# Pack the add-on for signing: target/kestrel-sync-<version>.zip
set -e
cd "$(dirname "$0")"
V=$(sed -n 's/.*"version": "\(.*\)".*/\1/p' manifest.json)
mkdir -p ../target
OUT=../target/kestrel-sync-$V.zip
rm -f "$OUT"
python3 -m zipfile -c "$OUT" manifest.json background.js popup.html popup.js icons
echo "$OUT"
