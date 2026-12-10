"""Carry named regions and places from an atlas to a new layout of the same rows: each name
moves to the median new position of the points nearest it in the old layout (same level).
  python carry.py NEW_ATLAS OLD_ATLAS"""
import json, sys, numpy as np
from scipy.spatial import cKDTree
new, old = sys.argv[1], sys.argv[2]
m = json.load(open(old + "/atlas.json"))
u0 = np.fromfile(old + "/xyz.u16", dtype="<u2").reshape(-1, 3)[::7].astype(np.float32) / 32767.5 - 1
u1 = np.fromfile(new + "/xyz.u16", dtype="<u2").reshape(-1, 3)[::7].astype(np.float32) / 32767.5 - 1
def move(items):
    own = cKDTree(np.array([x[1:4] for x in items])).query(u0)[1]
    for i, x in enumerate(items):
        p = u1[own == i]
        if len(p): x[1:4] = [round(float(v), 4) for v in np.median(p, axis=0)]
move(m["labels"])
for lv in sorted({p[4] for p in m["places"]}): move([p for p in m["places"] if p[4] == lv])
cur = json.load(open(new + "/atlas.json")); cur["labels"], cur["places"] = m["labels"], m["places"]
json.dump(cur, open(new + "/atlas.json", "w")); print("carried", len(m["labels"]), len(m["places"]))
