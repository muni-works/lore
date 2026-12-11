#!/usr/bin/env python3
"""Split a built atlas into an overview and spatial detail tiles.

    python scripts/atlas/tiles.py --atlas DIR --db data/lore.db [--overview 1000000]

Overview: points sampled per source in proportion to sqrt(source size), so small
sources stay visible, shuffled so that any prefix is itself such a sample.
Detail: every other point, in octree cells of at most --leaf points. Each point is
in exactly one of them. Writes beside the atlas:

  overview.bin  m rowids (u32), m positions (3 x u16), m regions (u8), m sources (u8)
  tiles.bin     the same record layout per tile, tiles back to back
  tiles.json    [[x0, y0, z0, size, count, offset], ...], cube corner and edge in -1..1,
                offset in points into tiles.bin
  sample.bin    rewritten as the first --points of the overview (the old single-file format)
  titles.txt    titles for the first --titled overview points
and adds "overview" and "tiles" counts to atlas.json.
"""
import argparse, json, os, re, sqlite3, sys, time
import numpy as np
from scipy.spatial import cKDTree

ap = argparse.ArgumentParser()
ap.add_argument("--atlas", required=True); ap.add_argument("--db", required=True)
ap.add_argument("--overview", type=int, default=1000000); ap.add_argument("--points", type=int, default=200000)
ap.add_argument("--titled", type=int, default=60000); ap.add_argument("--leaf", type=int, default=40000)
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:5.0f}s]", *x, file=sys.stderr, flush=True)
D = a.atlas; meta = json.load(open(os.path.join(D, "atlas.json")))
ids = np.fromfile(os.path.join(D, "ids.u32"), dtype="<u4"); N = len(ids)
X16 = np.fromfile(os.path.join(D, "xyz.u16"), dtype="<u2").reshape(-1, 3); U = X16.astype(np.float32) / 32767.5 - 1
db = sqlite3.connect(f"file:{os.path.abspath(a.db)}?immutable=1", uri=True)
names = meta["source_names"]; code = {n: i for i, n in enumerate(names)}
sp = os.path.join(D, "src.u8")                                     # source per row, cached: reading it takes minutes
if os.path.exists(sp) and os.path.getsize(sp) == N: src = np.fromfile(sp, dtype=np.uint8)
else:
    lo, hi = int(ids[0]), int(ids[-1]); by = np.zeros(hi - lo + 1, np.uint8)   # by rowid, then picked out per row
    for r, s in db.execute("select rowid, source from articles where rowid between ? and ?", (lo, hi)): by[r - lo] = code.get(s, 0)
    src = by[ids.astype(np.int64) - lo]; src.tofile(sp)
log("sources", N)
centres = np.array([l[1:4] for l in meta["labels"]], np.float32)
reg = np.empty(N, np.uint8)
for s in range(0, N, 1 << 20): reg[s:s + (1 << 20)] = cKDTree(centres).query(U[s:s + (1 << 20)])[1]

# overview: quota per source ~ sqrt(size), capped by what the source has; leftovers go to the big ones
rng = np.random.default_rng(3)
cnt = np.bincount(src, minlength=len(names)).astype(float); want = np.zeros(len(names), int); M = min(N, a.overview)
w = np.sqrt(cnt); free = cnt > 0
while want.sum() < M and free.any():
    left = M - want.sum(); share = np.floor(left * w * free / (w * free).sum()).astype(int); share = np.maximum(share, free.astype(int))
    want = np.minimum(want + share, cnt.astype(int)); free = want < cnt
want_over = want.sum() - M
if want_over > 0: want[np.argmax(want)] -= want_over
ov = np.concatenate([rng.choice(np.flatnonzero(src == i), want[i], replace=False) for i in range(len(names)) if want[i]])
ov = rng.permutation(ov)                                          # any prefix is the same kind of sample
log("overview", len(ov), {names[i]: int(want[i]) for i in range(len(names)) if want[i]})
rec = lambda rows: ids[rows].astype("<u4").tobytes() + X16[rows].astype("<u2").tobytes() + reg[rows].tobytes() + src[rows].tobytes()
def put(name, data):
    tmp = os.path.join(D, name + ".tmp")
    with open(tmp, "wb") as f: f.write(data)
    os.replace(tmp, os.path.join(D, name))

# detail: octree over the rest, cells of at most --leaf points
mask = np.ones(N, bool); mask[ov] = False; rest = np.flatnonzero(mask)
tiles, chunks, off = [], [], 0
def split(rows, x0, size, depth):
    global off
    if len(rows) == 0: return
    if len(rows) <= a.leaf or depth >= 12:
        rows = rng.permutation(rows); chunks.append(rec(rows))
        tiles.append([*[round(float(v), 6) for v in x0], round(float(size), 6), int(len(rows)), off]); off += len(rows); return
    h = size / 2; P = U[rows]; b = ((P >= x0 + h).astype(int) * [1, 2, 4]).sum(1)
    for k in range(8): split(rows[b == k], x0 + h * np.array([k & 1, (k >> 1) & 1, (k >> 2) & 1]), h, depth + 1)
split(rest, np.array([-1.0, -1.0, -1.0]), 2.0, 0)
log("tiles", len(tiles), "points", off)
put("tiles.bin", b"".join(chunks)); put("tiles.json", json.dumps(tiles).encode()); put("overview.bin", rec(ov))
m = min(len(ov), a.points); put("sample.bin", rec(ov[:m]))
T = min(m, a.titled); IDLIKE = re.compile(r"^[A-Za-z]?\d+$"); lines = []
for row in ov[:T]:
    t, b, s = db.execute("select title, substr(body,1,300), source from articles where rowid=?", (int(ids[row]),)).fetchone()
    if IDLIKE.match(t.strip()): t = next((l.strip(" #") for l in b.splitlines() if l.strip(" #")), t)
    t = " ".join(t.split()); lines.append(f"{s}\t{t[:90] if len(t) <= 90 else t[:89].rsplit(' ', 1)[0]}")
put("titles.txt", "\n".join(lines).encode())
meta.update(points=m, titled=T, overview=len(ov), tiles=len(tiles), leaf=a.leaf, built_at=int(time.time()))
put("atlas.json", json.dumps(meta).encode()); log("wrote", D)
