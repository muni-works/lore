# lore

**Offline Wikipedia with a brain.** lore is one small server plus downloadable
data packs. Point it at a pack and you get a searchable, linked, citable
encyclopedia on your own machine, with an API your agents can use.

**[Live demo](https://lore.muni.works)** ·
[For agents](https://lore.muni.works/agents) ·
[Packs on Hugging Face](https://huggingface.co/datasets/municipal-robotics/lore) ·
[Pack format](docs/PACKS.md)

[![The atlas: every article in the pack, placed by meaning](docs/img/atlas.jpg)](https://lore.muni.works)

## What you get

- **Search.** Keyword search works out of the box, with spelling suggestions
  and redirects. Add an embeddings server and it also searches by meaning.
- **A reader.** Linked articles, hover previews, images, related articles and
  Wikidata facts. Where a pack has them, each article can be read at several
  reading levels.
- **An atlas.** A 3D map of every article in the pack, placed by meaning. Click
  a point to open the article.
- **An API for agents.** MCP and JSON on the same port as the reader. Every
  passage has a stable id and character offsets, and every article comes with
  its source, license and URL, so an agent can quote exactly what it read.

It is like Kiwix, with search by meaning and an interface built for agents.

[![An article in the reader](docs/img/article.jpg)](https://lore.muni.works/article/photosynthesis)

## Try it

The demo at <https://lore.muni.works> serves the `wikipedia-simple` pack: all
222,195 articles of Simple English Wikipedia, with keyword search.

To give Claude Code the same library:

```sh
claude mcp add --transport http lore https://lore.muni.works/mcp
```

## Run it

### From source

Needs Rust 1.85 or later and the OpenSSL headers.

```sh
git clone https://github.com/muni-works/lore.git && cd lore
cargo build --release -p lore-cli
./target/release/lore pull wikipedia-simple
./target/release/lore --foreground serve
```

Open <http://localhost:3000>. The pull is a 500 MB download and takes 1.4 GB
on disk.

### Docker

There is no published image yet, so build it first.

```sh
git clone https://github.com/muni-works/lore.git && cd lore
docker build -t lore .
mkdir lore-data
docker run --rm -v $PWD/lore-data:/data lore pull wikipedia-simple
docker run -d --name lore -p 8080:8080 -v $PWD/lore-data:/data lore
```

Open <http://localhost:8080>. There is also a compose file:

```sh
cp docker-compose.example.yml docker-compose.yml
docker compose up -d
docker compose run --rm lore pull wikipedia-simple
```

The image builds for amd64 and arm64
(`docker buildx build --platform linux/amd64,linux/arm64 -t lore .`). On a
small machine, add `--build-arg JOBS=2` to cap build parallelism.

## Packs

A pack is a folder of read-only files (SQLite, vectors, the atlas) plus a
manifest, `pack.json`. `lore pull <name>` downloads one into the data
directory and checks every file's sha256. `lore serve` serves every installed
pack together.

| Pack | Download | On disk | What |
|---|---|---|---|
| `wikipedia-simple` | 500 MB | 1.4 GB | Simple English Wikipedia: 222,195 articles with links, images, spelling, redirects, 512-dimension vectors and the atlas. CC BY-SA 4.0. |

Full English Wikipedia and open textbooks are planned.

Packs are hosted as a
[Hugging Face dataset](https://huggingface.co/datasets/municipal-robotics/lore).
Set `LORE_PACKS_URL` to pull from any other static HTTP host. Each pack states
its license and the attribution text the reader shows. The format is in
[docs/PACKS.md](docs/PACKS.md), and what each source allows is in
[docs/LICENSES.md](docs/LICENSES.md).

## Agents

`lore serve` answers MCP over streamable HTTP at `/mcp`, beside the reader.
For a single machine, `lore mcp` runs the same tools over stdio.

```sh
# a lore server, yours or the demo
claude mcp add --transport http lore http://localhost:3000/mcp

# stdio, no server
claude mcp add lore -- lore --db /path/to/lore.db mcp
```

| Tool | What it returns |
|---|---|
| `search` | The best articles for a query. With `passages=true`, the best passages with their ids. |
| `get_article` | An article's text tagged with passage ids like `[history.p2]`, one section at a time. |
| `facts` | Wikidata properties for an article. |
| `related` | Articles it links to and articles near it in meaning. |
| `random` | A random article. |
| `sources` | What is installed, with counts and licenses. |

The JSON API has the same data for anything that does not speak MCP:
`/api/search`, `/api/passages`, `/api/article/{slug}`,
`/api/article/{slug}/facts` and `/api/sources`. A running server describes all
of it at `/llms.txt` and `/agents`. Client configs and limits are in
[docs/AGENTS.md](docs/AGENTS.md).

A remote MCP client must use a host name the server allows, or it gets a 403.
Set `LORE_PUBLIC_URL` to the server's own address, and see
`LORE_MCP_ALLOWED_HOSTS` in [docs/AGENTS.md](docs/AGENTS.md).

## Semantic search

Keyword search always works. For search by meaning, run an embeddings server
with the same model the pack was built with and set `LORE_EMBED_URL`. The model
is `embedding.model` in the pack's `pack.json`. For `wikipedia-simple` it is
`Qwen/Qwen3-Embedding-0.6B` at 512 dimensions.

Any server with an OpenAI-style `/v1/embeddings` endpoint works, such as
[Hugging Face TEI](https://github.com/huggingface/text-embeddings-inference)
or vLLM. lore embeds only the query, so a CPU is enough. If the embeddings
server goes down, lore falls back to keyword results.

## Configuration

Everything is optional. lore runs with just a `lore.db`.

| Env var | Default | What |
|---|---|---|
| `LORE_DATA_DIR` | `./data` (`/data` in Docker) | where packs and dbs live |
| `LORE_DB` / `--db` | `$LORE_DATA_DIR/lore.db` | the main database |
| `LORE_PORT` / `serve --port` | `3000` (`8080` in Docker) | HTTP port |
| `LORE_PUBLIC_URL` | `http://localhost:<port>` | this server's own address, used in the URLs it tells agents to cite. Set it when people reach the server by another name |
| `LORE_EMBED_URL` | unset | OpenAI-compatible `/v1/embeddings` server. Unset means keyword-only search |
| `LORE_EMBED_KEY` or `LORE_EMBED_KEY_FILE` | unset | bearer key for that server |
| `LORE_PACKS_URL` | the Hugging Face dataset | where `lore pull` downloads from |
| `LORE_VEC_DIR`, `LORE_ATLAS_DIR` | `vec/`, `atlas/` next to `lore.db` | vectors, atlas |
| `LORE_LINKS_DB`, `LORE_RANK_DB`, `LORE_ALIASES_DB`, `LORE_IMAGES_DB`, `LORE_SPELL_DB`, `LORE_TEXTBOOKS_DB`, `LORE_TEXTBOOKS_VEC`, `LORE_WIKIDATA_DB` | next to `lore.db` | optional extras. A missing file turns its feature off |
| `RUST_LOG` | `info` | log level |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | traces, if you run a collector |

## Hardware

| | Minimum | Comfortable |
|---|---|---|
| `wikipedia-simple` | 1 CPU, 1 GB RAM, 2 GB disk | 2 CPUs, 2 GB RAM |
| semantic search | add an embeddings server: about 2 GB RAM on CPU for the 0.6B model | a GPU makes it faster |

lore memory-maps its databases and vectors and loads nothing fully into
memory. The public demo runs this pack on a quarter of a vCPU with 1 GB of
RAM. There the server peaked at 32 MB of memory and answered searches in 40
to 70 ms. lore runs on amd64 and arm64.

## Good to know

- **Images are not in packs.** The reader loads article images from Wikimedia,
  so they need internet. Everything else works offline.
- **Sensitive images are blurred until you click them.** A word list decides,
  using file names, captions and article titles. It misses some images and
  blurs some harmless ones.
- **Reading-level rewrites are machine-written.** Cite the original text for
  facts.

## How it is built

lore is a Rust workspace. `lore-cli` is the `lore` binary, `lore-web` is the
reader and JSON API, `lore-mcp` is the MCP server, and `lore-query` is search,
citation and the atlas over `lore-db`.

The same code serves a 10.7 million document corpus of Wikipedia, papers,
patents and textbooks on the author's own machine. The pipeline that builds
that corpus is in [docs/CORPUS.md](docs/CORPUS.md). You need none of it to run
lore, and that corpus is not published as a pack.

To deploy a public copy the way the demo runs, see
[deploy/cloudflare](deploy/cloudflare).

## License

The code is [MIT](LICENSE). Data is licensed per pack. `wikipedia-simple` is
CC BY-SA 4.0, from Simple English Wikipedia and its contributors.
