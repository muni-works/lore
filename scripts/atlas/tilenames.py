#!/usr/bin/env python3
"""Titles for the most linked-to points of each detail tile, for the map to write on the points
themselves once it is zoomed far in.

    python scripts/atlas/tilenames.py --atlas DIR --db data/lore.db [--rank data/rank.db] [--per 40]

Ranks each tile's points by in-links (rank.db; ties, unlinked sources and a corpus without a
rank.db at random) and writes
DIR/tilenames.json: per tile, [[index in tile, title], ...], most linked first.
"""
import argparse, json, os, re, sqlite3, sys, time
import numpy as np
ap = argparse.ArgumentParser()
ap.add_argument("--atlas", required=True); ap.add_argument("--db", required=True); ap.add_argument("--rank")
ap.add_argument("--per", type=int, default=40)
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:5.0f}s]", *x, file=sys.stderr, flush=True)
tiles = json.load(open(os.path.join(a.atlas, "tiles.json")))
raw = np.fromfile(os.path.join(a.atlas, "tiles.bin"), dtype=np.uint8)
db = sqlite3.connect(f"file:{os.path.abspath(a.db)}?immutable=1", uri=True)
indeg = {}
if a.rank:
    rk = sqlite3.connect(f"file:{os.path.abspath(a.rank)}?immutable=1", uri=True)
    indeg = dict(rk.execute("select dst, n from indeg"))
log("indeg", len(indeg))
# in-links per rowid, read once over the whole table (slug is not indexed by rowid elsewhere)
ids_all = np.fromfile(os.path.join(a.atlas, "ids.u32"), dtype="<u4"); lo, hi = int(ids_all[0]), int(ids_all[-1])
n_by = np.zeros(hi - lo + 1, np.int32)
for r, slug in db.execute("select rowid, slug from articles where rowid between ? and ?", (lo, hi)):
    v = indeg.get(slug)
    if v: n_by[r - lo] = v
del indeg; log("ranked rows")
rng = np.random.default_rng(9); out = []
IDLIKE = re.compile(r"^[A-Za-z]?\d+$")
def title(r):
    t, b = db.execute("select title, substr(body,1,200) from articles where rowid=?", (int(r),)).fetchone()
    if IDLIKE.match(t.strip()): t = next((l.strip(" #") for l in b.splitlines() if l.strip(" #")), t)
    t = " ".join(t.split()); return t if len(t) <= 60 else t[:59].rsplit(" ", 1)[0] + "…"
for x0, y0, z0, e, n, off in tiles:
    ids = raw[off * 12: off * 12 + n * 4].view("<u4")
    score = n_by[ids.astype(np.int64) - lo] + rng.random(n) * 0.5
    top = np.argsort(-score)[: a.per]
    out.append([[int(i), title(ids[i])] for i in top])
tmp = os.path.join(a.atlas, "tilenames.json.tmp"); json.dump(out, open(tmp, "w")); os.replace(tmp, os.path.join(a.atlas, "tilenames.json"))
log("wrote", len(out), "tiles")
