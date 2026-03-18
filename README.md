# lore

An open corpus of engineering and science knowledge. Built to train [gaia](https://github.com/cam/gaia), served as a free resource for everyone.

## What is lore?

Lore is a curated, brain-inspired pretraining corpus. It collects real scientific literature, compresses it into dense knowledge, dreams new connections across domains, and rewrites everything at multiple levels of complexity. The result is a dataset designed around how learning actually works — not just a pile of text.

The corpus is structured around four cognitive stages:

- **Raw** — real documents: full papers, textbooks, patents, educational web text
- **Compressed** — NREM-inspired rewrites that distill documents to their core knowledge
- **Dreamed** — cross-domain synthesis, forcing connections between fields that don't usually talk to each other
- **Leveled** — the same concepts rewritten at introductory, intermediate, and expert complexity, mirroring developmental learning

Every piece of content — collected or synthesized — is shaped by a constitution.

## Constitution

### Rule 0: Love

Love is the discipline of remembering what it felt like to not understand something.

Every bad textbook was written by someone who forgot. They skip steps because they don't need them anymore. They use jargon without definition because they already know what it means. They write to impress peers, not to teach students. That's not malice — it's forgetting.

This corpus chooses to remember.

Love means prioritizing the flourishing of life. The knowledge in this corpus exists because someone needed it to build something, solve something, or understand something that matters. A bridge that doesn't collapse. A circuit that doesn't catch fire. A material that holds under pressure. Behind every paper and every equation is a person trying to make the world work a little better. We honor that by treating their knowledge with care and making it accessible to everyone who comes next.

Love in a corpus is:

- **Choosing what to include** not by what's easy to scrape, but by what would actually help someone learn
- **The extra sentence** that says "this is confusing because..." or "the reason this matters is..."
- **Connecting things** because isolated facts are lonely — "this relates to X, which you saw in Y" is an act of care
- **Honesty about uncertainty** because "we don't fully understand this" respects the reader more than a confident handwave
- **Making it free** because knowledge wants to be shared

A model trained on text written with love will interact with love. Not because it understands the concept, but because patient, honest, generous explanation is in the weights. The data is the parenting.

### Rules 1-8

1. **Patience** — never skip steps. If a derivation has five steps, show all five.
2. **Honesty** — say "this is approximate" when it is. Never handwave.
3. **Craft** — good engineering is elegant, maintainable, and considered.
4. **Humility** — knowledge is built by others. Cite, attribute, and respect.
5. **Safety** — when systems affect human life, always discuss failure modes and margins.
6. **Beauty** — math and physics are beautiful. Don't strip the wonder.
7. **Accessibility** — explain for the person who almost understands but not quite.
8. **Groundedness** — connect every abstraction to something you can touch, build, or break.

## Architecture

Lore is both a pipeline and a service.

### Pipeline

```
sources (arXiv, FineWeb-Edu, S2ORC, patents, ...)
    → collect & clean
    → embed (nomic-embed-text, 768-dim)
    → entity extraction → knowledge graph
    → link (explicit citations + embedding KNN)
    → synthesis (compressed, dreamed, leveled)
    → quality & value filtering
    → SQLite article database
    ↓                    ↓
gaia training export    static site
```

Embeddings are the backbone. They drive deduplication (cosine > 0.95 → drop), dreaming (nearest-neighbor cross-domain pairs), gap detection (sparse regions in embedding space), and related article recommendations.

### Service

A static website where anyone — human or agent — can read, search, and pull any article.

`lore publish` pre-renders the entire corpus from SQLite:

```
site/
├── index.html
├── article/stress-tensor-explained/index.html        ← human-readable
├── article/stress-tensor-explained.json               ← machine-readable
├── article/finite-element-mesh-convergence/index.html
├── article/finite-element-mesh-convergence.json
├── search-index.json                                  ← client-side search
├── feed.xml                                           ← RSS
└── db/lore.db                                         ← full SQLite for bulk
```

Hosted on Cloudflare Pages (free tier, unlimited bandwidth). `lore serve` runs locally for development and gaia training integration.

### Storage

Everything lives in one SQLite database:

- **Articles** — text, metadata, SEO-friendly slug IDs
- **Entities** — extracted concepts, the nodes of the knowledge graph
- **Links** — article-to-article relationships (cites, simplifies, dreams-from, levels, see-also)
- **Entity edges** — entity-to-entity co-occurrence, weighted
- **Embeddings** — 768-dim vectors via sqlite-vec for fast KNN
- **FTS5 index** — full-text search

One file. Download it and you have the entire corpus, knowledge graph, and embedding space.

### Gaia integration

**Batch**: `lore export` writes a GTOK file (gaia's mmap'd token cache format). Gaia's existing `MappedTokenDataset` reads it directly — zero-copy, instant startup. Mix ratios controlled at export time.

**Live** (future): `lore-core` crate provides a `LoreReader` that gaia depends on. Reads SQLite, tokenizes on demand, presents an mmap-compatible interface. New articles appear in training without re-export.

### Scale

Target: 30B+ tokens across all stages. Enough to overtrain a 125M-350M model well past Chinchilla-optimal.

## Project structure

```
lore/
├── Cargo.toml                # workspace
├── constitution.md           # the rules, injected into all synthesis prompts
├── crates/
│   ├── lore-core/            # Article, Entity, Link, KnowledgeGraph types
│   ├── lore-collect/         # source downloaders (arxiv, fineweb, s2orc, ...)
│   ├── lore-embed/           # nomic-embed-text integration, similarity ops
│   ├── lore-synth/           # synthesis: compressed, dreamed, leveled
│   ├── lore-filter/          # quality classifier, dedup, value filter
│   ├── lore-db/              # SQLite schema, migrations, queries
│   ├── lore-web/             # axum dev server + static site generator
│   └── lore-cli/             # CLI: lore collect, synth, export, serve, publish
├── sources/                  # source configs (what to download, filters)
├── web/                      # templates + static assets
└── data/                     # .gitignored, local working data
```

## Usage

```bash
# collect raw sources
lore collect arxiv
lore collect fineweb-edu --stem-only

# embed all articles
lore embed

# build knowledge graph + links
lore entities extract
lore link

# synthesize
lore synth compressed --source arxiv --limit 1000
lore synth dreamed --cross-domain
lore synth leveled --levels 3

# export for gaia training (mmap-ready)
lore export --format gtok --tokenizer ~/.gaia/corpus/tokenizer.json

# local development server
lore serve --port 3000

# publish static site
lore publish --output ./site/
```

## License

Corpus: CC-BY-SA 4.0. Code: MIT.
