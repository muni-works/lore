# Licenses

lore's code and lore's data are licensed separately. The data comes from many
sources, each with its own terms. This page says what each one allows, and
whether we can ship it as a prebuilt **pack** (see [PACKS.md](PACKS.md)).

> **Not legal advice.** This is an engineering audit, done 2026-12-15. Rows
> marked **unverified** could not be checked against the source's own license
> page this pass (our fetcher was blocked). Check them before shipping a pack
> that contains that source.

## Short version

| Pack-safe today | Needs care | Don't ship |
|---|---|---|
| Wikipedia, Wikibooks, Wikidata, OpenAlex (metadata), arXiv (metadata + abstracts), OEIS, Stack Exchange, USPTO patents | OpenStax (per-book), NASA (per-report), Materials Project, Gutenberg (trademark header), FineWeb-Edu | MIT OCW (non-commercial), S2ORC (API agreement), NIST SRD (copyrighted), AskNature, Thingiverse, GitHub code, RedPajama arXiv full text |

Share-alike sources (Wikipedia, Wikibooks, OEIS, Stack Exchange) make their
pack **CC BY-SA 4.0**. That includes everything lore derives from the text:
the reading-level rewrites, compressed and dreamed articles, and summaries. The
same holds for MIT OCW (CC BY-NC-SA). Keep **one license per pack**, and never
mix a share-alike source with an incompatible one in the same `lore.db`.

## Per source

"Stored" is what lore's collector keeps: full text, abstract only, or metadata.
That decides what a pack actually redistributes.

| Source | Stored | License | Pack? | Attribution | Status |
|---|---|---|---|---|---|
| **Wikipedia** | full article text (markdown), image file names + captions (`images.db`) | CC BY-SA 4.0, plus GFDL (unversioned) | **yes**, CC BY-SA 4.0 | Link each article to its Wikipedia page (counts as author credit), say the text was modified, and ship a license notice | verified: [Wikipedia:Copyrights](https://en.wikipedia.org/wiki/Wikipedia:Copyrights), [WMF Terms of Use §7](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use) |
| ↳ images | not stored; hotlinked from `upload.wikimedia.org` | per file (Commons) | n/a | Each file's own license. Hotlinking ships no image bytes, but the reader should link to the file page | **unverified**: per-file licenses, and Wikimedia's hotlinking policy for third-party sites |
| **Wikibooks** (textbooks.db) | full text | CC BY-SA 4.0 + GFDL | **yes**, CC BY-SA 4.0 | Same as Wikipedia: link to the book/page | verified: [Wikibooks:Copyrights](https://en.wikibooks.org/wiki/Wikibooks:Copyrights). Its intro links a 3.0 deed under 4.0 text; we treat it as 4.0 |
| **Wikidata** (wikidata.db) | claims, labels, descriptions | CC0 1.0 (structured namespaces) | **yes** | None required. We credit Wikidata anyway, with a link to each item | verified: [Wikidata:Licensing](https://www.wikidata.org/wiki/Wikidata:Licensing). That labels and descriptions are CC0 is our inference: they're main-namespace data, but the page doesn't name them |
| **OpenStax** (textbooks.db) | full chapter text | CC BY 4.0 for most books; license is **per book** | **yes per book**, once each book's license is checked | Per CC BY: book title, "OpenStax, Rice University", link and license. OpenStax names and logos are reserved | **partly verified**: the [ToS](https://openstax.org/tos) says license is per work and that logos and covers are all rights reserved. [/license](https://openstax.org/license) was a stub when fetched. Some books (e.g. a few with NC terms) may differ. Third-party figures are excluded |
| **MIT OCW** | course descriptions, syllabus, notes | CC BY-NC-SA 4.0 | **no** for any pack that might be used commercially; non-commercial SA pack only | Credit "MIT OpenCourseWare", link, license, and indicate changes. No MIT marks | verified: [OCW terms](https://ocw.mit.edu/pages/privacy-and-terms-of-use/). Third-party content inside a course isn't covered |
| **arXiv** | title + abstract + metadata (full text is not fetched) | metadata **including abstracts**: CC0 1.0 | **yes** (metadata/abstracts) | None required. Link to the abstract page, and don't imply arXiv endorses us | verified: [API ToU](https://info.arxiv.org/help/api/tou.html), [licenses](https://info.arxiv.org/help/license/index.html). Full text is per-paper and mostly the non-exclusive license, so **never** ship it |
| **RedPajama arXiv** (`redpajama_arxiv` collector) | full paper text | the per-paper arXiv licenses (RedPajama doesn't relicense) | **no** | n/a | inferred from the arXiv ToU above. Check whether any rows exist before building a pack |
| **OpenAlex** | title, abstract, metadata | CC0 | **yes** for metadata; abstracts **flag** | None required ("OpenAlex" credit appreciated) | **unverified** (fetch blocked). OpenAlex rebuilds abstracts from inverted indexes; whether publisher abstracts are CC0 is the open question |
| **S2ORC / Semantic Scholar** | title + abstract | Semantic Scholar API License Agreement (the S2ORC dataset is ODC-By, but we collect via the API) | **no**, until the agreement is checked for redistribution | per the agreement | **unverified** (fetch blocked). Default in code: `LicenseRef-semantic-scholar-api` |
| **USPTO patents** (PatentsView) | abstracts + metadata | US government work, public domain | **yes** | Credit "USPTO / PatentsView" as a courtesy | **unverified** (fetch blocked). Exception, 37 CFR 1.71: drawings and specs carrying a copyright notice. We store abstracts only |
| **OEIS** | sequence name + first terms | CC BY-SA 4.0 | **yes**, CC BY-SA 4.0 | Credit "The On-Line Encyclopedia of Integer Sequences" and link to https://oeis.org/ or the sequence (e.g. A000108) | verified: [oeis.org/LICENSE](https://oeis.org/LICENSE) (EULA approved 2023-02-24) |
| **Stack Exchange** | question + accepted answer | CC BY-SA 2.5 / 3.0 / 4.0, by post date | **yes**, CC BY-SA (4.0 for the pack; older posts are compatible forward) | Per post: link to the question, author name, link to their profile | **unverified** (fetch blocked). Also check whether Stack Exchange's 2023–24 API/dump terms limit redistributing API-sourced content |
| **NASA** (NTRS) | report text/abstracts | mostly US-government public domain; contractor and journal works can be copyrighted | **yes, filtered**: only reports NTRS marks as publicly available, no copyright | Credit NASA. No NASA insignia | **unverified** (fetch blocked). Code default: public domain; should be per report |
| **NIST** | SRD records, publications | SRD is **copyrighted** (15 USC 290e); NIST technical-series publications are generally US-government works | **no** for SRD; publications maybe | per NIST's statement | **unverified** (fetch blocked). Code default: `LicenseRef-unknown` |
| **Materials Project** | computed material properties | CC BY 4.0 (believed) | **likely yes** | Cite Jain et al., *APL Materials* 1, 011002 (2013), plus "Materials Project" | **unverified** (fetch blocked) |
| **Project Gutenberg** | full book text | public domain **in the US**; may be copyrighted elsewhere | **yes, with the header stripped**: either keep the full PG license text or remove every "Project Gutenberg" mark | Credit isn't required for PD text. The PG trademark rules apply if you keep its name | **unverified** (fetch blocked) |
| **FineWeb-Edu** | full web page text | dataset: ODC-By 1.0, subject to Common Crawl's terms of use; pages keep their own copyright | **flag**: the dataset license doesn't clear the underlying pages | Credit "FineWeb-Edu (HuggingFaceFW), ODC-By 1.0" | **unverified** (fetch blocked) |
| AskNature, Thingiverse, GitHub code | scraped pages / design descriptions / source files | per item, often all-rights-reserved or various | **no** | n/a | not in the task list. Check row counts before building any pack |
| **LLM rewrites** (compressed, dreamed, leveled) | generated text | whatever the source rows' licenses force. Share-alike propagates | with their source | with their source | Mixed-source "dreamed" rows default to `LicenseRef-unknown` in code: **exclude from packs** |

`lore_core::default_license` holds the per-source defaults; `articles.license`
overrides them per row. `lore export --licenses …` already filters on them, and
pack builds should do the same.

## Bundled in the binary

| What | License |
|---|---|
| IBM Plex Sans, IBM Plex Mono (`crates/lore-web/assets/fonts`) | SIL Open Font License 1.1: redistribution allowed, ship the OFL text |
| Source Serif (`assets/fonts`) | SIL OFL 1.1 |
| SQLite (bundled by `rusqlite`) | public domain |
| OpenSSL (linked dynamically, from the OS) | Apache-2.0 (OpenSSL 3) |

## Rust dependencies

From `cargo metadata` on 2026-12-15: 265 third-party crates, all permissive.

| License | Crates |
|---|---|
| MIT OR Apache-2.0 (incl. spelling variants) | 159 |
| MIT | 55 |
| Unicode-3.0 | 18 |
| Apache-2.0 | 14 |
| Unlicense OR MIT | 4 |
| ISC / BSD-2/3-Clause / Zlib / BSL-1.0 / 0BSD (some as OR options) | 15 |

There's no GPL, LGPL, MPL or AGPL anywhere in the tree. `ring` is
Apache-2.0 AND ISC, and `matchit`/`encoding_rs` include BSD-3-Clause. All of
these are fine under either code license below. A `cargo deny` config with an
allow-list of exactly these would keep it that way in CI.

## Code license: recommendation

**Apache-2.0.** Every dependency is compatible with it, and it adds an explicit
patent grant, which matters for a project that ships embeddings and search over
patents. MIT would also work and is shorter. Note that the root `Cargo.toml`
already says `license = "MIT"` in `[workspace.package]`. Whichever is chosen,
make that field and a `LICENSE` file agree. **This decision is cam's; no LICENSE
file has been added.**
