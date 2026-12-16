---
license: cc-by-sa-4.0
language:
  - en
pretty_name: lore packs
size_categories:
  - 100K<n<1M
viewer: false
tags:
  - wikipedia
  - simple-english
  - retrieval
  - rag
  - embeddings
  - sqlite
  - mcp
  - offline
source_datasets:
  - wikimedia/wikipedia
---

# lore packs

Ready-to-serve data packs for [lore](https://github.com/muni-works/lore), an
offline encyclopedia server with search, a reader, a 3D atlas, and an MCP and
JSON API for agents.

A pack is one corpus with everything lore needs to serve it: the article
text, a full-text index, embeddings, the link graph, image captions, redirects,
a spelling vocabulary and a precomputed 3D map. Nothing is built on your
machine. You download the files and start the server.

[![The atlas: every article in the pack, placed by meaning](https://huggingface.co/datasets/municipal-robotics/lore/resolve/main/atlas.jpg)](https://lore.muni.works)

**[Live demo](https://lore.muni.works)** of the pack below ·
[for agents](https://lore.muni.works/agents) ·
[pack format](https://github.com/muni-works/lore/blob/main/docs/PACKS.md)

## Use it

```sh
git clone https://github.com/muni-works/lore.git && cd lore
cargo build --release -p lore-cli
./target/release/lore pull wikipedia-simple
./target/release/lore --foreground serve     # http://localhost:3000
```

`lore pull` downloads from this repository, checks each file's sha256 against
`pack.json`, and decompresses it. On a fast connection the whole pull takes
under a minute.

To try the data without installing anything, point an MCP client at the demo:

```sh
claude mcp add --transport http lore https://lore.muni.works/mcp
```

## Packs

| Pack | Version | Articles | Download | On disk | License |
|---|---|---|---|---|---|
| [`wikipedia-simple`](wikipedia-simple) | 20261201.1 | 222,195 | 498 MB | 1.4 GB | CC BY-SA 4.0 |

`index.json` at the root lists the packs in machine-readable form.

## wikipedia-simple

Every article of [Simple English Wikipedia](https://simple.wikipedia.org) from
the dump of 1 December 2026
([simplewiki-20261201](https://dumps.wikimedia.org/simplewiki/20261201/)): the
main namespace, without redirects, and without pages under 200 characters. The
wikitext is converted to plain text with headings.

| Part | Files | Download | What is in it |
|---|---|---|---|
| core | `lore.db` | 226 MB | 222,195 articles (slug, title, body, source) in SQLite, with a full-text index |
| vectors | `vec/` | 118 MB | one 512-dimension embedding per article |
| links | `links.db` | 138 MB | 2,991,994 wikilinks with anchor text, 822,929 references, 892,213 category memberships, section headings and external links |
| images | `images.db` | 7.6 MB | 237,887 image file names with captions and where they sit in the article. No image bytes |
| aliases | `aliases.db` | 1.2 MB | 93,523 redirects, used as search aliases |
| rank | `rank.db` | 1.6 MB | incoming-link counts for 182,417 articles, used to rank search results |
| spell | `spell.db` | 49 KB | the vocabulary behind "did you mean" |
| atlas | `atlas/` | 4.8 MB | a 3D position for every article, with region names and map tiles |

### Embeddings

The vectors come from
[`Qwen/Qwen3-Embedding-0.6B`](https://huggingface.co/Qwen/Qwen3-Embedding-0.6B),
one per article, at 512 dimensions, stored as int8.

| File | Layout |
|---|---|
| `vec/ids.u32` | 222,195 little-endian `uint32` SQLite rowids, one per vector, in order |
| `vec/i8.bin` | 222,195 × 512 `int8`, row-major |
| `vec/scale.f32` | 222,195 `float32`, one scale per vector |
| `vec/bits.bin` | 222,195 × 64 bytes, a 1-bit copy of each vector for a fast first pass |
| `vec/meta.json` | the model name and dimension count |

To search by meaning, embed the query with the same model. lore does that
through any OpenAI-compatible `/v1/embeddings` server.

### Atlas

`atlas/xyz.u16` holds three `uint16` coordinates per article, from a UMAP of
the embeddings. `atlas/ids.u32` maps each point to its article. The rest of the
folder is what the reader needs to draw the map: region names, a sampled
overview and tiles.

### Use the files without lore

Every file is zstd-compressed, and `pack.json` lists the sha256 and size of
both the compressed and the raw file. After `zstd -d`, the `.db` files are
ordinary SQLite databases.

```sh
hf download municipal-robotics/lore wikipedia-simple/lore.db.zst --repo-type dataset --local-dir .
zstd -d wikipedia-simple/lore.db.zst
sqlite3 wikipedia-simple/lore.db "select title, substr(body, 1, 200) from articles where slug = 'photosynthesis'"
```

Links join on slugs. `links.db` has `links(src, ord, anchor, dst)`, and
`aliases.db` has `aliases(alias_slug, slug)`.

## License and attribution

The pack is licensed [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/).
If you redistribute it or anything made from it, keep this notice, which is
also in `pack.json`:

> Text from Simple English Wikipedia (https://simple.wikipedia.org), by its contributors, under CC BY-SA 4.0. Changes: wikitext converted to plain text; search indexes, vectors and the atlas derived by lore. Image captions refer to files on Wikimedia Commons under their own licenses.

The indexes, vectors and atlas are derived from the text and carry the same
license. The lore code is MIT.

## Limits

- This is Simple English Wikipedia. It is shorter and plainer than English
  Wikipedia and covers fewer topics.
- It is a snapshot. Articles do not update after the dump date.
- Wikipedia's errors and biases come with it.
- Converting wikitext to plain text drops infoboxes and most templates. That
  leaves gaps, such as an empty pronunciation in an opening sentence.
- There is one embedding per article, not per passage. Long articles are
  matched on their overall subject.
- Images are not included. The reader loads them from Wikimedia, and each file
  has its own license.

## Citation

Cite Simple English Wikipedia and its contributors for the text. To point at
this packaging:

```
lore packs, wikipedia-simple 20261201.1.
https://huggingface.co/datasets/municipal-robotics/lore
```
