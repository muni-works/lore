# Lore Development Journal

## 2026-03-18 — First synthesis run (12k articles)

### Synthesis pipeline
Built `scripts/synthesize.sh` — batch synthesis via `claude -p` (Claude Code Max CLI). Pipes articles through stdin with `===ARTICLE_START===` / `===ARTICLE_END===` delimiters, parses output with regex, writes back to SQLite.

Architecture: Python export → bash orchestrator → 3 parallel workers → Python parser → DB insert. Resumable (queue/done file tracking), exponential backoff on errors.

### Results (zero errors across entire run)
| Phase | Articles | Time |
|-------|----------|------|
| compressed | 9,988 | ~7.5 hrs |
| leveled-intro | 1,135 | ~55 min |
| leveled-intermediate | 45 | ~3 min |
| leveled-expert | 78 | ~5 min |
| **total** | **12,187** | **~8.5 hrs** |

Intermediate/expert phases had fewer articles because only STEM-tagged articles without existing leveled versions were queued (most articles lacked domain tags). Compressed phase processed all quality > 0.3 articles.

### Data quality
- **ArXiv/StackExchange compressed**: Excellent — equations preserved, dense textbook-quality paragraphs
- **Leveled-intro**: Good accessible rewrites with analogies ("supercapacitors are like tiny power banks")
- **Domain classifier false positives**: ~47% of compressed articles tagged as STEM, but keyword classifier over-matches (e.g. "1949 Plymouth" tagged as `["materials","mathematics"]`). Future: improve classifier or use embeddings for domain detection.
- **STEM-first ordering**: Fixed export query midway to prioritize domain-tagged articles with `CASE WHEN domains IS NOT NULL` ordering. Leveled phases got genuine STEM content.

### Post-synthesis pipeline
- `lore filter quality` — scored 12,867 new articles
- `lore filter domains` — classified 956 new articles
- GTOK v12 export — in progress (re-exporting full corpus with synthetic articles)

### Corpus state
```
total:        10,676,525
raw:          10,664,338
compressed:   11,033
leveled:      1,154
dreamed:      0
embeddings:   1,104,340
```

### Known issues
- `ORDER BY RANDOM()` on 10M row table is too slow for sampling — use rowid ranges instead
- GTOK export locks DB for ~80 min — use WAL snapshot copy for concurrent reads
- OCW raw content has HTML artifacts (nav chrome, metadata) — needs better extraction

---

## 2026-03-17 (evening) — Post-collection pipeline & GTOK v11 export

### Pipeline runs
- **Quality scoring**: 396,676 new articles scored in ~33 seconds (batched rowid-cursor pagination)
- **Domain classification**: 2,093 new articles classified (OCW + Gutenberg)

### GTOK v11 export
Exported full corpus: **5.744B tokens, 22GB**, BPE vocab 33504. 5.6× the previous 1.02B token export. Compatible with gaia's `MappedTokenDataset::from_cache()`.

Fixed tokenizer hang: BPE encoder stuck in pathological merge loop on very large articles in the last batch (~3,600 articles of 10.66M = 0.03% loss). Added 500KB body cap to prevent future hangs. Fixed GTOK header token count manually after killing stuck process.

### FineWeb-Edu collector
- Fixed UTF-8 panic in `extract_title()` — raw byte slicing at index 77 landed inside a multi-byte `—` character. Fixed with `floor_char_boundary()`.
- HF rows API heavily rate-limited (429s after ~40 requests even with auth token). Got 680 articles before stopping. Increased retry tolerance (5→20) and request delay (500ms→3s).
- Attempted parquet download approach but HF shards are 2.1GB each. No pyarrow available.
- 680 STEM-filtered articles collected (edu score ≥ 3.0, keyword filter).

### Corpus state
```
total:        10,664,338
embeddings:   1,104,340

wikipedia       6,496,721
patent          3,218,055
oeis              393,922
openalex          310,682
s2orc              67,669
materials-project  61,008
nasa               60,251
arxiv              35,234
stackexchange       9,810
nist                7,321
ocw                 2,148
fineweb-edu           680
gutenberg             606
openstax              231
```

### Bugs fixed
1. `extract_title()` UTF-8 boundary panic on multi-byte chars — `floor_char_boundary()`
2. GTOK export tokenizer hang on pathological BPE input — 500KB body cap
3. GTOK header token count not written (process killed) — fixed manually with Python

---

## 2026-03-17 — Corpus expansion & pipeline hardening

### Source re-attribution
Removed `Source::Gaia` — lore is gaia's corpus, not the other way around. Re-attributed 439k articles by slug pattern:
- `w+digits` → OpenAlex (310k)
- `mp-*` → Materials Project (61k)
- `11+ digit slugs` → NASA (60k)
- descriptive slugs → NIST (7.3k)

Zero gaia articles remain in the database.

### New collectors (7 built, all integrated)
| Collector | Source | Method | Result |
|-----------|--------|--------|--------|
| OEIS | oeis.org | stripped.gz + names.gz bulk download | 393,922 sequences |
| Gutenberg | gutendex.com | API, 10 STEM topics | 606 books (network errors cut short) |
| AskNature | asknature.org | WordPress REST API | 0 (403 Forbidden — API blocked) |
| MIT OCW | ocw.mit.edu | sitemap + course pages | running (~156 so far of 769 courses) |
| Stack Exchange | SE API v2.3 | 8 STEM sites, top-voted Q&A | pending |
| GitHub CAD | GitHub search API | OpenSCAD + CadQuery files | pending (needs GITHUB_TOKEN) |
| Thingiverse | Thingiverse API | engineering search terms | skipped (needs THINGIVERSE_TOKEN) |

### Semantic dedup
LSH-based dedup (4 rounds x 16 planes, exact cosine on candidates): 15,219 duplicates marked with quality=0.0.

### Pipeline improvements
- `lore stats` now shows source breakdown and embedding count
- Quality scorer refactored to batched rowid-cursor pagination (prevents OOM on large datasets)
- Domain classifier refactored to batched rowid-cursor pagination
- Web API stats endpoint now returns `by_source` and `embeddings` count
- Added proper `Source` enum variants: `Gutenberg`, `Ocw`, `AskNature`, `Github`, `Thingiverse`
- Removed all compiler warnings (12 fixed)

### Corpus state
```
total:        10,661,510
embeddings:   1,104,340

wikipedia       6,496,721
patent          3,218,055
oeis              393,922
openalex          310,682
s2orc              67,669
materials-project  61,008
nasa               60,251
arxiv              35,234
stackexchange       9,810
nist                7,321
gutenberg             606
openstax              231
```

### GTOK export
1.02B tokens, 3.8GB, BPE vocab 33504. Compatible with gaia's `MappedTokenDataset::from_cache()`. Training config at `~/code/gaia/examples/train_125m_lore_v10.toml`.

### Remaining work
1. Wait for OCW + StackExchange + GitHub collectors to finish
2. Run `lore filter quality` on new articles (~394k OEIS + new collector articles)
3. Run `lore filter domains` on new articles
4. Re-export GTOK with updated corpus
5. API keys still needed: GITHUB_TOKEN, STACKEXCHANGE_KEY, THINGIVERSE_TOKEN, HF_TOKEN, S2_API_KEY, PATENTSVIEW_API_KEY

### Notes
- SQLite WAL mode allows concurrent reads but not concurrent writes — collectors must run sequentially
- Gutendex API has a 1s rate limit per book download; got 606 books from "science" topic before network errors killed remaining topics
- AskNature blocked API access (403) — may need to use a different approach (direct page scraping)
- OEIS articles are very short (~50-100 chars body) — quality scorer will assign low scores, but they're valuable math training data. Consider not using min_quality filter on export, or setting it very low.

---

## 2026-03-16 — Initial corpus build

### Foundation (Phases 1-6)
Built the 8-crate Rust workspace from scratch:
- **lore-core**: Article, Entity, Source, Stage types
- **lore-db**: SQLite with WAL, FTS5, embedding storage, bulk operations
- **lore-collect**: Collector trait + 8 initial collectors (arxiv, import, wikipedia, s2orc, openstax, patent, fineweb-edu, oeis)
- **lore-embed**: OllamaEmbedder + TEI backend, batch pipeline, KNN similarity
- **lore-filter**: Quality scoring, domain classification, entity extraction (81 entities), semantic dedup
- **lore-synth**: Claude API client, compressed/dreamed/leveled synthesis
- **lore-web**: Axum dev server + static site generator
- **lore-cli**: All subcommands wired up

### Imported existing corpus
~10.27M articles from ~/.gaia/corpus/ (wikipedia 6.5M, patent 3.2M, openalex 310k, s2orc 68k, nasa 60k, materials-project 61k, arxiv 35k, stackexchange 10k, nist 7k, openstax 231).

### Embeddings
1.1M articles embedded with nomic-embed-text (768-dim) via ollama, then switched to TEI for 5-10x throughput.

### Quality & filtering
Scored all articles, classified into 10 STEM domains, extracted entities, built knowledge graph (390k co-occurrence edges).

### Gaia integration
GTOK v2 export produces binary token cache directly loadable by gaia's `MappedTokenDataset`. Training config created.
