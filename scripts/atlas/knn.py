"""Exact cosine kNN over the whole vec store on the GPU.

int8 vectors x int8 vectors on tensor cores (torch._int_mm), divided by the
database norms; the per-row scale cancels under cosine. Database blocks stay on
the GPU one at a time; every query streams past each block; a running top-k for
all N queries lives on the GPU.

  python knn.py --vec ~/code/lore/data/vec --k 16 --out out7/knn
writes knn_idx.i32 (N x k, self excluded) and knn_cos.f16.
"""
import argparse, json, os, time
import numpy as np, torch

ap = argparse.ArgumentParser()
ap.add_argument("--vec", required=True); ap.add_argument("--out", required=True)
ap.add_argument("--k", type=int, default=16); ap.add_argument("--n", type=int, default=0, help="first n rows only (testing)")
ap.add_argument("--db-block", type=int, default=1 << 21); ap.add_argument("--q", type=int, default=2048); ap.add_argument("--tile", type=int, default=1 << 17)
a = ap.parse_args()
t0 = time.time(); log = lambda *x: print(f"[{time.time()-t0:6.0f}s]", *x, flush=True)
D = json.load(open(os.path.join(a.vec, "meta.json")))["dims"]
N = os.path.getsize(os.path.join(a.vec, "ids.u32")) // 4
if a.n: N = min(N, a.n)
i8 = np.memmap(os.path.join(a.vec, "i8.bin"), dtype=np.int8, mode="r", shape=(N, D))
dev = torch.device("cuda"); K = a.k + 1
torch.cuda.set_per_process_memory_fraction(9 * 2**30 / torch.cuda.get_device_properties(0).total_memory)
log("rows", N, "dims", D)
# host copy, pinned, so query chunks stream fast
X = torch.empty((N, D), dtype=torch.int8).pin_memory()
for s in range(0, N, 1 << 20): X[s:s + (1 << 20)] = torch.from_numpy(np.ascontiguousarray(i8[s:s + (1 << 20)]))
inv = torch.empty(N, dtype=torch.float32)
for s in range(0, N, 1 << 20): inv[s:s + (1 << 20)] = 1.0 / (X[s:s + (1 << 20)].float().norm(dim=1) + 1e-6)
inv_g = inv.to(dev)
log("loaded")
best_v = torch.full((N, K), -2.0, dtype=torch.float16, device=dev)
best_i = torch.full((N, K), -1, dtype=torch.int32, device=dev)
ev = 0
for b0 in range(0, N, a.db_block):
    b1 = min(N, b0 + a.db_block)
    B = X[b0:b1].to(dev, non_blocking=True)
    pad = (-B.shape[0]) % 8
    if pad: B = torch.cat([B, torch.zeros((pad, D), dtype=torch.int8, device=dev)])
    Bt = B  # row-major (n, D): its .t() is the column-major (D, n) _int_mm wants
    binv = torch.cat([inv_g[b0:b1], torch.zeros(pad, device=dev)])
    for q0 in range(0, N, a.q):
        q1 = min(N, q0 + a.q)
        Q = X[q0:q1].to(dev, non_blocking=True)
        qp = (-Q.shape[0]) % 8
        if qp or Q.shape[0] <= 16: Q = torch.cat([Q, torch.zeros((max(qp, 24 - Q.shape[0]) if Q.shape[0] <= 16 else qp, D), dtype=torch.int8, device=dev)])
        cv, ci = [best_v[q0:q1]], [best_i[q0:q1]]
        for t0_ in range(0, B.shape[0], a.tile):
            t1_ = min(B.shape[0], t0_ + a.tile)
            S = torch._int_mm(Q, Bt[t0_:t1_].t())[: q1 - q0]           # (q, tile) int32
            S = S.float().mul_(binv[t0_:t1_]).mul_(inv_g[q0:q1, None])   # true cosine
            v, i = S.topk(K, dim=1)
            cv.append(v.half()); ci.append((i + (b0 + t0_)).int())
        V = torch.cat(cv, 1); I = torch.cat(ci, 1)
        v, j = V.topk(K, dim=1)
        best_v[q0:q1] = v; best_i[q0:q1] = torch.gather(I, 1, j)
        ev += 1
        if ev % 500 == 0: log(f"block {b0//a.db_block+1}/{(N+a.db_block-1)//a.db_block} q {q1}/{N}", f"{torch.cuda.max_memory_allocated()/2**30:.2f}GB")
    del B, Bt
log("done search; peak GPU", f"{torch.cuda.max_memory_allocated()/2**30:.2f}GB")
# drop self (the row itself, usually first); keep k
I = best_i.cpu().numpy(); V = best_v.float().cpu().numpy()
rows = np.arange(N)[:, None]
self_ = I == rows
keep = np.argsort(self_, axis=1, kind="stable")[:, :a.k]          # non-self first, order kept
I = np.take_along_axis(I, keep, 1); V = np.take_along_axis(V, keep, 1)
os.makedirs(a.out, exist_ok=True)
I.astype("<i4").tofile(os.path.join(a.out, "knn_idx.i32")); V.astype("<f2").tofile(os.path.join(a.out, "knn_cos.f16"))
json.dump({"n": N, "k": a.k, "dims": D}, open(os.path.join(a.out, "knn.json"), "w"))
log("wrote", a.out)
