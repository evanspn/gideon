#!/usr/bin/env bash
# Run gideon in kobo-emulator (https://github.com/evanspn/kobo-emulator).
#   scripts/emulator.sh start [TAG|PATH]   release tag (default: latest) or a local armv7 build
#   scripts/emulator.sh tap X Y | swipe X1 Y1 X2 Y2 | shot OUT.png | frame | log | stop
#   scripts/emulator.sh restart (same binary and options as the last start) | ls (all devices)
# KOBO_EMULATOR=path to the kobo-emulator checkout (default: ../kobo-emulator next to this repo).
set -euo pipefail
R="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
EMU=${KOBO_EMULATOR:-$(cd "$R/.." && pwd)/kobo-emulator}
[ -x "$EMU/kobo-emu" ] || { echo "kobo-emulator not found at $EMU: clone it there or set KOBO_EMULATOR (see CLAUDE.md, Emulator)"; exit 1; }
cmd=${1:-help}; shift || true
case $cmd in
start)
  W="$R/target/emulator"; rm -rf "$W"; mkdir -p "$W"
  if [ -f "${1:-}" ]; then BIN=$1
  else
    TAG=${1:-$(gh release view --repo evanspn/gideon --json tagName --jq .tagName)}
    gh release download "$TAG" --repo evanspn/gideon -p "gideon-kobo-$TAG.zip" -D "$W" >/dev/null
    unzip -oq "$W/gideon-kobo-$TAG.zip" -d "$W"; BIN="$W/gideon-kobo-$TAG/gideon"
  fi
  exec "$EMU/kobo-emu" start --name gideon --sample Manga \
    --env GIDEON_DATA_DIR=/mnt/onboard/.adds/gideon/data \
    "$BIN" browse --library /mnt/onboard/Manga;;
tap|swipe|shot|frame|exec|log|stop|restart) exec "$EMU/kobo-emu" "$cmd" --name gideon "$@";;
ls) exec "$EMU/kobo-emu" ls;;
*) sed -n 2,6p "$0"; exit 1;;
esac
