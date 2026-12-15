# lore corpus pipeline

A brain-inspired STEM corpus. Collects real science, compresses it, dreams new connections, rewrites it at every level. Built to train [gaia](https://github.com/ecto/gaia).

```
10,676,525 articles · 5.8B tokens · 15 sources · 12,187 synthesized
```

```
                    arXiv  Wikipedia  OEIS  patents  S2ORC  ...
                       ↓       ↓       ↓      ↓       ↓
                    ┌──────────────────────────────────────┐
                    │           lore collect                │
                    └──────────────┬───────────────────────┘
                                   ↓
                    ┌──────────────────────────────────────┐
                    │     embed → link → filter → score     │
                    └──────────────┬───────────────────────┘
                                   ↓
          ┌────────────────────────┼────────────────────────┐
          ↓                        ↓                        ↓
    ┌───────────┐          ┌──────────────┐         ┌──────────────┐
    │ compressed │          │   dreamed    │         │   leveled    │
    │ distill to │          │ cross-domain │         │ intro →      │
    │ core facts │          │  KNN pairs   │         │ intermediate │
    │            │          │              │         │ → expert     │
    └───────────┘          └──────────────┘         └──────────────┘
          ↓                        ↓                        ↓
    ┌──────────────────────────────────────────────────────────────┐
    │                     SQLite + FTS5 + vec                       │
    └──────────────┬───────────────────────────┬───────────────────┘
                   ↓                           ↓
           GTOK → gaia train              lore publish
```

## Stages

Every article passes through cognitive stages inspired by how brains consolidate memory:

| Stage | What happens | Count |
|-------|-------------|-------|
| **raw** | Real documents: papers, textbooks, patents, Q&A, sequences | 10,664,338 |
| **compressed** | NREM-inspired distillation to core knowledge | 11,033 |
| **dreamed** | Cross-domain synthesis from embedding nearest neighbors | — |
| **leveled** | Same concepts at intro / intermediate / expert complexity | 1,154 |

## Sources

| Source | Articles | What |
|--------|----------|------|
| Wikipedia | 6,496,721 | Full XML dump, all articles |
| USPTO Patents | 3,218,055 | PatentsView API, CPC-filtered STEM |
| OEIS | 393,922 | Integer sequences, bulk download |
| OpenAlex | 310,682 | Open scholarly metadata |
| S2ORC | 67,669 | Semantic Scholar, 10 STEM fields |
| Materials Project | 61,008 | Computational materials data |
| NASA | 60,251 | Technical reports |
| arXiv | 35,234 | OAI-PMH, abstracts + metadata |
| Stack Exchange | 9,810 | 8 STEM sites, top-voted Q&A |
| NIST | 7,321 | Standards and reference data |
| MIT OCW | 2,148 | Course pages, 8 departments |
| FineWeb-Edu | 680 | HF dataset, edu score >= 3.0 |
| Gutenberg | 606 | STEM books |
| OpenStax | 231 | Open textbooks |

## Crates

| Crate | What it does |
|-------|--------------|
| **[`lore-core`](../crates/lore-core)** | `Article`, `Entity`, `Source`, `Stage` — the data model |
| **[`lore-db`](../crates/lore-db)** | SQLite with WAL, FTS5, embedding storage, bulk ops |
| **[`lore-collect`](../crates/lore-collect)** | 15 collectors behind a `Collector` trait |
| **[`lore-embed`](../crates/lore-embed)** | Ollama + TEI backends, batch pipeline, KNN similarity |
| **[`lore-filter`](../crates/lore-filter)** | Quality scoring, domain classification, entity extraction, semantic dedup |
| **[`lore-synth`](../crates/lore-synth)** | Claude API client, compressed/dreamed/leveled synthesis |
| **[`lore-query`](../crates/lore-query)** | Shared read side: hybrid search (FTS5 + vectors, RRF), articles at a reading level, related, random |
| **[`lore-web`](../crates/lore-web)** | Axum reader (wiki.pedersen.garden) + static site generator, rendering over `lore-query` |
| **[`lore-mcp`](../crates/lore-mcp)** | MCP server for local agents: `search`, `get_article`, `related`, `random` |
| **[`lore-cli`](../crates/lore-cli)** | Everything wired up: `collect`, `embed`, `filter`, `link`, `synth`, `export`, `serve`, `publish`, `stats` |

## What it looks like

**Raw** (arXiv, particle physics):
> This particle physics study investigates three-pion (3pi) systems produced in the photoproduction reaction gamma p -> pi+ pi+ pi- n at photon energies 4.8-5.4 GeV using the CLAS detector at Jefferson Lab...

**Compressed** (same article, distilled):
> At photon energies 4.8-5.4 GeV, the reaction gamma p -> pi+ pi+ pi- n produces 3pi systems decaying via rho-pi and f2-pi intermediate states. Kinematic selection suppresses background from excited baryons (Delta(1232), N*(1520), N*(1680)), enabling partial wave analysis of the resonance structure in the 1-2 GeV mass range.

**Leveled-intro** (supercapacitors, for a high school student):
> **CAP-XX: Making Tiny Power Banks That Could Change Everything**
>
> You know how your phone battery dies, and you need a power bank? CAP-XX makes something even more specialized: super-thin energy storage devices called supercapacitors. Think of a supercapacitor as a different kind of battery — one that stores energy differently and can charge/discharge much faster.

**Raw** (OEIS):
> 2, 5, 3, 9, 7, 4, 14, 12, 9, 5, 20, 18, 15, 11, 6 ...
>
> OEIS: A193974 — Mirror of the triangle A193973.

## Constitution

All synthesis is guided by a [constitution](constitution.md). Rule 0:

> **Love** is the discipline of remembering what it felt like to not understand something.
>
> Every bad textbook was written by someone who forgot. They skip steps because they don't need them anymore. They use jargon without definition because they already know what it means. They write to impress peers, not to teach students. That's not malice — it's forgetting.
>
> This corpus chooses to remember.

Rules 1-8: Patience, Honesty, Craft, Humility, Safety, Beauty, Accessibility, Groundedness.

## Usage

```bash
# collect
lore collect arxiv
lore collect wikipedia --limit 1000

# embed + link
lore embed
lore link

# filter
lore filter quality
lore filter domains
lore filter dedup

# synthesize (batch, via scripts/synthesize.sh)
./scripts/synthesize.sh compressed --limit 10000 --workers 3
./scripts/synthesize.sh leveled --limit 1000

# export for gaia training
lore export --format gtok -o ~/.gaia/lore-corpus/.corpus.tokens

# serve locally
lore serve --port 3000

# publish static site
lore publish --output ./site/

# stats
lore stats
```

## MCP server

`lore-mcp` exposes the corpus to agents over MCP. Tools:

| Tool | Args | Returns |
|------|------|---------|
| `search` | `query`, `limit?` (8), `max_chars?` (240 per snippet) | ranked hits: title, slug, source, URL, snippet |
| `get_article` | `slug`, `level?` (`original`/`core`/`intro`/`intermediate`/`expert`), `max_chars?` (4000) | title, slug, source, level, other levels, URL, body |
| `related` | `slug` | linked articles, topped up with semantic neighbours |
| `random` | `max_chars?` (1500) | a random article |

Every result carries a `https://wiki.pedersen.garden/article/<slug>` URL to cite.

It reads the same env as the reader: `LORE_DB` (or `--db`), and optionally
`LORE_VEC_DIR`, `LORE_EMBED_URL`, `LORE_EMBED_KEY` for semantic search
(keyword-only without them). Logs go to stderr.

```bash
cargo build --release -p lore-mcp
```

**Claude Code, db on this machine (stdio):**

```bash
claude mcp add lore -e LORE_DB=$PWD/data/lore.db -- $PWD/target/release/lore-mcp
```

**Claude Code, db on mew (stdio over ssh):** the server runs remotely, so put
the env on the remote side. A small wrapper on mew keeps the key out of your config:

```bash
# on mew: ~/bin/lore-mcp
#!/bin/sh
export LORE_DB=~/code/lore/data/lore.db LORE_VEC_DIR=~/code/lore/data/vec
export LORE_EMBED_URL=http://127.0.0.1:8093 LORE_EMBED_KEY=$(cat ~/.config/tang-embed/api-key)
exec ~/code/lore/target/release/lore-mcp "$@"
```

```bash
claude mcp add lore -- ssh -T mew '~/bin/lore-mcp'
```

**Streamable HTTP:** `lore-mcp --http 127.0.0.1:8095` serves `/mcp`
(bind loopback; tunnel with `ssh -L 8095:127.0.0.1:8095 mew` to use it remotely), then:

```bash
claude mcp add --transport http lore http://127.0.0.1:8095/mcp
```

The db is opened in the background after the handshake, so the first call
may wait a few seconds while the level index loads.

## Atlas

The landing page can show the corpus as a map: every embedded article as a point in 3D,
close in meaning means close together, with today's article marked. It is built offline
from the vector store and read by `lore serve` when `LORE_ATLAS_DIR` is set; with no
atlas the landing page falls back to the leveled-article demo.

```bash
python -m venv venv && ./venv/bin/pip install -r scripts/atlas/requirements.txt
./venv/bin/python scripts/atlas/build.py --vec data/vec --db data/lore.db --out data/atlas
LORE_ATLAS_DIR=data/atlas lore serve     # restart to pick up a rebuild
```

About four minutes for 2.6M vectors on 24 cores. It fits UMAP on a sample balanced by
source, then places every other article by its nearest sampled neighbours. It covers the
vectors present when it runs, so rebuild as `vec-build` progresses. The fit is unseeded:
each rebuild rearranges the whole map.

The build ends by naming smaller places (`scripts/atlas/places.py`, about a minute),
which the map shows as it is zoomed. Run it alone to rename the places on an atlas
without moving anything: `./venv/bin/python scripts/atlas/places.py --atlas data/atlas --db data/lore.db`.

## Storage

Everything lives in one SQLite database. Download it and you have the entire corpus, knowledge graph, and embedding space.

```
articles          10.7M rows — text, metadata, quality scores, domain tags
embeddings        1.1M rows — 768-dim nomic-embed-text vectors
entities          81 STEM concepts + co-occurrence graph (390k edges)
FTS5 index        full-text search across all articles
```

## Export

`lore export` streams the corpus out of SQLite one row at a time (the db is opened read-only and never migrated). Formats: `jsonl`, `txt`, `gtok`, `corpus`.

```bash
lore export --format jsonl -o out.jsonl \
  --stages raw,leveled --sources wikipedia,openstax --min-quality 0.6 \
  --licenses CC-BY-SA-4.0,CC-BY-4.0,CC0-1.0 --val-frac 0.01 --split-files --limit 1000
```

- `--min-quality` drops rows with no quality score.
- `--licenses` is an allow list of the exact identifiers below. It is applied after the row is read, so a narrow list still scans the matching stages and sources.
- The split comes from an FNV-1a hash of the family root (`parent_slug`, or the slug itself). An original and its rewrites always land in the same split, and the result is stable across runs and Rust versions. Every record has a `split` field. `--split-files` writes `out.train.jsonl` and `out.val.jsonl`.

Article records:

```json
{"slug":"xochicoatlan","title":"Xochicoatlán","body":"…","stage":"raw","source":"wikipedia",
 "license":"CC-BY-SA-4.0","quality":0.61,"parent_slug":null,"split":"train"}
```

`--pairs` emits one record per compressed or leveled rewrite. Children are found through the stage index and parents by primary key. `level` is `compressed`, `intro`, `intermediate` or `expert`. The source, quality and license filters apply to the original.

```json
{"level":"intro","license":"CC-BY-SA-4.0","source":"wikipedia","split":"train",
 "original":{"slug":"…","title":"…","body":"…","quality":0.7},
 "rewritten":{"slug":"…-intro","title":"…","body":"…","stage":"leveled","quality":0.91}}
```

### Licenses

The license is derived from `source` in code (`lore_core::default_license`). The nullable `articles.license` column holds a per-row override; for now only the arXiv collector sets it, from the `<license>` URL in OAI metadata. Rewrites inherit their parent's override. Identifiers are SPDX where one exists.

| source | license | notes |
|---|---|---|
| wikipedia | CC-BY-SA-4.0 | older revisions are CC-BY-SA-3.0 + GFDL |
| stackexchange | CC-BY-SA-4.0 | posts before 2018 are 3.0, and before 2011 are 2.5 |
| oeis | CC-BY-SA-4.0 | |
| arxiv | LicenseRef-arxiv-unknown | per paper; override from OAI `<license>` when present (`LicenseRef-arxiv-nonexclusive` means no reuse grant) |
| fineweb-edu | ODC-By-1.0 | the dataset license, not the page text's; Common Crawl ToU also applies |
| s2orc | LicenseRef-semantic-scholar-api | S2 API license agreement |
| openstax | CC-BY-4.0 | a few titles are CC-BY-NC-SA |
| materials-project | CC-BY-4.0 | |
| openalex | CC0-1.0 | |
| ocw | CC-BY-NC-SA-4.0 | |
| patent, nasa, gutenberg | LicenseRef-public-domain | US works; NASA imagery and patent drawings can have exceptions |
| nist | LicenseRef-unknown | NIST SRD is copyrighted under 15 USC 290e |
| github, thingiverse, asknature, dreamed, other | LicenseRef-unknown | per item, or a mix of parents |

## Gaia integration

`lore export --format gtok` writes a GTOK file — gaia's mmap'd token cache format. Zero-copy, instant startup. Gaia's `MappedTokenDataset::from_cache()` reads it directly.

```
GTOK v2: 4-byte magic "GTOK" + u32 version + u32 bpe_vocab + u64 token_count + flat u32 stream
Current: 5.80B tokens, 22GB, BPE vocab 33504
```

## License

Corpus: CC-BY-SA 4.0. Code: MIT.
