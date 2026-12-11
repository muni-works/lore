"""Frame a raw layout like build.py does, after aligning it to the previous atlas
(similarity Procrustes on a sample), and write a new atlas dir's ids.u32 / xyz.u16.
  python frame.py --layout out7/layout.f32 --prev out6 --out out7
"""
import argparse, json, os, shutil, numpy as np
ap = argparse.ArgumentParser(); ap.add_argument("--layout"); ap.add_argument("--prev"); ap.add_argument("--out"); a = ap.parse_args()
prev = np.fromfile(os.path.join(a.prev, "xyz.u16"), dtype="<u2").reshape(-1, 3).astype(np.float32) / 32767.5 - 1
N = len(prev); P = np.fromfile(a.layout, dtype=np.float32).reshape(-1, 3)[:N].astype(np.float64)
rng = np.random.default_rng(1); s = rng.choice(N, 400000, replace=False)
A, B = P[s] - P[s].mean(0), prev[s] - prev[s].mean(0)
u, sig, vt = np.linalg.svd(A.T @ B); R = u @ vt; k = sig.sum() / (A ** 2).sum()
Q = (P - P[s].mean(0)) @ R * k + prev[s].mean(0)
v = Q - np.median(Q[::20], axis=0); r = np.linalg.norm(v, axis=1) + 1e-9; Rr = np.percentile(r[::20], 94)
r2 = np.where(r > Rr, Rr + (r - Rr) * 0.05, r); U = v * (r2 / r)[:, None] / r2.max()
os.makedirs(a.out, exist_ok=True)
np.round((np.clip(U, -1, 1) * 0.5 + 0.5) * 65535).astype("<u2").tofile(os.path.join(a.out, "xyz.u16"))
for f in ("ids.u32", "src.u8"):
    if os.path.exists(os.path.join(a.prev, f)): shutil.copyfile(os.path.join(a.prev, f), os.path.join(a.out, f))
d = np.linalg.norm(U - prev, axis=1)
print(json.dumps({"displacement_vs_prev": {"median": float(np.median(d)), "p90": float(np.percentile(d, 90)), "unit": "map units, map spans -1..1"}}))
