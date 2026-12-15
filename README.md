# lore

**Offline Wikipedia with a brain.** lore is one small server plus downloadable
data packs. Point it at a pack and you get, on your own box with no cloud:

- fast keyword search, plus semantic search if you run an embeddings model
- a reader with reading-level rewrites, linked articles and Wikidata facts
- a 3D atlas of every article
- an API and MCP server, so your agents can search and cite it

Think Kiwix, but searchable by meaning and built for agents to use.

> The pipeline that builds lore's own 10M-document STEM corpus (collectors,
> embedding, synthesis, training export) is documented in
> [docs/CORPUS.md](docs/CORPUS.md). You don't need any of it to run lore.

## Quickstart (Docker)

```sh
git clone https://git.pedersen.garden/ecto/lore.git && cd lore
docker build -t lore .              # no published image yet
mkdir lore-data
docker run --rm -v $PWD/lore-data:/data lore pull wikipedia-simple
docker run -d --name lore -p 8080:8080 -v $PWD/lore-data:/data lore
```

Open <http://localhost:8080>. Or use the compose file:

```sh
cp docker-compose.example.yml docker-compose.yml
docker compose up -d
docker compose run --rm lore pull wikipedia-simple
```

The image is multi-arch: `docker buildx build --platform linux/amd64,linux/arm64 -t lore .`
On a small box, add `--build-arg JOBS=2` to cap build parallelism.

## Without Docker

```sh
cargo build --release -p lore-cli          # needs Rust 1.85+, OpenSSL headers
./target/release/lore pull wikipedia-simple
./target/release/lore --foreground serve   # http://localhost:3000
```

## Packs

A pack is a folder of read-only files (SQLite, vectors, atlas) plus a manifest.
`lore pull <name>` downloads it into the data dir and checks every file's
sha256. The format is in [docs/PACKS.md](docs/PACKS.md).

| Pack | Size | What |
|---|---|---|
| `wikipedia-simple` | ~1 GB | Simple English Wikipedia, with links, spell, aliases and the atlas |

More packs (full English Wikipedia, open textbooks) are coming. Packs come from
`$LORE_PACKS_URL`, which can be any static HTTP host, including a Hugging Face
dataset. Each pack carries its license and the attribution text the reader
shows. See [docs/LICENSES.md](docs/LICENSES.md).

## Configuration

Everything is optional. lore runs with just a `lore.db`.

| Env var | Default | What |
|---|---|---|
| `LORE_DATA_DIR` | `./data` (`/data` in Docker) | where packs and dbs live |
| `LORE_DB` / `--db` | `$LORE_DATA_DIR/lore.db` | the main database |
| `LORE_PORT` / `serve --port` | `3000` (`8080` in Docker) | HTTP port |
| `LORE_EMBED_URL` | unset | OpenAI-compatible `/v1/embeddings` server. Unset: keyword-only search |
| `LORE_EMBED_KEY` or `LORE_EMBED_KEY_FILE` | unset | bearer key for that server |
| `LORE_PACKS_URL` | project default | where `lore pull` downloads from |
| `LORE_VEC_DIR`, `LORE_ATLAS_DIR` | `vec/`, `atlas/` next to `lore.db` | vectors, atlas |
| `LORE_LINKS_DB`, `LORE_RANK_DB`, `LORE_ALIASES_DB`, `LORE_IMAGES_DB`, `LORE_SPELL_DB`, `LORE_TEXTBOOKS_DB`, `LORE_TEXTBOOKS_VEC`, `LORE_WIKIDATA_DB` | next to `lore.db` | optional extras. A missing file just turns its feature off |
| `RUST_LOG` | `info` | log level |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | traces, if you run a collector |

### Semantic search

Keyword search always works. For search by meaning, run an embeddings server
that serves the **same model the pack was built with** (`embedding.model` in its
`pack.json`; the default is `Qwen/Qwen3-Embedding-0.6B`, 512 dims), and set
`LORE_EMBED_URL`. Any server with an OpenAI-style `/v1/embeddings` endpoint
works, e.g. [Hugging Face TEI](https://github.com/huggingface/text-embeddings-inference)
or vLLM. lore embeds only the query, so a CPU is enough. If the server goes
down, lore falls back to keyword results.

## Hardware

| | Minimum | Comfortable |
|---|---|---|
| `wikipedia-simple` | 1 CPU, 1 GB RAM, 2 GB disk | 2 CPUs, 2 GB RAM |
| full English Wikipedia (when published) | 2 CPUs, 4 GB RAM, ~100 GB SSD | 4+ CPUs, 16 GB RAM, NVMe |
| + semantic search | add an embeddings server: ~2 GB RAM on CPU for the 0.6B model, a GPU makes it faster |

lore memory-maps its dbs and vectors, so more RAM means more page cache and
faster search. Nothing is loaded fully into memory. Runs on amd64 and arm64
(a Pi 5 with an SSD handles the small packs).

## Agents

Agents talk to lore over MCP. The tools are `search`, `get_article`, `related`
and `random`, and every result is cited with the article's URL.

**stdio** (Claude Code, Claude Desktop, any MCP client):

```json
{ "mcpServers": { "lore": { "command": "lore-mcp", "args": ["--db", "/path/to/lore-data/lore.db"] } } }
```

**HTTP**: `lore-mcp --http 127.0.0.1:8095`, then point the client at
`http://127.0.0.1:8095/mcp`.

> **Assumed:** MCP is moving into `lore serve` itself (same port as the
> reader, under `/mcp`), so the Docker image will serve agents with no second
> process. Until that lands, run `lore-mcp` from a source build
> (`cargo build --release -p lore-mcp`).

Plain HTTP works too: `GET /api/search?q=…`, `GET /api/article/{slug}`,
`GET /api/article/{slug}/facts`, `GET /api/stats`.

## Notes

- **Images** aren't in packs. The reader hotlinks article images from
  `upload.wikimedia.org`, so they need internet; everything else works offline.
- **License.** The code license is not decided yet. Data licenses are per pack:
  see [docs/LICENSES.md](docs/LICENSES.md).
