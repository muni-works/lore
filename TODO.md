# LORE — Implementation Plan

Build order follows the data flow: collect → embed → link → synth → filter → export → serve.

## Phase 1: Foundation
- [x] lore-core — types and data model
- [x] lore-db — SQLite schema, CRUD, FTS5, embedding storage
- [x] lore-cli — skeleton with `lore stats`
- [x] lore-db — FTS5 sync triggers (auto-index on insert)
- [x] lore-db — bulk insert transaction wrapper
- [x] lore-db — WAL mode, random_article, slugs_without_embeddings, entity CRUD
- [x] lore-cli — GTOK export (gaia-tokenizer BPE, rayon parallel)
- [x] lore-cli — corpus directory export (gaia-compatible .txt files)

## Phase 2: Collection (15 collectors)
- [x] lore-collect — collector trait + common utilities (clean, slug, unique_slug)
- [x] lore-collect — arXiv (OAI-PMH, title + abstract extraction, rate limiting)
- [x] lore-collect — import existing corpus (~/.gaia/corpus/)
- [x] lore-collect — FineWeb-Edu (HuggingFace rows API, edu score + STEM filter; needs HF_TOKEN)
- [x] lore-collect — Wikipedia (XML dump parser, 6.5M articles from 25M pages)
- [x] lore-collect — S2ORC (Semantic Scholar API, 10 STEM fields; needs S2_API_KEY)
- [x] lore-collect — USPTO patents (PatentsView API v2, CPC filter; needs PATENTSVIEW_API_KEY)
- [x] lore-collect — OpenStax textbooks (archive API)
- [x] lore-collect — OEIS (394k integer sequences, gz bulk download)
- [x] lore-collect — Project Gutenberg (Gutendex API, 10 STEM topics)
- [x] lore-collect — GitHub CAD files (OpenSCAD + CadQuery; needs GITHUB_TOKEN)
- [x] lore-collect — Stack Exchange (8 STEM sites, top-voted Q&A)
- [x] lore-collect — MIT OCW (sitemap + course pages, 8 departments)
- [x] lore-collect — AskNature (biomimicry strategy profiles)
- [x] lore-collect — Thingiverse (3D model descriptions; needs THINGIVERSE_TOKEN)

## Phase 3: Embeddings & Links
- [x] lore-embed — OllamaEmbedder (nomic-embed-text, 768-dim)
- [x] lore-embed — batch embed pipeline (embed_missing)
- [x] lore-embed — KNN similarity search (brute-force cosine)
- [x] lore-embed — dedup detection (find_near_duplicates)
- [x] lore-cli — `lore link` (auto-generate see-also from embedding KNN)
- [x] lore-db — entity CRUD + article_entities junction
- [x] lore-filter — entity extraction (keyword-based, 81 STEM entities)
- [x] lore-filter — entity co-occurrence graph (390k edges)

## Phase 4: Synthesis
- [x] lore-synth — constitution loader (inject into all prompts)
- [x] lore-synth — Claude API client (with rate limiting + retry)
- [x] lore-synth — compressed: NREM rewrites of raw articles
- [x] lore-synth — dreamed: cross-domain synthesis from embedding KNN pairs
- [x] lore-synth — leveled: multi-complexity rewrites (intro/intermediate/expert)
- [x] lore-synth — auto-link generated articles to parents

## Phase 5: Filtering
- [x] lore-filter — quality scoring (heuristic: length, structure, STEM indicators)
- [x] lore-filter — domain classifier (keyword-based, 10 STEM domains)
- [x] lore-filter — semantic dedup pass (`lore filter dedup`, cosine threshold, marks quality→0.0)

## Phase 6: Export & Serve
- [x] lore-cli — `lore export --format jsonl` for HuggingFace
- [x] lore-cli — `lore export --format txt` for plain text
- [x] lore-web — axum dev server (article pages, search, JSON API, random)
- [x] lore-web — static site generator (`lore publish`)
- [x] lore-web — HTML templates (article page, index, search)
- [x] lore-web — RSS feed generation
- [x] lore-cli — all subcommands wired up (collect, embed, filter, link, synth, export, serve, publish, stats)
- [x] lore-cli — `lore export --format gtok` with stage/quality filtering

## Phase 7: Gaia Integration
- [x] lore export --format gtok produces GTOK v2 cache directly compatible with gaia's MappedTokenDataset
- [x] gaia training config — train_125m_lore_v10.toml points at lore-exported corpus
- [x] Source re-attribution — removed "gaia" source, split 439k articles to true sources
- [x] Semantic dedup — 15,219 duplicates marked via LSH + cosine similarity
- [x] First synthesis run — 12,187 articles (11k compressed, 1.2k leveled) via `scripts/synthesize.sh`
- [ ] (future) mix ratios when compressed/dreamed/leveled stages are populated
- [ ] (future) dreamed synthesis from embedding KNN pairs

## Post-Collection Pipeline
After all collectors finish:
1. [x] `lore filter quality` — scored 396,676 + 12,867 synthesized articles
2. [x] `lore filter domains` — classified 2,093 + 956 synthesized articles
3. [x] `lore export --format gtok -o ~/.gaia/lore-corpus/.corpus.tokens` — 5.744B tokens, 22GB
4. [x] GTOK v12 re-export with synthesized articles — 5.80B tokens, 22GB
