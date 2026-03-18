# lore-db TODOs

## Done
- [x] Schema: articles, entities, article_entities, article_links, entity_edges, article_embeddings
- [x] CRUD: upsert_article, get_article, list_by_stage
- [x] Links: insert_link, get_links
- [x] Embeddings: upsert_embedding, get_embedding
- [x] FTS5: search
- [x] Stats: count by stage
- [x] Tests: roundtrip, embedding, links, count

## TODO
- [ ] FTS5 triggers — auto-sync FTS index on article insert/update/delete
- [ ] Bulk insert — transaction wrapper for batch inserts (BEGIN/COMMIT)
- [ ] GTOK export — iterate articles by stage/mix, tokenize with gaia tokenizer, write GTOK
- [ ] JSONL export — one JSON object per line, for HuggingFace upload
- [ ] All embeddings iterator — for brute-force KNN scan
- [ ] Entity CRUD — insert_entity, get_entity, upsert_entity_edge
- [ ] Article-entity linking — insert_article_entity, get_entities_for_article
- [ ] Random article — SELECT ... ORDER BY RANDOM() LIMIT 1
- [ ] Pagination helpers — total pages, next/prev for list queries
- [ ] WAL mode — enable for concurrent reads during embedding/serving
