"""Layout quality on one fixed sample: kNN preservation (exact 512-d cosine neighbours vs 3D
neighbours over all points) and trustworthiness on a 20k subsample.
  python metrics.py --knn out7/knn --vec ~/code/lore/data/vec --atlas out6 out7
"""
import argparse, json, os, numpy as np, cupy as cp
from cuml.neighbors import NearestNeighbors
from cuml.metrics import trustworthiness
ap = argparse.ArgumentParser(); ap.add_argument("--knn"); ap.add_argument("--vec"); ap.add_argument("--atlas", nargs="+"); ap.add_argument("--k", type=int, default=15)
a = ap.parse_args()
m = json.load(open(os.path.join(a.knn, "knn.json"))); N, K = m["n"], m["k"]
I = np.fromfile(os.path.join(a.knn, "knn_idx.i32"), dtype="<i4").reshape(-1, K)
rng = np.random.default_rng(42); q = rng.choice(N, 20000, replace=False)
hi = I[q, :a.k]
i8 = np.memmap(os.path.join(a.vec, "i8.bin"), dtype=np.int8, mode="r", shape=(N, m["dims"]))
Xs = i8[np.sort(q)].astype(np.float32); Xs /= np.linalg.norm(Xs, axis=1, keepdims=True)
# out6's fitted rows (build.py: rng 7, 80k per source), to split fitted from placed
src = np.fromfile(os.path.join(a.atlas[0], "src.u8"), dtype=np.uint8) if os.path.exists(os.path.join(a.atlas[0], "src.u8")) else None
fitted = None
if src is not None:
    r7 = np.random.default_rng(7); fitted = np.zeros(N, bool)
    for i in range(int(src.max()) + 1):
        rows = np.flatnonzero(src == i); fitted[r7.choice(rows, min(len(rows), 80000), replace=False)] = True
out = {}
for d in a.atlas:
    U = np.fromfile(os.path.join(d, "xyz.u16"), dtype="<u2").reshape(-1, 3)[:N].astype(np.float32) / 32767.5 - 1
    nn = NearestNeighbors(n_neighbors=a.k + 1).fit(U); lo = cp.asnumpy(nn.kneighbors(U[q], return_distance=False))
    lo = np.array([[x for x in row if x != qq][:a.k] for row, qq in zip(lo, q)])
    pres = np.array([len(set(h) & set(l)) / a.k for h, l in zip(hi, lo)])
    r = {"knn_preservation@%d" % a.k: round(float(pres.mean()), 4),
         "trustworthiness@%d_20k" % a.k: round(float(trustworthiness(Xs, U[np.sort(q)], n_neighbors=a.k, metric="cosine" if False else "euclidean")), 4)}
    if fitted is not None:
        r["preservation_on_out6_fitted_rows"] = round(float(pres[fitted[q]].mean()), 4); r["preservation_on_out6_placed_rows"] = round(float(pres[~fitted[q]].mean()), 4)
    out[d] = r; print(d, r, flush=True)
json.dump(out, open("metrics.json", "w"), indent=1)
