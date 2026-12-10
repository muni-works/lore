"""Full UMAP layout on the GPU from a precomputed exact kNN, seeded from the previous atlas.

  python layout.py --knn out7/knn --prev out6 --k 15 --out out7/layout.f32
"""
import argparse, json, os, time
import numpy as np, cupy as cp, rmm
ap = argparse.ArgumentParser()
ap.add_argument("--knn", required=True); ap.add_argument("--prev", required=True); ap.add_argument("--out", required=True)
ap.add_argument("--k", type=int, default=15); ap.add_argument("--n", type=int, default=0)
ap.add_argument("--epochs", type=int, default=120); ap.add_argument("--alpha", type=float, default=0.5)
ap.add_argument("--min-dist", type=float, default=0.15)
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:6.0f}s]", *x, flush=True)
rmm.reinitialize(pool_allocator=False, managed_memory=False)
from cuml.manifold.simpl_set import fuzzy_simplicial_set, simplicial_set_embedding
from cuml.manifold.umap import find_ab_params
m = json.load(open(os.path.join(a.knn, "knn.json"))); N, K = m["n"], m["k"]
if a.n: N = min(N, a.n)
I = np.fromfile(os.path.join(a.knn, "knn_idx.i32"), dtype="<i4").reshape(-1, K)[:N, :a.k]
C = np.fromfile(os.path.join(a.knn, "knn_cos.f16"), dtype="<f2").reshape(-1, K)[:N, :a.k].astype(np.float32)
if a.n: I = np.where(I < N, I, np.arange(N)[:, None])     # pilot: edges leaving the subset point home (weight drops out)
# umap expects self as first neighbour at distance 0
I = np.hstack([np.arange(N, dtype=np.int32)[:, None], I]).astype(np.int64)
D = np.hstack([np.zeros((N, 1), np.float32), np.clip(1 - C, 0, 2)])
prev = np.fromfile(os.path.join(a.prev, "xyz.u16"), dtype="<u2").reshape(-1, 3)[:N].astype(np.float32) / 32767.5 - 1
rng = np.random.default_rng(0)
init = (prev * 10 + rng.normal(0, 0.01, prev.shape)).astype(np.float32)   # umap's usual init range is ~[-10, 10]
log("loaded", N, "k", a.k)
dummy = cp.asarray(init)
G = fuzzy_simplicial_set(dummy, a.k + 1, random_state=1, metric="cosine", knn_indices=cp.asarray(I), knn_dists=cp.asarray(D))
del I, D
log("graph nnz", G.nnz, f"pool {cp.get_default_memory_pool().used_bytes()/2**30:.2f}GB")
A, B = find_ab_params(1.0, a.min_dist)
E = simplicial_set_embedding(dummy, G, n_components=3, initial_alpha=a.alpha, a=A, b=B, n_epochs=a.epochs, init=init, random_state=None, metric="cosine")
E = cp.asnumpy(cp.asarray(E)).astype(np.float32)
E.tofile(a.out); log("wrote", a.out, E.shape)
