# lore roadmap

where things stand (2026-12-10) and what comes next, roughly in priority order.

## shipped recently
- **atlas**:
  - a 3d umap map of all 10.7M articles on the landing page
  - search: results beside a map, with neighbour dots
  - article pages: a map and a ring view
  - llm-named regions and places (`scripts/atlas/name.py`)
  - the marker shows true neighbours
- **wikipedia links**: `links.db` holds 190M links, plus refs, categories, sections and page meta. the reader uses it for inline links, hover/tap previews, related (links + meaning), linked from, and sources.
- **images**: `images.db` has 8.0M images over 3.2M articles. they show as inline figures, a gallery and a lightbox, hotlinked from wikimedia.
- **search** (mrr@10 on the 87-query eval in `eval/`: 0.636 → 0.916):
  - in-degree prior (`rank.db`)
  - title/exact boosts
  - source weights
  - redirects as aliases (`aliases.db`)
  - question rewriting
  - pagination
- **headings**: glued and merged headings are repaired at render time, using the sections in `links.db`.

## next

### 1. gpu stability (tang-embed)
the 3090 is shared (tang-dm, comfyui, broca, tang-embed, …) and oversubscribed. tang-embed's worker died on cuda oom once (2026-12-10 13:22). the server stayed up but stopped answering, so search silently fell back to keyword only.
- reserve or cap tang-embed's memory, or restart the worker (or the service) when it dies
- health check on `/v1/embeddings`, with an alert
- throughput is ~200/s at ~150 tokens per input, and `TANG_KV_SLOTS=1` looks like the bottleneck. either process a whole request in one gpu pass or allow more slots. a traced bench (`~/code/tang-embed-otel`) would show where the time goes.

### 2. atlas v2
- run gpu umap (cuml, batched nn-descent) on all 10.7M points directly, instead of fitting a 565k sample and placing the rest. seed it from the previous layout for stability.
- tiles: an overview of ~1–2M points, sampled per source by √size so small sources stay visible, with detail loaded per tile on zoom
- hierarchical cluster naming at every zoom level (toponymy-style), building on `name.py`
- needs the gpu, so it comes after 1

### 3. search, next round
- run the eval automatically on every search pr: build the pr and main, serve both, and post the diff as a pr comment
- spelling suggestions for zero/low-hit queries, using trigrams over titles
- a reranker over the top ~50 (qwen3-reranker-0.6b on tang). needs gpu room.
- porter stemming would need an fts rebuild. aliases + semantic search may make it unnecessary.

### 4. atlas as navigation
- walk mode: hop from neighbour to neighbour
- reading history shown as a trail on the map
- "near here, unread"

### 5. offline images
- mirror ~330px thumbnails for the most-linked ~500k articles (by `rank.db` in-degree), so popular pages work without wikimedia. hotlink the rest.
- store author and licence from the commons api, and show a credit line
- skip enwiki-local non-free files

### 6. housekeeping
- a scripted deploy: build on mew, restart lore-wiki, run a smoke check
- remove stale worktrees, per-branch target dirs and old atlas copies

### 7. article typography
wikipedia's article pages still read better than lore's. notes to follow.
