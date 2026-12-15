#!/usr/bin/env bash
# Make a .torrent for one built pack, with the packs URL as an HTTP web seed
# (BEP 19), so the torrent works with zero peers. Creates a file only; nothing
# is announced or seeded until you load it into a client.
#
#   scripts/packs/make-torrent.sh <packs dir>/<name> [web seed base URL] [tracker ...]
#
# The web seed base must serve the pack dir as <base>/<name>/..., i.e. the same
# value as LORE_PACKS_URL. Writes <name>-<version>.torrent beside the pack dir.
set -euo pipefail
PACK=${1:?usage: make-torrent.sh <pack dir> [webseed base] [tracker ...]}
SEED=${2:-}
shift $(( $# >= 2 ? 2 : 1 ))
TRACKERS=("$@")
[ ${#TRACKERS[@]} -eq 0 ] && TRACKERS=(udp://tracker.opentrackr.org:1337/announce udp://open.demonii.com:1337/announce)
command -v mktorrent >/dev/null || { echo "needs mktorrent (apt install mktorrent)"; exit 1; }
PACK=$(cd "$PACK" && pwd); NAME=$(basename "$PACK")
VER=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["version"])' "$PACK/pack.json")
OUTF=$(dirname "$PACK")/$NAME-$VER.torrent
ARGS=(-l 22 -n "$NAME" -c "lore pack $NAME $VER (see pack.json for license and attribution)" -o "$OUTF")
for t in "${TRACKERS[@]}"; do ARGS+=(-a "$t"); done
# Web seed for a multi-file torrent is the parent URL; clients append <name>/<path>.
[ -n "$SEED" ] && ARGS+=(-w "${SEED%/}/")
rm -f "$OUTF"
mktorrent "${ARGS[@]}" "$PACK"
echo "wrote $OUTF"
