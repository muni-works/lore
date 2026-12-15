#!/usr/bin/env bash
# Build the wikipedia-simple pack end to end from a dated Simple English
# Wikipedia dump. Each stage is timed with /usr/bin/time -v (wall time and peak
# RSS land in $WORK/logs/<stage>.log); a stage whose output exists is skipped,
# so a failed run resumes.
#
#   DUMP_DATE=20261201 WORK=/mnt/data/scratch/lore/build/ws OUT=/mnt/data/scratch/lore/packs \
#     scripts/packs/build-wikipedia-simple.sh
#
# Needs: lore (release build), lbzip2, an OpenAI-compatible embeddings server
# running Qwen/Qwen3-Embedding-0.6B (LORE_EMBED_URL, default :8093, key in
# LORE_EMBED_KEY), a python env with umap-learn + pynndescent + scikit-learn
# (ATLAS_PY), and for place names an OpenAI-compatible chat LLM (LORE_LLM_URL;
# set NO_LLM_NAMES=1 to keep the keyword names).
set -euo pipefail

DUMP_DATE=${DUMP_DATE:?set DUMP_DATE, e.g. 20261201}
WORK=${WORK:-/mnt/data/scratch/lore/build/wikipedia-simple-$DUMP_DATE}
OUT=${OUT:-/mnt/data/scratch/lore/packs}
LORE=${LORE:-lore}
ATLAS_PY=${ATLAS_PY:-python3}
EMBED_URL=${LORE_EMBED_URL:-http://localhost:8093}
BUILD_N=${BUILD_N:-1}
HERE=$(cd "$(dirname "$0")" && pwd)
ATLAS=$HERE/../atlas

DUMP_NAME=simplewiki-$DUMP_DATE-pages-articles.xml.bz2
DUMP_URL=https://dumps.wikimedia.org/simplewiki/$DUMP_DATE/$DUMP_NAME
mkdir -p "$WORK/logs" "$OUT"
cd "$WORK"
L=("$LORE" --foreground --db "$WORK/lore.db")
stage() { # stage <name> <output> <cmd...>
  local name=$1 out=$2; shift 2
  if [ -e "$out" ]; then echo "== $name: $out exists, skipping"; return; fi
  echo "== $name"
  /usr/bin/time -v "$@" > "logs/$name.log" 2>&1 || { tail -20 "logs/$name.log"; exit 1; }
  grep -E "Elapsed|Maximum resident" "logs/$name.log" | sed 's/^\s*/   /'
}

stage download "$DUMP_NAME" curl -fL -C - -o "$DUMP_NAME" "$DUMP_URL"
stage import lore.db "${L[@]}" wikipedia-import --dump "$WORK/$DUMP_NAME"
stage vectors vec/i8.bin "${L[@]}" vec-build --url "$EMBED_URL" --out "$WORK/vec"
stage links links.db "${L[@]}" links-build --dump "$WORK/$DUMP_NAME" --out "$WORK/links.db" --threads 4
stage rank rank.db "${L[@]}" links-rank --links "$WORK/links.db" --out "$WORK/rank.db"
stage spell spell.db "${L[@]}" spell-build --rank "$WORK/rank.db" --out "$WORK/spell.db"
stage aliases aliases.db "${L[@]}" aliases-build --dump "$WORK/$DUMP_NAME" --out "$WORK/aliases.db" --threads 4
stage images images.db "${L[@]}" images-build --dump "$WORK/$DUMP_NAME" --out "$WORK/images.db" --threads 4
# 222k points: fit UMAP on all of them (one source, so --per-source covers it).
NAMES=(--llm-names); [ -n "${NO_LLM_NAMES:-}" ] && NAMES=()
stage atlas atlas/atlas.json "$ATLAS_PY" "$ATLAS/build.py" --vec vec --db lore.db --out atlas \
  --per-source 300000 --points 100000 --titled 40000 "${NAMES[@]}"
stage tiles atlas/tiles.json "$ATLAS_PY" "$ATLAS/tiles.py" --atlas atlas --db lore.db \
  --overview 150000 --points 100000 --titled 40000 --leaf 20000
stage tilenames atlas/tilenames.json "$ATLAS_PY" "$ATLAS/tilenames.py" --atlas atlas --db lore.db --rank rank.db

cat > manifest.json <<JSON
{
  "name": "wikipedia-simple",
  "version": "$DUMP_DATE.$BUILD_N",
  "title": "Simple English Wikipedia",
  "description": "Every article of the Simple English Wikipedia, with keyword and semantic search, links, spelling, redirects and the atlas.",
  "role": "base",
  "source": {
    "name": "Simple English Wikipedia",
    "dump": "$DUMP_NAME",
    "dump_date": "${DUMP_DATE:0:4}-${DUMP_DATE:4:2}-${DUMP_DATE:6:2}",
    "url": "https://dumps.wikimedia.org/simplewiki/$DUMP_DATE/"
  },
  "license": {
    "spdx": "CC-BY-SA-4.0",
    "attribution": "Text from Simple English Wikipedia (https://simple.wikipedia.org), by its contributors, under CC BY-SA 4.0. Changes: wikitext converted to plain text; search indexes, vectors and the atlas derived by lore. Image captions refer to files on Wikimedia Commons under their own licenses."
  },
  "embedding": { "model": "Qwen/Qwen3-Embedding-0.6B", "dims": 512, "dtype": "int8" }
}
JSON
rm -rf "$OUT/wikipedia-simple.building"
/usr/bin/time -v "$LORE" pack build --from "$WORK" --out "$OUT" --manifest manifest.json > logs/pack.log 2>&1 || { tail -20 logs/pack.log; exit 1; }
grep -E "Elapsed|Maximum resident" logs/pack.log | sed 's/^\s*/   /'
du -sh "$OUT/wikipedia-simple"
