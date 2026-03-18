# lore-cli TODOs

## Done
- [x] CLI skeleton with clap (all subcommands defined)
- [x] `lore stats` — prints article counts by stage

## TODO
- [ ] Global --db flag (default: data/lore.db), auto-create data/ dir
- [ ] `lore collect <source>` — dispatch to collector, progress bar
- [ ] `lore embed` — run embedding pipeline on all unembedded articles
- [ ] `lore entities extract` — run entity extraction
- [ ] `lore entities graph` — build co-occurrence graph
- [ ] `lore link` — generate see-also links from embedding KNN
- [ ] `lore synth compressed` — run NREM synthesis
- [ ] `lore synth dreamed` — run cross-domain synthesis
- [ ] `lore synth leveled` — run multi-level synthesis
- [ ] `lore export --format gtok` — export tokenized corpus for gaia
- [ ] `lore export --format jsonl` — export for HuggingFace
- [ ] `lore serve` — start axum dev server
- [ ] `lore publish` — generate static site
- [ ] `lore search <query>` — CLI search (prints matching articles)
- [ ] `lore article <slug>` — print a single article to stdout
- [ ] `lore dedup` — run dedup detection and report
