#!/usr/bin/env python3
"""Rename an atlas's regions and places with a local LLM.

    python scripts/atlas/name.py --atlas DIR --db data/lore.db [--out DIR2]

The word-count names from build.py and places.py ("born played", "oeis prime")
read badly. This reads representative titles for every cluster (those nearest
its centre, plus a few random members) and the cluster's source mix, and asks an
OpenAI-compatible chat endpoint for a short encyclopedia-style name. Fine places
(level 2) are named first; level 1 places get their children's names too, and
the regions get theirs, so names nest. Siblings never share a name: a clash is
re-asked with the taken names listed. Answers are cached in DIR/names-cache.json
so a rerun costs nothing. Positions, counts and region order are untouched; only
the name strings in atlas.json change. With --out, the binary files are copied
there and the renamed atlas.json written beside them.

Endpoint: --llm (default $LORE_LLM_URL or http://192.168.2.12:8091), key read
from --key-file (default ~/.config/broca/llm.key).
"""
import argparse, collections, hashlib, json, os, re, shutil, sqlite3, sys, time, urllib.request
from concurrent.futures import ThreadPoolExecutor
import numpy as np
from scipy.spatial import cKDTree

ap = argparse.ArgumentParser()
ap.add_argument("--atlas", required=True); ap.add_argument("--db", required=True); ap.add_argument("--out")
ap.add_argument("--llm", default=os.environ.get("LORE_LLM_URL", "http://192.168.2.12:8091"))
ap.add_argument("--key-file", default=os.path.expanduser("~/.config/broca/llm.key"))
ap.add_argument("--sample", type=int, default=400000, help="articles used to find cluster members")
ap.add_argument("--near", type=int, default=16, help="titles nearest the centre shown per cluster")
ap.add_argument("--spread", type=int, default=10, help="random member titles shown per cluster")
ap.add_argument("--workers", type=int, default=4)
ap.add_argument("--cache")
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:5.0f}s]", *x, file=sys.stderr, flush=True)

meta = json.load(open(os.path.join(a.atlas, "atlas.json")))
ids = np.fromfile(os.path.join(a.atlas, "ids.u32"), dtype="<u4")
U = np.fromfile(os.path.join(a.atlas, "xyz.u16"), dtype="<u2").reshape(-1, 3).astype(np.float32) / 32767.5 - 1
rng = np.random.default_rng(5)
pick = np.sort(rng.choice(len(ids), min(len(ids), a.sample), replace=False)); P = U[pick]
db = sqlite3.connect(f"file:{os.path.abspath(a.db)}?immutable=1", uri=True)
key = open(a.key_file).read().strip()
if a.out: os.makedirs(a.out, exist_ok=True)
cache_path = a.cache or os.path.join(a.out or a.atlas, "names-cache.json")
cache = json.load(open(cache_path)) if os.path.exists(cache_path) else {}

IDLIKE = re.compile(r"^[A-Za-z]?\d+$")
def title(row):
    t, b, s = db.execute("select title, substr(body,1,300), source from articles where rowid=?", (int(ids[row]),)).fetchone()
    if IDLIKE.match(t.strip()): t = next((l.strip(" #") for l in b.splitlines() if l.strip(" #")), t)
    t = " ".join(t.split()); return s, t[:100]

# clusters: (key, level, centre); level 0 = region
regions = [("r%d" % i, 0, np.array(l[1:4], np.float32)) for i, l in enumerate(meta["labels"])]
places = [("p%d" % i, p[4], np.array(p[1:4], np.float32)) for i, p in enumerate(meta.get("places", []))]
by_level = collections.defaultdict(list)
for c in regions + places: by_level[c[1]].append(c)
levels = sorted(by_level)                                         # 0, 1, 2

info = {}; owner = {}
for lv in levels:                                                 # members: sample points whose nearest centre at this level is this cluster
    cs = by_level[lv]; tree = cKDTree(np.stack([c[2] for c in cs])); _, own = tree.query(P); owner[lv] = own
    for j, (k, _, ctr) in enumerate(cs):
        mem = np.flatnonzero(own == j)
        near = pick[mem[np.argsort(((P[mem] - ctr) ** 2).sum(1))[:a.near]]] if len(mem) else []
        rest = np.setdiff1d(pick[mem], near)
        spread = rng.choice(rest, min(len(rest), a.spread), replace=False) if len(rest) else []
        srcs = collections.Counter(title(r)[0] for r in rng.choice(pick[mem], min(len(mem), 300), replace=False)) if len(mem) else {}
        info[k] = dict(level=lv, ctr=ctr, size=len(mem), mem=pick[mem], titles=[title(r)[1] for r in list(near) + list(spread)],
                       mix=[f"{s} {round(100 * n / max(1, sum(srcs.values())))}%" for s, n in srcs.most_common(4)], children=[])
# hierarchy: each cluster's parent is the cluster one level up that holds most of its members
for lv in levels[1:]:
    ul = levels[levels.index(lv) - 1]; up = by_level[ul]; tree = cKDTree(np.stack([c[2] for c in up]))
    for j, (k, _, ctr) in enumerate(by_level[lv]):
        m = owner[ul][owner[lv] == j]
        info[k]["parent"] = up[int(np.bincount(m).argmax()) if len(m) else int(tree.query(ctr)[1])][0]; info[info[k]["parent"]]["children"].append(k)
# a region's centre says little about its breadth: show it titles drawn across its children, in proportion to their size
for k, _, _ in by_level[levels[0]]:
    kids = info[k]["children"]; tot = sum(info[x]["size"] for x in kids) or 1; ts = []
    for x in sorted(kids, key=lambda x: -info[x]["size"]):
        m = info[x]["mem"]; n = min(len(m), max(1, round(40 * info[x]["size"] / tot)))
        ts += [title(r)[1] for r in rng.choice(m, n, replace=False)] if len(m) else []
    if ts: info[k]["titles"] = ts[:45]                           # a region no place calls its parent keeps its centre titles
log("clusters", {lv: len(by_level[lv]) for lv in levels})

SYS = ("You name regions of a map of human knowledge, like section headings in an encyclopedia. "
       "Given sample article titles from one region, reply with ONE name of 1 to 3 words, lowercase, plain English, "
       "no quotes or punctuation, e.g. thermodynamics, us politicians, integer sequences, aircraft design, medieval history. "
       "Name the shared subject, not the document type: never use words like patent, article, paper, abstract, wikipedia, oeis, sequence of titles. "
       "Prefer a specific subject over a vague one like science or technology.")
def ask(k, avoid=(), tries=0):
    c = info[k]; scope = ["a broad region", "a mid-sized area", "a small neighbourhood", "a single street", "a single building"][min(c["level"], 4)]
    msg = [f"This is {scope} of the map. Sources: {', '.join(c['mix'])}."]
    if c["level"] == 0:
        kids = sorted(c["children"], key=lambda x: -info[x]["size"])
        msg.append("It contains these areas (share of the region): " + "; ".join(f"{info[x]['name']} {round(100 * info[x]['size'] / max(1, c['size']))}%" for x in kids) + ".")
        msg.append("Give the broadest accurate umbrella name covering all of them, like a top-level encyclopedia section, e.g. mathematics, medicine, energy & environment, engineering, politics & society. Do not name just one of the areas.")
    elif c["children"]: msg.append("It contains these smaller areas: " + "; ".join(sorted({info[x]["name"] for x in c["children"] if info[x].get("name")})[:24]) + ".")
    msg.append("Sample titles:\n" + "\n".join("- " + t for t in c["titles"]))
    if avoid: msg.append("These names are already taken by other areas, so do NOT use any of them; pick a different, more specific name: " + ", ".join(sorted(avoid)) + ".")
    msg.append("Reply with just the name.")
    body = {"model": "x", "temperature": 0.2 + 0.3 * tries, "max_tokens": 16, "chat_template_kwargs": {"enable_thinking": False},
            "messages": [{"role": "system", "content": SYS}, {"role": "user", "content": "\n".join(msg) + " /no_think"}]}
    h = hashlib.sha1(json.dumps(body, sort_keys=True).encode()).hexdigest()
    if h not in cache:
        for attempt in range(4):
            try:
                req = urllib.request.Request(a.llm.rstrip("/") + "/v1/chat/completions", json.dumps(body).encode(),
                                             {"Content-Type": "application/json", "Authorization": "Bearer " + key})
                cache[h] = json.load(urllib.request.urlopen(req, timeout=120))["choices"][0]["message"]["content"]; break
            except Exception as e:
                log("retry", k, type(e).__name__); time.sleep(5 * (attempt + 1))
        else: raise SystemExit("llm unavailable")
    return clean(cache[h])
def clean(s):
    s = re.sub(r"<think>.*?</think>", "", s, flags=re.S).strip().splitlines()[0] if s.strip() else ""
    s = re.sub(r"[_/+]", " ", s.lower().replace("name:", ""))   # aerospace_systems: a separator, not nothing
    s = re.sub(r"[^a-z0-9 .&'\-]", "", s).strip()
    return " ".join(unfuse(w) for w in s.split()[:4])
def unfuse(w):
    """"aerospacesystems": the model sometimes drops a space. Split a word it never used on its
    own into two words it did use elsewhere."""
    if w in VOCAB or len(w) < 8: return w
    for i in range(3, len(w) - 2):
        if w[:i] in VOCAB and w[i:] in VOCAB: return w[:i] + " " + w[i:]
    return w
VOCAB = collections.Counter(x for v in cache.values() for x in re.findall(r"[a-z]+", v.lower()))
VOCAB = {x for x, n in VOCAB.items() if n >= 2}

def name_level(lv):
    ks = [c[0] for c in by_level[lv]]
    with ThreadPoolExecutor(a.workers) as ex:
        for k, n in zip(ks, ex.map(ask, ks)): info[k]["name"] = n
    groups = collections.defaultdict(list)                        # siblings share a parent; regions are all siblings
    for k in ks: groups[info[k].get("parent")].append(k)
    for sib in groups.values():
        for _ in range(4):
            seen = collections.defaultdict(list)
            for k in sib: seen[info[k]["name"]].append(k)
            clash = [ks_ for n, ks_ in seen.items() if len(ks_) > 1 or not n]
            if not clash: break
            for group in clash:
                redo = group[1:] if info[group[0]]["name"] else group  # the first keeps the name, the rest are re-asked
                for k in redo: info[k]["name"] = ask(k, avoid={info[x]["name"] for x in sib if x != k and info[x]["name"]}, tries=_ + 1)
        seen = collections.Counter(info[k]["name"] for k in sib)       # the model would not budge: fall back to its biggest free child name
        for k in sib:
            if seen[info[k]["name"]] < 2: continue
            free = [info[x]["name"] for x in sorted(info[k]["children"], key=lambda x: -info[x]["size"]) if info[x]["name"] not in seen]
            new = free[0] if free else ask(k, avoid=set(seen), tries=5)
            seen[info[k]["name"]] -= 1; info[k]["name"] = new; seen[new] += 1
    json.dump(cache, open(cache_path + ".tmp", "w")); os.replace(cache_path + ".tmp", cache_path)
    log("level", lv, "named", len(ks))

for lv in reversed(levels): name_level(lv)

# top down, a place may not repeat a region or a bigger place (the map shows them together): re-ask, else it is dropped below
taken = {info[c[0]]["name"] for c in by_level[levels[0]]}
for lv in levels[1:]:
    for k, _, _ in by_level[lv]:
        for t in range(3):
            if info[k]["name"] and info[k]["name"] not in taken: break
            par = info[k]["parent"]; near = {info[par]["name"]} | {info[x]["name"] for x in info[par]["children"] if x != k}
            if info[par].get("parent"): near.add(info[info[par]["parent"]]["name"])
            info[k]["name"] = ask(k, avoid=near | {info[k]["name"]}, tries=t + 1)
        taken.add(info[k]["name"])
json.dump(cache, open(cache_path + ".tmp", "w")); os.replace(cache_path + ".tmp", cache_path)
log("deduplicated")

out = a.out or a.atlas
if a.out:
    os.makedirs(out, exist_ok=True)
    for f in ("ids.u32", "xyz.u16", "sample.bin", "titles.txt"): shutil.copyfile(os.path.join(a.atlas, f), os.path.join(out, f))
for i, l in enumerate(meta["labels"]): l[0] = info["r%d" % i]["name"]
# a place whose name repeats a region or an ancestor adds nothing on the map: drop the duplicate, as places.py did
taken = {l[0] for l in meta["labels"]}; kept = []
JUNK = re.compile(r"disambiguation|^(list|lists|index|miscellaneous|various)\b")
NAMES = re.compile(r"surname|given name|family name|^names$|personal names")
for i, p in sorted(enumerate(meta.get("places", [])), key=lambda x: x[1][4]):
    n = info["p%d" % i]["name"]
    if n and JUNK.search(n): continue                              # disambiguation and index pages are not a subject
    if n and NAMES.search(n): n = "people by surname" if p[4] == 2 else ''
    if not n or n in taken: continue
    taken.add(n); kept.append([n, *p[1:]])
meta["places"] = kept; meta["built_at"] = int(time.time())
tmp = os.path.join(out, "atlas.json.tmp")
with open(tmp, "w") as f: json.dump(meta, f)
os.replace(tmp, os.path.join(out, "atlas.json"))
log("regions", [l[0] for l in meta["labels"]])
log("wrote", out, len(kept), "places")
