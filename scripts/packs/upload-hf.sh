#!/usr/bin/env bash
# Upload built packs to a Hugging Face dataset repo, so that
#   LORE_PACKS_URL=https://huggingface.co/datasets/<repo>/resolve/main lore pull <name>
# works. Nothing here creates accounts or logs in: run `hf auth login` (or set
# HF_TOKEN) yourself first, and create the dataset repo if it doesn't exist:
#   hf repo create <org>/<repo> --repo-type dataset
#
#   scripts/packs/upload-hf.sh <org>/<repo> <packs dir> [pack name ...]
#
# Uploads each <packs dir>/<name>/ to <name>/ in the repo, then index.json and
# the dataset card (dataset-card.md, as README.md).
# Large files go through Xet/LFS automatically; uploads resume when re-run.
set -euo pipefail
REPO=${1:?usage: upload-hf.sh <org>/<repo> <packs dir> [name ...]}
DIR=${2:?usage: upload-hf.sh <org>/<repo> <packs dir> [name ...]}
shift 2
command -v hf >/dev/null || { echo "needs the hf CLI: pip install -U huggingface_hub"; exit 1; }
hf auth whoami >/dev/null 2>&1 || { echo "not logged in: run 'hf auth login' first"; exit 1; }
NAMES=("$@")
if [ ${#NAMES[@]} -eq 0 ]; then
  for m in "$DIR"/*/pack.json; do NAMES+=("$(basename "$(dirname "$m")")"); done
fi
for n in "${NAMES[@]}"; do
  [ -f "$DIR/$n/pack.json" ] || { echo "no pack at $DIR/$n"; exit 1; }
  v=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["version"])' "$DIR/$n/pack.json")
  echo "== $n $v"
  # Files first, pack.json last, so a half-finished upload never advertises missing files.
  hf upload-large-folder "$REPO" "$DIR/$n" --repo-type dataset --exclude pack.json --path-in-repo "$n" 2>/dev/null \
    || hf upload "$REPO" "$DIR/$n" "$n" --repo-type dataset --exclude pack.json --commit-message "$n $v: files"
  hf upload "$REPO" "$DIR/$n/pack.json" "$n/pack.json" --repo-type dataset --commit-message "$n $v"
done
[ -f "$DIR/index.json" ] && hf upload "$REPO" "$DIR/index.json" index.json --repo-type dataset --commit-message "index"
# The dataset card lives beside this script, so it is reviewed with the code.
CARD="$(dirname "$0")/dataset-card.md"
[ -f "$CARD" ] && hf upload "$REPO" "$CARD" README.md --repo-type dataset --commit-message "card"
# The card's picture.
SHOT="$(dirname "$0")/../../docs/img/atlas.jpg"
[ -f "$SHOT" ] && hf upload "$REPO" "$SHOT" atlas.jpg --repo-type dataset --commit-message "card image"
echo "done: LORE_PACKS_URL=https://huggingface.co/datasets/$REPO/resolve/main"
