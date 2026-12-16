# Data packs

lore is one data-free binary plus downloadable **packs**. A pack is a directory
of read-only files (SQLite dbs, a vector store, atlas tiles) and a manifest,
`pack.json`. `lore pull <name>` downloads and verifies one; `lore serve` serves
every installed pack together.

```sh
lore pull wikipedia-simple     # 500 MB download, 1.4 GB installed
lore serve                     # http://localhost:3000
```

This document is the format spec (format version **1**). It is what `lore pull`,
`lore packs`, `lore pack build` and the hosting scripts in `scripts/packs/` implement.

## Data dir layout

The data dir is `--data-dir`, else `$LORE_DATA_DIR`, else `./data`.

```
data/
  packs/
    wikipedia-simple/          one dir per installed pack, named by the pack
      pack.json                its manifest, written last (its presence = installed)
      lore.db                  core: articles + FTS
      vec/                     vectors: meta.json ids.u32 i8.bin bits.bin scale.f32
      links.db  rank.db  spell.db  aliases.db  images.db
      atlas/                   atlas.json ids.u32 xyz.u16 sample.bin titles.txt
                               overview.bin tiles.json tiles.bin tilenames.json
    .partial/                  in-flight downloads (resumable; safe to delete)
```

A pack dir looks exactly like today's single `data/` dir, so every existing
"next to lore.db" lookup works unchanged inside it. The engine only adds: when
`LORE_VEC_DIR` / `LORE_ATLAS_DIR` are unset, use `vec/` / `atlas/` beside the
pack's `lore.db`. Explicit `--db` and the `LORE_*_DB` env vars still win, so the
current prod deploy (`--db data/lore.db`) is unaffected.

## Manifest (`pack.json`)

```json
{
  "format": 1,
  "name": "wikipedia-simple",
  "version": "20261201.1",
  "title": "Simple English Wikipedia",
  "description": "All articles of the Simple English Wikipedia, with search, links and the atlas.",
  "role": "base",
  "source": {
    "name": "Simple English Wikipedia",
    "dump": "simplewiki-20261201-pages-articles.xml.bz2",
    "dump_date": "2026-12-01",
    "url": "https://dumps.wikimedia.org/simplewiki/20261201/"
  },
  "license": {
    "spdx": "CC-BY-SA-4.0",
    "attribution": "Text from Simple English Wikipedia (https://simple.wikipedia.org), by its contributors, CC BY-SA 4.0. Changes: wikitext converted to markdown; search indexes, vectors and maps derived by lore."
  },
  "embedding": { "model": "Qwen/Qwen3-Embedding-0.6B", "dims": 512, "dtype": "int8" },
  "parts": ["core", "vectors", "links", "rank", "spell", "aliases", "atlas"],
  "articles": 262000,
  "built_at": "2026-12-15T20:00:00Z",
  "lore": "0.1.0",
  "files": [
    { "path": "lore.db", "part": "core", "size": 201234567, "sha256": "…",
      "compression": "zstd", "raw_size": 612345678, "raw_sha256": "…" },
    { "path": "vec/i8.bin", "part": "vectors", "size": 120111222, "sha256": "…",
      "compression": "zstd", "raw_size": 134144000, "raw_sha256": "…" }
  ]
}
```

| field | meaning |
|---|---|
| `format` | spec version. Clients refuse a `format` they don't know. |
| `name` | `[a-z0-9][a-z0-9-]*`, ≤ 64 chars. Also the install dir name and the URL path segment. |
| `version` | opaque string, compared for equality only. Convention: `<dump date>.<build n>`. |
| `role` | `base` (has its own article space; one is primary) or `supplement` (searched beside the base, articles open as a fallback; e.g. textbooks). |
| `source` | where the data came from; `dump_date` is ISO `YYYY-MM-DD`. |
| `license` | SPDX id plus the attribution text the reader shows on every page from the pack. |
| `embedding` | model + dims + dtype of `vec/`. `null` when the pack has no vectors. Query-time embedding must use the same model. |
| `parts` | which optional parts are included (table below). `core` is required. |
| `files` | every file in the pack except `pack.json`: installed relative `path`, part, and the byte `size` and lowercase hex `sha256` **of what is downloaded**. |
| `files[].compression` | optional. `"zstd"`: the file is served as `<path>.zst` (one zstd frame, window ≤ 2^27), `size`/`sha256` describe the `.zst`, and `raw_size`/`raw_sha256` (required) describe the installed, decompressed file. Absent: the file is served raw at `<path>` and `size`/`sha256` describe it. Any other value is refused. |

Raw and compressed entries may be mixed in one manifest. A raw entry looks like
`{ "path": "lore.db", "part": "core", "size": 612345678, "sha256": "…" }`.

### Parts and their files

Only these paths are valid; `pack build` copies nothing else and `pull`
rejects a manifest that lists anything else.

| part | files | gives you |
|---|---|---|
| `core` (required) | `lore.db` | articles, keyword search (FTS5), reading levels present in the db |
| `vectors` | `vec/{meta.json,ids.u32,i8.bin,bits.bin,scale.f32}` | semantic search, related articles |
| `links` | `links.db` | wiki links, backlinks, citations |
| `rank` | `rank.db` | popularity prior for search |
| `spell` | `spell.db` | "did you mean" |
| `aliases` | `aliases.db` | redirects / alternate titles resolve |
| `images` | `images.db` | image captions and Commons file names (images themselves are hotlinked) |
| `wikidata` | `wikidata.db` | structured facts box |
| `atlas` | `atlas/{atlas.json,ids.u32,xyz.u16,sample.bin,titles.txt,overview.bin,tiles.json,tiles.bin,tilenames.json}` | the 3D map |

All `.db` files are shipped in `journal_mode=DELETE`, checkpointed and
vacuumed, so they open read-only from a read-only mount and their hashes are
stable.

## Hosting: the packs URL

A packs URL is any static HTTP(S) base. `lore pull <name>` reads
`<base>/<name>/pack.json`, then each file at `<base>/<name>/<path>.zst`
(compressed entries) or `<base>/<name>/<path>` (raw entries).
An optional `<base>/index.json` lists what's there for `lore packs available`:

```json
{ "format": 1, "packs": [ { "name": "wikipedia-simple", "version": "20261201.1", "title": "…", "size": 412345678, "installed_size": 1012345678 } ] }
```

`size` is the download size, `installed_size` the bytes on disk after install.

The base is `--from`, else `$LORE_PACKS_URL`, else the project default. Plain
GET with `Range` is all the server must do; a Hugging Face dataset works as-is:
`LORE_PACKS_URL=https://huggingface.co/datasets/<org>/<repo>/resolve/main`.

## `lore pull` semantics

1. GET `pack.json`; check `format`, `name`, paths (relative, no `..`, on the allowlist), sizes.
2. If the same `name`+`version` is installed and every file has its installed
   size (`raw_size`, or `size` for raw entries), done.
   (Sizes only, so a re-pull is instant; `lore packs verify` re-hashes.)
3. Download each file into `packs/.partial/<name>-<version>/` (compressed
   entries as `<path>.zst`). A download already there with the right size and
   sha256 is kept; a shorter one is resumed with `Range: bytes=<len>-` (a `200`
   reply restarts it from zero). Each download's `sha256` is checked; a
   mismatch deletes it and fails.
   For a compressed entry, the `.zst` is then stream-decompressed to
   `<path>` (via `<path>.tmp`, renamed when done) while hashing; `raw_size` and
   `raw_sha256` must match, else both are deleted and the pull fails. The
   `.zst` is deleted once `<path>` checks out. On a re-run, a `<path>` already
   in the partial dir with the right `raw_size` and `raw_sha256` is kept, so a
   file that decompressed correctly is never downloaded again.
4. Write `pack.json` into the partial dir, then `rename` it over
   `packs/<name>/` (the old version, if any, is moved aside first and deleted
   after). The swap is a rename on one filesystem, so a crash leaves either the
   old pack or the new one, never a mix.

Stale `.partial/<name>-<old version>/` dirs are not cleaned up automatically; delete them freely.

`lore packs list` shows installed packs (name, version, installed size, parts);
`lore packs remove <name>` deletes one; `lore packs verify [name]` re-hashes the
installed files against `raw_sha256` (or `sha256` for raw entries).

## Serving several packs

`lore serve` with no `--db` opens every `packs/*/pack.json`:

- the **base** pack: the one with `role: base` (if several, `--pack <name>`
  picks; otherwise the largest). Its `lore.db` is the primary db; its
  links/rank/spell/aliases/images/wikidata/vec/atlas are used.
- every **supplement** pack: searched beside the base (reciprocal-rank merge,
  slightly down-weighted) with its own vectors, and its articles open when the
  base doesn't have the slug. This is the existing `textbooks.db` mechanism,
  generalised from one to N.
  **Current implementation:** only the first supplement (by name) is attached,
  through `LORE_TEXTBOOKS_DB` / `LORE_TEXTBOOKS_VEC` (unless those are set);
  others are reported and skipped.

What does **not** compose yet: two base packs (e.g. `wikipedia-simple` +
`wikipedia-en`) are not merged; rowids are per-db, so links, rank, the atlas and
vectors can't be unioned without a merge step. Serve one base at a time.
Supplements get search + article fallback only (no links, atlas or spell).

## Semantic search needs a query embedder

Packs ship document vectors, so nobody needs a GPU to *build* anything. But a
search query still has to be embedded with the same model at query time:
set `LORE_EMBED_URL` to any OpenAI-compatible `/v1/embeddings` server running
the pack's `embedding.model` (Qwen3-Embedding-0.6B runs fine on CPU). Without
it, search is keyword + rank + spell, and everything else (articles, links,
atlas, related articles from stored vectors) works.

## Building a pack

`lore pack build --from <dir with built dbs> --out <packs dir> --manifest <template.json>`
copies the allowlisted files that exist, normalises each `.db` (checkpoint,
`journal_mode=DELETE`, `VACUUM INTO`), compresses each file to `<path>.zst`
(zstd level 19, long-distance matching, window log 27, multithreaded; streamed,
never held in memory), hashes both sides and writes `pack.json` from the
template (name, version, title, role, source, license, embedding), filling
`parts`, `files`, `articles`, `built_at`, `lore`. `--no-compress` stores the
files raw at `<path>` instead (no `compression` field).

The end-to-end recipe for `wikipedia-simple` is `scripts/packs/build-wikipedia-simple.sh`.
Hosting helpers (they never run themselves; you run them with your own credentials):
`scripts/packs/upload-hf.sh` (Hugging Face dataset repo) and
`scripts/packs/make-torrent.sh` (a .torrent with the packs URL as web seed).
