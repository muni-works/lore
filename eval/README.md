# search eval

`search_gold.jsonl`: 87 queries across nav / plural / acronym / typo / question / tech / paper.
each has `rel`: slug → grade (3 = the answer, 2 = good alt, 1 = acceptable). all slugs verified against lore.db.

```bash
# score any server (prod, or a preview port)
scripts/search_eval.py run --base http://localhost:8091 --label my-branch --out /tmp/mine.json
# per-query diff + worst regressions vs the baseline
scripts/search_eval.py compare eval/baseline-2026-12-10-full.json /tmp/mine.json
```

metrics: mrr@10, ndcg@10 (graded), top1, recall@10/30. `--param k=v` passes extra query params,
`--vec-dir` records semantic index size (`baseline-2026-12-10.json` is mid vec-build at 10.35M vectors, before #19/#20; `baseline-2026-12-10-full.json` is the full 10.68M index on main f54a629, so compare against that one).
stdlib python only.
