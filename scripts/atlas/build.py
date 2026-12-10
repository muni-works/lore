#!/usr/bin/env python3
"""Build the atlas: a 3D position for every embedded article.

Fits UMAP on a source-balanced sample of the vector store, places every other
article by its nearest sampled neighbours, frames the result, names regions
from article text, and writes three files the reader loads:

  atlas.json  region labels, counts, build time
  ids.u32     article rowid for each atlas row (ascending)
  xyz.u16     framed position per row, three u16; 0..65535 spans -1..1
  sample.bin  the points the page draws: m rowids (u32), m positions (3 x u16),
              m region numbers (u8, index into labels) and m source numbers
              (u8, index into source_names)
  titles.txt  "source<TAB>title" for the first t of those points, the ones a
              pointer can pick, so a preview needs no request

Atlas row i is vector-store row i for the first n rows; the store only grows,
so a rebuild later covers more. The fit is unseeded: a rebuild rearranges the
whole map. Roughly six minutes for 2.6M vectors on 24 cores.

  python build.py --vec data/vec --db data/lore.db --out data/atlas
"""
import argparse, collections, json, os, re, sqlite3, sys, time
import numpy as np

ap = argparse.ArgumentParser()
ap.add_argument("--vec", required=True); ap.add_argument("--db", required=True); ap.add_argument("--out", required=True)
ap.add_argument("--per-source", type=int, default=80000, help="most sample rows taken from one source")
ap.add_argument("--points", type=int, default=200000, help="how many points the page draws")
ap.add_argument("--titled", type=int, default=60000, help="how many of them carry a title for instant previews"); ap.add_argument("--regions", type=int, default=28)
ap.add_argument("--llm-names", action="store_true", help="rename regions and places with name.py (local LLM)")
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:5.0f}s]", *x, flush=True)

meta = json.load(open(os.path.join(a.vec, "meta.json"))); D = meta["dims"]
N = os.path.getsize(os.path.join(a.vec, "ids.u32")) // 4          # rows present now; later appends are left for the next build
ids = np.fromfile(os.path.join(a.vec, "ids.u32"), dtype=np.uint32, count=N)
i8 = np.memmap(os.path.join(a.vec, "i8.bin"), dtype=np.int8, mode="r", shape=(N, D))
unit = lambda x: x / (np.linalg.norm(x, axis=1, keepdims=True) + 1e-9)
vecs = lambda idx: unit(i8[idx].astype(np.float32))               # the per-row scale cancels under normalisation
db = sqlite3.connect(f"file:{os.path.abspath(a.db)}?immutable=1", uri=True)

by_id = dict(db.execute("select rowid, source from articles where rowid between ? and ?", (int(ids.min()), int(ids.max()))))
names = sorted(set(by_id.values())); code = {n: i for i, n in enumerate(names)}
src = np.array([code[by_id[int(r)]] for r in ids], dtype=np.uint8); del by_id
log("rows", N, {n: int((src == i).sum()) for i, n in enumerate(names)})

rng = np.random.default_rng(7)
pick = np.sort(np.concatenate([rng.choice(r, min(len(r), a.per_source), replace=False) for r in (np.flatnonzero(src == i) for i in range(len(names)))]))
X = vecs(pick); log("sample", len(pick))

import umap
from pynndescent import NNDescent
from sklearn.cluster import KMeans
fit = umap.UMAP(n_components=3, n_neighbors=30, min_dist=0.15, metric="cosine", low_memory=False).fit_transform(X).astype(np.float32); log("fit")
index = NNDescent(X, metric="cosine", n_neighbors=30); index.prepare()
P = np.zeros((N, 3), np.float32)
for s in range(0, N, 100000):
    idx = np.arange(s, min(N, s + 100000)); nn, dist = index.query(vecs(idx), k=8)
    w = np.exp(-(dist - dist[:, :1]) / 0.03).astype(np.float32); w /= w.sum(1, keepdims=True)
    P[idx] = (fit[nn] * w[..., None]).sum(1)
P[pick] = fit; log("placed")

# frame: centre on the body, pull far islands toward it so it fills the view, scale into the unit ball
v = P - np.median(P[::20], axis=0); r = np.linalg.norm(v, axis=1) + 1e-9; R = np.percentile(r[::20], 94)
r2 = np.where(r > R, R + (r - R) * 0.05, r); U = v * (r2 / r)[:, None] / r2.max()
u16 = lambda x: np.round((np.clip(x, -1, 1) * 0.5 + 0.5) * 65535).astype("<u2")

# regions: cluster the sample on the map, name each by its two most distinctive words
STOP = set("that this with from which wherein said have been being were also such more than into between each other their there these those when where while about after before under over using used includes include including comprising comprises least first second method methods system systems device devices apparatus present invention provided provide based having thereof thereby further within through http https abstract paper study results show shown described according embodiment embodiments plurality configured disclosed work".split())
km = KMeans(n_clusters=a.regions, n_init=2, random_state=0).fit(U[pick]); glob = collections.Counter(); per = []
for k in range(a.regions):
    rows = pick[km.labels_ == k]; rows = rng.choice(rows, min(len(rows), 1200), replace=False); c = collections.Counter()
    for row in rows:
        t, b = db.execute("select title, substr(body,1,400) from articles where rowid=?", (int(ids[row]),)).fetchone()
        c.update(set(w for w in re.findall(r"[a-z]{4,}", f"{t} {b}".lower()) if w not in STOP))
    per.append((c, len(rows), int((km.labels_ == k).sum()))); glob.update(c)
tot = sum(n for _, n, _ in per); labels = []; used = set()
for k in sorted(range(a.regions), key=lambda k: -per[k][2]):
    c, n, _ = per[k]
    top = [w for _, w in sorted(((f / n) * np.log((f / n) / (glob[w] / tot)), w) for w, f in c.items() if f >= 0.06 * n)[::-1][:2]]
    if len(top) == 2 and (top[0].startswith(top[1][:5]) or top[1].startswith(top[0][:5])): top = top[:1]   # "composites composite"
    name = " ".join(top); ctr = km.cluster_centers_[k]
    if not name or name in used or len(labels) >= 16: continue
    if any(np.linalg.norm(ctr - c0) < 0.22 for _, c0 in labels): continue          # too close to a bigger region's label
    labels.append((name, ctr)); used.add(name)
log("labels", [l[0] for l in labels])

os.makedirs(a.out, exist_ok=True)
def put(name, data):                                               # write beside, then rename: readers never see half a file
    tmp = os.path.join(a.out, name + ".tmp")
    with open(tmp, "wb") as f: f.write(data)
    os.replace(tmp, os.path.join(a.out, name))
samp = rng.choice(N, min(N, a.points), replace=False)          # random order: the first --titled are an even sample too
T = min(len(samp), a.titled); lines = []
IDLIKE = re.compile(r"^[A-Za-z]?\d+$")
for row in samp[:T]:
    t, b, sname = db.execute("select title, substr(body,1,300), source from articles where rowid=?", (int(ids[row]),)).fetchone()
    if IDLIKE.match(t.strip()):                                    # openalex "W123…": use the body's first line, as the reader does
        t = next((l.strip(" #") for l in b.splitlines() if l.strip(" #")), t)
    t = " ".join(t.split())
    lines.append(f"{sname}\t{t[:90] if len(t) <= 90 else t[:89].rsplit(' ', 1)[0]}")
put("ids.u32", ids.tobytes()); put("xyz.u16", u16(U).tobytes())
centres = np.array([c for _, c in labels], dtype=np.float32)       # every drawn point belongs to its nearest named region
reg = np.argmin(((U[samp][:, None, :] - centres[None]) ** 2).sum(-1), axis=1).astype(np.uint8)
put("sample.bin", ids[samp].astype("<u4").tobytes() + u16(U[samp]).tobytes() + reg.tobytes() + src[samp].astype(np.uint8).tobytes())
put("titles.txt", "\n".join(lines).encode())
put("atlas.json", json.dumps({
    "n": N, "last_rowid": int(ids[-1]), "model": meta.get("model"), "built_at": int(time.time()), "points": len(samp), "titled": T,
    "labels": [[n, *[round(float(x), 4) for x in c]] for n, c in labels],
    "source_names": names, "sources": {n: int((src == i).sum()) for i, n in enumerate(names)}}).encode())
log("wrote", a.out)

# smaller places, named for the map to show as it is zoomed
import subprocess
subprocess.run([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "places.py"), "--atlas", a.out, "--db", a.db] + (["--llm-names"] if a.llm_names else []), check=True)
