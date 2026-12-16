#!/usr/bin/env bash
# Build one pack from a multi-source corpus: `lore pack extract` takes the
# manifest's sources (articles, reading-level rewrites and their stored
# vectors; nothing is re-embedded), then rank and spell where the pack has
# links, the atlas, and `lore pack build`. Each stage is timed with
# /usr/bin/time -v (wall time and peak RSS land in $WORK/<pack>/logs/<stage>.log);
# a finished stage is skipped, so a failed run resumes.
#
#   SRC=/path/to/corpus WORK=/mnt/data/scratch/lore/build OUT=/mnt/data/scratch/lore/packs \
#     scripts/packs/build-source.sh nasa
#
# Reads scripts/packs/manifests/<pack>.json:
#   sources   source names to extract (the `source` column of lore.db)
#   sidecars  optional: allowlisted files copied from $SRC as they are
#             (links.db, aliases.db, images.db, ...; all keyed by slug)
#   atlas     optional: per_source, points, titled, overview, leaf
#   pack      the pack.json template (name, version, title, description,
#             role, source, license, embedding); VERSION overrides version
#
# Everything is written under $WORK/<pack> and, at the end, $OUT/<pack>, so
# runs for different packs can go in parallel. $OUT/index.json is not touched.
#
# Needs: lore (release build), python3, and a python env with umap-learn +
# pynndescent + scikit-learn (ATLAS_PY). Place names use an OpenAI-compatible
# chat LLM (LORE_LLM_URL); set NO_LLM_NAMES=1 to keep the keyword names.
set -euo pipefail

PACK=${1:?usage: build-source.sh <pack-name>}
SRC=${SRC:?set SRC to the corpus dir holding lore.db and vec/}
WORK=${WORK:-/mnt/data/scratch/lore/build}/$PACK
OUT=${OUT:-/mnt/data/scratch/lore/packs}
LORE=${LORE:-lore}
ATLAS_PY=${ATLAS_PY:-python3}
HERE=$(cd "$(dirname "$0")" && pwd)
ATLAS=$HERE/../atlas
MANIFEST=$HERE/manifests/$PACK.json
[ -f "$MANIFEST" ] || { echo "no manifest $MANIFEST" >&2; exit 1; }
LORE=$(command -v "$LORE")
SRC=$(cd "$SRC" && pwd)

mkdir -p "$WORK/logs" "$WORK/tmp" "$OUT"
# (not "data": lore creates ./data whenever it runs without --db)
cd "$WORK"
export SQLITE_TMPDIR=$WORK/tmp TMPDIR=$WORK/tmp

# the manifest, split into shell values and the pack.json template
eval "$(python3 - "$MANIFEST" "$PACK" "${VERSION:-}" <<'PY'
import json, shlex, sys
m = json.load(open(sys.argv[1])); pack = m["pack"]
if pack.get("name") != sys.argv[2]:
    sys.exit(f"manifest pack.name {pack.get('name')!r} is not {sys.argv[2]!r}")
if sys.argv[3]:
    pack["version"] = sys.argv[3]
json.dump(pack, open("manifest.json", "w"), indent=2)
a = {"per_source": 300000, "points": 100000, "titled": 40000, "overview": 150000, "leaf": 20000, **m.get("atlas", {})}
print("SOURCES=(" + " ".join(shlex.quote(s) for s in m["sources"]) + ")")
print("SIDECARS=(" + " ".join(shlex.quote(s) for s in m.get("sidecars", [])) + ")")
for k, v in a.items():
    print(f"ATLAS_{k.upper()}={int(v)}")
PY
)"

# A stage is done when its output exists and it finished (logs/<name>.done):
# the atlas writes atlas.json before its last step, so the file alone is not
# enough. Extract renames its dir into place only when complete.
stage() { # stage <name> <output> <cmd...>
  local name=$1 out=$2; shift 2
  if [ -e "$out" ] && { [ -e "logs/$name.done" ] || [ "$name" = extract ]; }; then
    echo "== $name: $out exists, skipping"; return
  fi
  echo "== $name"
  rm -f "logs/$name.done"
  /usr/bin/time -v "$@" > "logs/$name.log" 2>&1 || { tail -20 "logs/$name.log"; exit 1; }
  touch "logs/$name.done"
  grep -E "Elapsed|Maximum resident" "logs/$name.log" | sed 's/^\s*/   /'
}

SRCARGS=(); for s in "${SOURCES[@]}"; do SRCARGS+=(--source "$s"); done
stage extract extract/lore.db "$LORE" pack extract --from "$SRC" "${SRCARGS[@]}" --out "$WORK/extract"
cat extract/extract.json; echo
for f in "${SIDECARS[@]}"; do
  stage "copy-${f%.db}" "extract/$f" cp --reflink=auto "$SRC/$f" "extract/$f"
done
L=("$LORE" --foreground --db "$WORK/extract/lore.db")
# rank needs wiki links; spell needs rank (it weights slug words by in-links)
if [ -e extract/links.db ]; then
  stage rank extract/rank.db "${L[@]}" links-rank --links "$WORK/extract/links.db" --out "$WORK/extract/rank.db"
fi
if [ -e extract/rank.db ]; then
  stage spell extract/spell.db "${L[@]}" spell-build --rank "$WORK/extract/rank.db" --out "$WORK/extract/spell.db"
fi
if [ -e extract/vec/i8.bin ]; then
  NAMES=(--llm-names); [ -n "${NO_LLM_NAMES:-}" ] && NAMES=()
  RANK=(); [ -e extract/rank.db ] && RANK=(--rank extract/rank.db)
  stage atlas extract/atlas/atlas.json "$ATLAS_PY" "$ATLAS/build.py" --vec extract/vec --db extract/lore.db --out extract/atlas \
    --per-source "$ATLAS_PER_SOURCE" --points "$ATLAS_POINTS" --titled "$ATLAS_TITLED" "${NAMES[@]}"
  stage tiles extract/atlas/tiles.json "$ATLAS_PY" "$ATLAS/tiles.py" --atlas extract/atlas --db extract/lore.db \
    --overview "$ATLAS_OVERVIEW" --points "$ATLAS_POINTS" --titled "$ATLAS_TITLED" --leaf "$ATLAS_LEAF"
  stage tilenames extract/atlas/tilenames.json "$ATLAS_PY" "$ATLAS/tilenames.py" --atlas extract/atlas --db extract/lore.db "${RANK[@]}"
fi

# build into $WORK, then swap it in as $OUT/<pack>
rm -rf stage prev
stage pack "stage/$PACK/pack.json" "$LORE" pack build --from "$WORK/extract" --out "$WORK/stage" --manifest manifest.json --no-index
[ -e "$OUT/$PACK" ] && mv "$OUT/$PACK" prev
mv "stage/$PACK" "$OUT/$PACK"
rm -rf prev stage
du -sh "$OUT/$PACK"
