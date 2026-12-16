#!/usr/bin/env python3
"""Name smaller places on a built atlas, for the map to show as it is zoomed.

    python scripts/atlas/places.py --atlas DIR --db data/lore.db

Clusters the placed articles on the map at several finer scales and names each cluster
by its most distinctive words, like the regions. Writes them into DIR/atlas.json as
"places": [[name, x, y, z, level, size], ...] (level 1 and up), and bumps built_at so
browsers fetch the new file. The layout itself is not touched.
"""
import argparse, collections, json, os, re, sqlite3, sys, time
import numpy as np
from sklearn.cluster import MiniBatchKMeans

ap = argparse.ArgumentParser()
ap.add_argument("--atlas", required=True)
ap.add_argument("--db", required=True)
ap.add_argument("--sample", type=int, default=300000, help="articles clustered")
ap.add_argument("--levels", default="110,420,1500,5000", help="clusters at each finer level")
ap.add_argument("--docs", type=int, default=260, help="articles read to name a cluster")
ap.add_argument("--llm-names", action="store_true", help="then rename regions and places with name.py (local LLM)")
a = ap.parse_args()
log = lambda *x: print(f"[{time.strftime('%H:%M:%S')}]", *x, file=sys.stderr, flush=True)

meta = json.load(open(os.path.join(a.atlas, "atlas.json")))
ids = np.fromfile(os.path.join(a.atlas, "ids.u32"), dtype="<u4")
U = np.fromfile(os.path.join(a.atlas, "xyz.u16"), dtype="<u2").reshape(-1, 3).astype(np.float32) / 32767.5 - 1
rng = np.random.default_rng(11)
pick = rng.choice(len(ids), min(len(ids), a.sample), replace=False)
db = sqlite3.connect(f"file:{os.path.abspath(a.db)}?immutable=1", uri=True)

STOP = set("""that this with from which wherein said have been being were also such more than into between each other their
there these those when where while about after before under over using used includes include including comprising comprises
least first second method methods system systems device devices apparatus present invention provided provide based having
thereof thereby further within through http https abstract paper study results show shown described according embodiment
embodiments plurality configured disclosed work what some only most many much very well both same make made"""
           .split())
words = {}
def text_words(row):
    if row not in words:
        t, b = db.execute("select title, substr(body,1,400) from articles where rowid=?", (int(ids[row]),)).fetchone()
        words[row] = set(w for w in re.findall(r"[a-z]{4,}", f"{t} {b}".lower()) if w not in STOP)
    return words[row]

taken = {l[0] for l in meta["labels"]}
places = []
for level, k in enumerate((min(int(x), len(pick)) for x in a.levels.split(",")), start=1):  # a small pack has fewer points than clusters
    km = MiniBatchKMeans(n_clusters=k, n_init=3, random_state=level, batch_size=8192).fit(U[pick])
    per, glob = [], collections.Counter()
    for c in range(k):
        rows = pick[km.labels_ == c]
        if len(rows) < 40: per.append(None); continue
        cnt = collections.Counter()
        for row in rng.choice(rows, min(len(rows), a.docs), replace=False): cnt.update(text_words(row))
        n = min(len(rows), a.docs); per.append((cnt, n, len(rows))); glob.update(cnt)
    tot = sum(p[1] for p in per if p)
    for c, p in enumerate(per):
        if not p: continue
        cnt, n, size = p
        top = [w for _, w in sorted(((f / n) * np.log((f / n) / (glob[w] / tot)), w) for w, f in cnt.items() if f >= 0.08 * n)[::-1][:2]]
        if len(top) == 2 and (top[0].startswith(top[1][:5]) or top[1].startswith(top[0][:5])): top = top[:1]
        name = " ".join(top)
        if not name or name in taken: continue
        taken.add(name)
        places.append([name, *[round(float(x), 4) for x in km.cluster_centers_[c]], level, size])
    log("level", level, sum(1 for p in places if p[4] == level), "named")

meta["places"] = places
meta["built_at"] = int(time.time())
tmp = os.path.join(a.atlas, "atlas.json.tmp")
with open(tmp, "w") as f: json.dump(meta, f)
os.replace(tmp, os.path.join(a.atlas, "atlas.json"))
log("wrote", len(places), "places")

if a.llm_names:                                                    # word-count names are placeholders; ask the LLM for real ones
    import subprocess
    subprocess.run([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "name.py"), "--atlas", a.atlas, "--db", a.db], check=True)
