#!/usr/bin/env python3
"""search eval for lore: hits any base url's /api/search with a gold set.

  run:     scripts/search_eval.py run --base http://localhost:8080 [--out eval/run.json]
  compare: scripts/search_eval.py compare eval/baseline-2026-12-10.json eval/run.json

gold format (eval/search_gold.jsonl), one object per line:
  {"q": "mitochondria", "cat": "plural", "rel": {"mitochondrion": 3}}
grades: 3 = the answer, 2 = good alternative, 1 = acceptable. a hit is any
graded slug. stdlib only.
"""
import argparse, json, math, os, sys, time, urllib.parse, urllib.request
from datetime import date

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_GOLD = os.path.join(HERE, "..", "eval", "search_gold.jsonl")


def load_gold(path):
    with open(path) as f:
        return [json.loads(l) for l in f if l.strip() and not l.startswith("//")]


def fetch(base, q, extra, timeout):
    params = {"q": q, **extra}
    url = base.rstrip("/") + "/api/search?" + urllib.parse.urlencode(params)
    t = time.time()
    with urllib.request.urlopen(url, timeout=timeout) as r:
        hits = json.load(r)
    return [h["slug"] for h in (hits or [])], time.time() - t


def metrics(ranked, rel):
    first = next((i for i, s in enumerate(ranked) if s in rel), None)
    rr = 1.0 / (first + 1) if first is not None and first < 10 else 0.0
    dcg = sum((2 ** rel.get(s, 0) - 1) / math.log2(i + 2) for i, s in enumerate(ranked[:10]))
    ideal = sorted(rel.values(), reverse=True)[:10]
    idcg = sum((2 ** g - 1) / math.log2(i + 2) for i, g in enumerate(ideal))
    rec = lambda k: len(set(ranked[:k]) & set(rel)) / len(rel)
    return {
        "rank": (first + 1) if first is not None else None,
        "rr10": rr,
        "ndcg10": dcg / idcg if idcg else 0.0,
        "recall10": rec(10),
        "recall30": rec(30),
    }


KEYS = ["rr10", "ndcg10", "recall10", "recall30"]


def aggregate(rows):
    n = len(rows) or 1
    agg = {"mrr10" if k == "rr10" else k: sum(r[k] for r in rows) / n for k in KEYS}
    agg["n"] = len(rows)
    agg["top1"] = sum(1 for r in rows if r["rank"] == 1) / n
    agg["errors"] = sum(1 for r in rows if r.get("error"))
    return agg


def index_info(path):
    if not path:
        return None
    ids = os.path.join(path, "ids.u32")
    try:
        meta = json.load(open(os.path.join(path, "meta.json")))
    except OSError:
        meta = {}
    return {"vectors": os.path.getsize(ids) // 4 if os.path.exists(ids) else None, **meta}


def cmd_run(a):
    gold = load_gold(a.gold)
    extra = dict(kv.split("=", 1) for kv in a.param)
    rows = []
    for g in gold:
        ranked, dt, err = [], 0.0, None
        for attempt in range(a.retries + 1):
            try:
                ranked, dt = fetch(a.base, g["q"], extra, a.timeout)
                err = None
                break
            except Exception as e:  # retry, then score as a miss
                err = str(e)
                time.sleep(1)
        m = metrics(ranked, g["rel"])
        rows.append({"q": g["q"], "cat": g.get("cat"), **m, "top5": ranked[:5],
                     "ms": round(dt * 1000), **({"error": err} if err else {})})
        if not a.quiet:
            r = m["rank"] or "-"
            print(f"{str(r):>3}  {g['q'][:40]:<40}  {', '.join(ranked[:3])}", file=sys.stderr)
    cats = sorted({r["cat"] for r in rows if r["cat"]})
    out = {
        "base": a.base,
        "label": a.label,
        "date": date.today().isoformat(),
        "params": extra,
        "index": index_info(a.vec_dir),
        "overall": aggregate(rows),
        "by_cat": {c: aggregate([r for r in rows if r["cat"] == c]) for c in cats},
        "queries": rows,
    }
    print_summary(out)
    if a.out:
        with open(a.out, "w") as f:
            json.dump(out, f, indent=1)
            f.write("\n")
        print(f"wrote {a.out}", file=sys.stderr)


def fmt(agg):
    return (f"mrr@10 {agg['mrr10']:.3f}  ndcg@10 {agg['ndcg10']:.3f}  top1 {agg['top1']:.2f}  "
            f"r@10 {agg['recall10']:.3f}  r@30 {agg['recall30']:.3f}  (n={agg['n']})")


def print_summary(run):
    print(f"# {run.get('label') or run['base']}  {run['date']}  index={run.get('index')}")
    print(f"overall   {fmt(run['overall'])}")
    for c, agg in run["by_cat"].items():
        print(f"{c:<9} {fmt(agg)}")


def cmd_compare(a):
    A, B = json.load(open(a.a)), json.load(open(a.b))
    print_summary(A)
    print_summary(B)
    print("\ndelta     " + "  ".join(
        f"{k} {B['overall'][k] - A['overall'][k]:+.3f}" for k in ["mrr10", "ndcg10", "top1", "recall10", "recall30"]))
    for c in B["by_cat"]:
        if c in A["by_cat"]:
            print(f"  {c:<9} mrr {B['by_cat'][c]['mrr10'] - A['by_cat'][c]['mrr10']:+.3f}  "
                  f"ndcg {B['by_cat'][c]['ndcg10'] - A['by_cat'][c]['ndcg10']:+.3f}")
    ia = {r["q"]: r for r in A["queries"]}
    diffs = []
    for r in B["queries"]:
        o = ia.get(r["q"])
        if o:
            diffs.append((r["ndcg10"] - o["ndcg10"], o, r))
    rk = lambda x: str(x["rank"]) if x["rank"] else "-"
    changed = [d for d in diffs if abs(d[0]) > 1e-9 or d[1]["rank"] != d[2]["rank"]]
    print(f"\n## per-query changes ({len(changed)}/{len(diffs)})")
    print(f"{'Δndcg':>7}  {'rank':>9}  query")
    for d, o, r in sorted(changed, key=lambda x: x[0]):
        print(f"{d:+7.3f}  {rk(o):>4}→{rk(r):<4}  {r['q']}")
    worst = [x for x in sorted(diffs, key=lambda x: x[0]) if x[0] < 0][: a.worst]
    print(f"\n## worst regressions")
    for d, o, r in worst:
        print(f"{d:+.3f}  {r['q']}\n   was: {', '.join(o['top5'])}\n   now: {', '.join(r['top5'])}")
    if not worst:
        print("none")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--base", default="http://localhost:8080")
    r.add_argument("--gold", default=DEFAULT_GOLD)
    r.add_argument("--out")
    r.add_argument("--label")
    r.add_argument("--param", action="append", default=[], help="extra query param k=v")
    r.add_argument("--vec-dir", help="vec index dir; records vector count in the output")
    r.add_argument("--timeout", type=float, default=30)
    r.add_argument("--retries", type=int, default=2)
    r.add_argument("--quiet", action="store_true")
    c = sub.add_parser("compare")
    c.add_argument("a")
    c.add_argument("b")
    c.add_argument("--worst", type=int, default=10)
    a = p.parse_args()
    (cmd_run if a.cmd == "run" else cmd_compare)(a)


if __name__ == "__main__":
    main()
