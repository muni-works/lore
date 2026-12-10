"""Move region centres to a new layout: each region keeps the points it held in the old one.
  python recentre.py NEW_ATLAS OLD_ATLAS"""
import json, sys, numpy as np
from scipy.spatial import cKDTree
m = json.load(open(sys.argv[1] + "/atlas.json"))
u6 = np.fromfile(sys.argv[2] + "/xyz.u16", dtype="<u2").reshape(-1, 3)[::10].astype(np.float32) / 32767.5 - 1
u7 = np.fromfile(sys.argv[1] + "/xyz.u16", dtype="<u2").reshape(-1, 3)[::10].astype(np.float32) / 32767.5 - 1
own = cKDTree(np.array([l[1:4] for l in m["labels"]])).query(u6)[1]
for i, l in enumerate(m["labels"]):
    l[1:4] = [round(float(x), 4) for x in np.median(u7[own == i], axis=0)]
m["places"] = []; json.dump(m, open(sys.argv[1] + "/atlas.json", "w")); print("recentred", len(m["labels"]))
