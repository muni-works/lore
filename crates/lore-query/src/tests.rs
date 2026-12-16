use super::*;

// Rows go in with raw SQL rather than `Article` literals, so adding fields to
// `lore_core::Article` doesn't break these tests.
fn insert(db: &LoreDb, slug: &str, title: &str, body: &str, stage: &str, parent: Option<&str>) {
    db.conn()
        .execute(
            "INSERT INTO articles (slug, title, body, stage, source, parent_slug, domains, created_at)
             VALUES (?1, ?2, ?3, ?4, 'wikipedia', ?5, '[\"physics\"]', '2026-01-01T00:00:00Z')",
            params![slug, title, body, stage, parent],
        )
        .unwrap();
}

fn link(db: &LoreDb, src: &str, dst: &str) {
    db.conn()
        .execute(
            "INSERT INTO article_links (src_slug, dst_slug, relation) VALUES (?1, ?2, 'related')",
            params![src, dst],
        )
        .unwrap();
}

fn fixture() -> Lore {
    let db = LoreDb::open_memory().unwrap();
    insert(&db, "entropy", "Entropy", "Entropy measures disorder in thermodynamics.", "raw", None);
    insert(&db, "entropy-intro", "Entropy (intro)", "Entropy is how messy things get.", "leveled", Some("entropy"));
    insert(&db, "entropy-expert", "Entropy (expert)", "Entropy S = k ln W.", "leveled", Some("entropy"));
    insert(&db, "entropy-compressed", "Entropy (compressed)", "Disorder.", "compressed", Some("entropy"));
    // a derived row whose suffix isn't a level: ignored by the index
    insert(&db, "entropy-dream", "Entropy dream", "x", "leveled", Some("entropy"));
    insert(&db, "heat", "Heat", "Heat flows from hot to cold; see entropy.", "raw", None);
    insert(&db, "Heat-dup", "heat", "A duplicate title about entropy.", "raw", None);
    insert(&db, "temperature", "Temperature", "Temperature and heat.", "raw", None);
    link(&db, "entropy", "heat");
    link(&db, "temperature", "entropy");
    link(&db, "entropy", "entropy-intro");
    Lore::from_pool(vec![db], None).unwrap()
}

fn hit(slug: &str, title: &str) -> Hit {
    Hit {
        slug: slug.into(),
        title: title.into(),
        source: "wikipedia".into(),
        domains: vec![],
        snippet: format!("{slug} snippet"),
    }
}

fn slugs(h: &[Hit]) -> Vec<&str> {
    h.iter().map(|h| h.slug.as_str()).collect()
}

#[test]
fn fts_query_quotes_tokens() {
    assert_eq!(fts_query("foo-bar \"baz"), Some("\"foo\" \"bar\" \"baz\"".into()));
    assert_eq!(fts_query("  ()  "), None);
}

#[test]
fn slugify_matches_slugs() {
    assert_eq!(slugify("  General Relativity! "), "general-relativity");
    assert_eq!(slugify("C++ (language)"), "c-language");
}

#[test]
fn level_parse() {
    assert_eq!(Level::parse("Intro"), Some(Level::Intro));
    assert_eq!(Level::parse("compressed"), Some(Level::Core));
    assert_eq!(Level::parse("core"), Some(Level::Core));
    assert_eq!(Level::parse("original"), Some(Level::Original));
    assert_eq!(Level::parse("nope"), None);
}

#[test]
fn fuse_rewards_agreement() {
    // b is 2nd in both lists, a is 1st in only one: b wins.
    let fts = vec![hit("a", "A"), hit("b", "B")];
    let vec = vec![hit("c", "C"), hit("b", "B")];
    let out = fuse(fts, vec, None, 10);
    assert_eq!(slugs(&out)[0], "b");
    assert_eq!(out.len(), 3);
}

#[test]
fn fuse_pins_exact_slug() {
    let fts = vec![hit("x", "X"), hit("b", "B")];
    let vec = vec![hit("b", "B"), hit("c", "C")];
    let out = fuse(fts, vec, Some("x"), 10);
    assert_eq!(slugs(&out), vec!["x", "b", "c"]);
}

#[test]
fn fuse_prefers_fts_row_and_dedupes_titles() {
    let mut f = hit("a", "Alpha");
    f.snippet = "fts snippet".into();
    let fts = vec![f];
    let vec = vec![hit("a", "Alpha"), hit("a2", "ALPHA"), hit("z", "Zed")];
    let out = fuse(fts, vec, None, 10);
    assert_eq!(slugs(&out), vec!["a", "z"]);
    assert_eq!(out[0].snippet, "fts snippet");
}

#[test]
fn fuse_respects_limit() {
    let fts = (0..10).map(|i| hit(&format!("f{i}"), &format!("F{i}"))).collect();
    let vec = (0..10).map(|i| hit(&format!("v{i}"), &format!("V{i}"))).collect();
    assert_eq!(fuse(fts, vec, None, 5).len(), 5);
}

#[test]
fn levels_index() {
    let lore = fixture();
    let lv = &lore.levels;
    assert_eq!(lv.base("entropy-intro"), "entropy");
    assert_eq!(lv.base("entropy"), "entropy");
    assert!(!lv.parent.contains_key("entropy-dream"));
    let order: Vec<Level> = lv.versions("entropy").into_iter().map(|(l, _)| l).collect();
    assert_eq!(order, vec![Level::Original, Level::Core, Level::Intro, Level::Expert]);
    assert!(lv.versions("heat").is_empty());
}

#[test]
fn get_article_levels() {
    let lore = fixture();
    let v = lore.get_article("entropy-intro", None).unwrap().unwrap();
    assert_eq!(v.current, Level::Intro);
    assert_eq!(v.base, "entropy");
    assert_eq!(v.display_title, "Entropy");

    // switch level from any member of the family
    let v = lore.get_article("entropy-intro", Some(Level::Expert)).unwrap().unwrap();
    assert_eq!(v.article.slug, "entropy-expert");
    let v = lore.get_article("entropy-expert", Some(Level::Original)).unwrap().unwrap();
    assert_eq!(v.article.slug, "entropy");
    assert!(lore.get_article("entropy", Some(Level::Intermediate)).unwrap().is_none());
    assert!(lore.get_article("missing", None).unwrap().is_none());

    // no derived versions: level list empty, Original
    let v = lore.get_article("heat", None).unwrap().unwrap();
    assert!(v.levels.is_empty());
    assert_eq!(v.current, Level::Original);
}

#[test]
fn related_uses_links_both_ways_and_skips_versions() {
    let lore = fixture();
    let r = lore.related("entropy-expert").unwrap();
    let got: Vec<&str> = r.items.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(got.len(), 2);
    assert!(got.contains(&"heat") && got.contains(&"temperature"));
    assert_eq!(r.total, 2);
}

#[test]
fn search_exact_slug_first_then_titles() {
    let lore = fixture();
    let r = lore.search("entropy", 10).unwrap();
    assert!(!r.semantic);
    assert_eq!(r.hits[0].slug, "entropy");
    // title dedupe: only one of Heat / heat
    let heats = r.hits.iter().filter(|h| h.title.eq_ignore_ascii_case("heat")).count();
    assert!(heats <= 1);
    // body matches carry FTS highlight markers
    assert!(r.hits.iter().any(|h| h.snippet.contains(MARK_START)));
    assert!(!r.hits[1].plain_snippet().contains(MARK_START));
    assert!(lore.search("()", 10).unwrap().hits.is_empty());
}

#[test]
fn random_finds_something() {
    let lore = fixture();
    assert!(lore.random().unwrap().is_some());
}

#[test]
fn id_titles_read_from_body() {
    let db = LoreDb::open_memory().unwrap();
    insert(&db, "w2033442379", "W2033442379", "LIGO and gravitational waves\n\nThe idea of gravitational waves.", "raw", None);
    insert(&db, "1984", "1984", "1984 was a leap year.", "raw", None);
    link(&db, "1984", "w2033442379");
    let lore = Lore::from_pool(vec![db], None).unwrap();

    let hits = lore.search("gravitational", 5).unwrap().hits;
    assert_eq!(hits[0].title, "LIGO and gravitational waves");
    let v = lore.get_article("w2033442379", None).unwrap().unwrap();
    assert_eq!(v.display_title, "LIGO and gravitational waves");
    assert_eq!(lore.article("1984").unwrap().unwrap().title, "1984");
    let r = lore.related("1984").unwrap();
    assert_eq!(r.items[0].1, "LIGO and gravitational waves");
}

fn links_fixture() -> (Lore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lore-q-links-{}-{}", std::process::id(), rand_u64()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("links.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE links (src TEXT NOT NULL, ord INTEGER NOT NULL, anchor TEXT NOT NULL, dst TEXT NOT NULL,
                             PRIMARY KEY (src, ord)) WITHOUT ROWID;
         CREATE INDEX links_dst ON links (dst, src);
         INSERT INTO links VALUES ('entropy', 5, 'temperature', 'temperature'),
                                  ('entropy', 1, 'heat', 'heat'),
                                  ('heat', 0, 'entropy', 'entropy'),
                                  ('heat', 3, 'Entropy', 'entropy'),
                                  ('temperature', 2, 'entropy', 'entropy');
         CREATE TABLE refs (src TEXT NOT NULL, ord INTEGER NOT NULL, name TEXT, title TEXT, url TEXT, author TEXT,
                            date TEXT, work TEXT, text TEXT NOT NULL, PRIMARY KEY (src, ord)) WITHOUT ROWID;
         INSERT INTO refs VALUES ('entropy', 1, NULL, NULL, NULL, NULL, NULL, NULL, 'Plain note.'),
                                 ('entropy', 0, 'w', 'General properties', 'https://doi.org/x', 'Wehrl, A.', '1978', 'RMP',
                                  'Wehrl, A. 1978. General properties. RMP');
         CREATE TABLE page_meta (slug TEXT PRIMARY KEY, image TEXT, infobox INTEGER NOT NULL) WITHOUT ROWID;
         INSERT INTO page_meta VALUES ('entropy', 'Ice.jpg', 1);
         CREATE TABLE categories (src TEXT NOT NULL, ord INTEGER NOT NULL, name TEXT NOT NULL, PRIMARY KEY (src, ord)) WITHOUT ROWID;
         INSERT INTO categories VALUES ('entropy', 1, 'State functions'), ('entropy', 0, 'Thermodynamics');
         CREATE TABLE sections (src TEXT NOT NULL, ord INTEGER NOT NULL, level INTEGER NOT NULL, title TEXT NOT NULL, PRIMARY KEY (src, ord)) WITHOUT ROWID;
         INSERT INTO sections VALUES ('entropy', 0, 2, 'History'), ('entropy', 1, 3, 'Clausius');",
    )
    .unwrap();
    drop(c);
    (fixture().with_links(&path), dir)
}

#[test]
fn wikilinks_in_order() {
    let (l, dir) = links_fixture();
    assert!(l.links_enabled());
    let want = vec![("heat".to_string(), "heat".to_string()), ("temperature".into(), "temperature".into())];
    assert_eq!(l.links("entropy").unwrap(), want);
    // Derived versions resolve to the original's links.
    assert_eq!(l.links("entropy-intro").unwrap(), want);
    assert!(l.links("nope").unwrap().is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn backlinks_dedup_and_limit() {
    let (l, dir) = links_fixture();
    let (items, total) = l.backlinks("entropy", 10).unwrap();
    assert_eq!(total, 2);
    assert_eq!(items, vec![("heat".to_string(), "Heat".to_string()), ("temperature".into(), "Temperature".into())]);
    let (items, total) = l.backlinks("entropy-expert", 1).unwrap();
    assert_eq!((items.len(), total), (1, 2));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn links_missing_file_is_empty() {
    let l = fixture().with_links(std::path::Path::new("/nonexistent/links.db"));
    assert!(!l.links_enabled());
    assert!(l.links("entropy").unwrap().is_empty());
    assert_eq!(l.backlinks("entropy", 5).unwrap(), (vec![], 0));
}

#[test]
fn refs_meta_and_missing_tables() {
    let (l, dir) = links_fixture();
    let r = l.refs("entropy-intro").unwrap();
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].author.as_deref(), Some("Wehrl, A."));
    assert_eq!(r[1].text, "Plain note.");
    assert_eq!(l.page_meta("entropy").unwrap(), Some(PageMeta { image: Some("Ice.jpg".into()), infobox: true }));
    assert_eq!(l.page_meta("heat").unwrap(), None);
    assert_eq!(l.categories("entropy-expert").unwrap(), vec!["Thermodynamics".to_string(), "State functions".into()]);
    assert_eq!(l.sections("entropy").unwrap(), vec![(2, "History".to_string()), (3, "Clausius".into())]);
    // ext_links table absent in this fixture: empty, not an error.
    assert!(l.external_links("entropy").unwrap().is_empty());
    std::fs::remove_dir_all(dir).ok();
}

fn src_hit(slug: &str, title: &str, source: &str) -> Hit {
    let mut h = hit(slug, title);
    h.source = source.into();
    h
}

#[test]
fn rank_norm_and_exact() {
    assert_eq!(rank::norm("  Black-Hole!! "), "black hole");
    let r = Ranker::new("how vaccines", HashMap::new());
    assert!(!r.exact("Vaccine"));
    let r = Ranker::new("vaccines", HashMap::new());
    assert!(r.exact("Vaccine"));
    assert!(r.exact("Vaccines (intro)"));
    assert!(!r.exact("Vaccine hesitancy"));
    assert!(Ranker::new("DNA", HashMap::new()).exact("DNA"));
    assert!(!Ranker::plain().exact("anything"));
}

#[test]
fn rank_source_weights() {
    assert_eq!(rank::source_weight("wikipedia"), 1.0);
    assert!(rank::source_weight("openalex") < 1.0);
    assert!(rank::source_weight("patent") < rank::source_weight("arxiv"));
    assert!(rank::source_weight("oeis") < rank::source_weight("s2orc"));
}

#[test]
fn rank_popularity_lifts_linked_article() {
    // equal fused scores; the linked-to article wins
    let indeg = HashMap::from([("vaccine".to_string(), 20_000u32)]);
    let r = Ranker::new("how do vaccines work", indeg);
    let out = r.order(
        vec![(hit("vaccine-trial", "Vaccine trial"), 0.02), (hit("vaccine", "Vaccine"), 0.02)],
        None,
    );
    assert_eq!(slugs(&out)[0], "vaccine");
}

#[test]
fn rank_demotes_navigation_unless_asked() {
    let r = Ranker::new("mercury", HashMap::new());
    let d = hit("mercury-d", "Mercury (disambiguation)");
    let l = hit("list-m", "List of mercury compounds");
    let p = hit("mercury-planet", "Mercury (planet)");
    assert!(r.prior(&d) < r.prior(&p));
    assert!(r.prior(&l) < r.prior(&p));
    let r = Ranker::new("list of mercury compounds", HashMap::new());
    assert!(r.prior(&l) > r.prior(&p));
    let r = Ranker::new("mercury disambiguation", HashMap::new());
    assert!(r.prior(&d) >= r.prior(&p));
}

#[test]
fn rank_exact_title_beats_better_rrf() {
    let r = Ranker::new("entropy", HashMap::new());
    let out = r.order(
        vec![(hit("entropy-info", "Entropy (information theory)"), 0.033), (hit("entropy", "Entropy"), 0.016)],
        None,
    );
    assert_eq!(slugs(&out)[0], "entropy");
}

#[test]
fn rank_caps_patents() {
    let scored: Vec<(Hit, f32)> = (0..8)
        .map(|i| (src_hit(&format!("p{i}"), &format!("P{i}"), "patent"), 1.0 - i as f32 * 0.01))
        .chain((0..8).map(|i| (hit(&format!("w{i}"), &format!("W{i}")), 0.1 - i as f32 * 0.001)))
        .collect();
    let out = Ranker::new("transformer neural network", HashMap::new()).order(scored.clone(), None);
    let top: Vec<_> = out.iter().take(10).filter(|h| h.source == "patent").collect();
    assert_eq!(top.len(), 2);
    assert_eq!(out.len(), 16);
    // the patents that were pushed out come right after the window, in order
    assert_eq!(out[10].slug, "p2");
    let out = Ranker::new("transformer patent", HashMap::new()).order(scored, None);
    assert_eq!(out.iter().take(10).filter(|h| h.source == "patent").count(), 8);
}

#[test]
fn rank_plain_is_rrf() {
    let r = Ranker::plain();
    let out = r.order(
        vec![(src_hit("p", "List of x (disambiguation)", "patent"), 0.5), (hit("w", "W"), 0.1)],
        None,
    );
    assert_eq!(slugs(&out), vec!["p", "w"]);
}

#[test]
fn rank_pinned_stays_first() {
    let r = Ranker::new("q", HashMap::from([("b".to_string(), 1_000_000u32)]));
    let out = r.order(vec![(hit("a", "A"), 0.01), (hit("b", "B"), 0.02)], Some("a"));
    assert_eq!(slugs(&out), vec!["a", "b"]);
}

#[test]
fn rank_specific_queries_fade_priors() {
    let w = |q: &str| rank::norm(q).split(' ').map(String::from).collect::<Vec<_>>();
    assert_eq!(rank::specificity(&w("how do vaccines work")), 0.0);
    assert_eq!(rank::specificity(&w("neuro pid controller")), 0.5);
    assert_eq!(rank::specificity(&w("improving adam stochastic optimizer")), 1.0);
    // a specific query lets a patent beat a popular wiki page on equal RRF
    let indeg = HashMap::from([("adam".to_string(), 5_000u32)]);
    let r = Ranker::new("improving adam stochastic optimizer", indeg);
    let out = r.order(
        vec![(hit("adam", "Adam"), 0.02), (src_hit("p1", "Improving Adam", "patent"), 0.021)],
        None,
    );
    assert_eq!(slugs(&out)[0], "p1");
}

#[test]
fn backlink_sample_and_which_link_to() {
    let (l, dir) = links_fixture();
    let mut s = l.backlink_sample("entropy-intro", 10).unwrap();
    s.sort();
    assert_eq!(s, vec!["heat".to_string(), "temperature".to_string()]);
    assert!(!l.backlink_sample("entropy", 1).unwrap().is_empty());
    let w = l.which_link_to("entropy", &["heat".into(), "nope".into()]).unwrap();
    assert_eq!(w.into_iter().collect::<Vec<_>>(), vec!["heat".to_string()]);
    let t = l.titles(&["heat".into(), "missing".into()]).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(t["heat"].1, "Heat");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn singulars_cover_common_plurals() {
    assert!(singulars("mitochondria").contains(&"mitochondrion".to_string()));
    assert!(singulars("bacteria").contains(&"bacterium".to_string()));
    assert!(singulars("fungi").contains(&"fungus".to_string()));
    assert_eq!(singulars("stories")[0], "story");
    assert!(singulars("black-holes").contains(&"black-hole".to_string()));
    assert!(singulars("boxes").contains(&"box".to_string()));
    // no -s stripping on -ss / -us / -is, nor on short words
    assert!(!singulars("glass").contains(&"glas".to_string()));
    assert!(!singulars("virus").contains(&"viru".to_string()));
    assert!(!singulars("analysis").contains(&"analysi".to_string()));
    assert!(singulars("dna").is_empty());
}

fn with_aliases(lore: Lore, rows: &[(&str, &str)]) -> (Lore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lore-q-aliases-{}-{}", std::process::id(), rows.len()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("aliases.db");
    let _ = std::fs::remove_file(&p);
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch("CREATE TABLE aliases (alias_slug TEXT PRIMARY KEY, slug TEXT NOT NULL)").unwrap();
    for (a, s) in rows {
        c.execute("INSERT INTO aliases VALUES (?1, ?2)", params![a, s]).unwrap();
    }
    drop(c);
    (lore.with_aliases(&p), dir)
}

#[test]
fn aliases_pin_redirects_and_plurals() {
    let (lore, dir) = with_aliases(fixture(), &[("disorder", "entropy"), ("temperatures-x", "temperature")]);
    assert_eq!(lore.alias("disorder").as_deref(), Some("entropy"));
    assert_eq!(lore.alias("nope"), None);
    // redirect: pinned first even though the FTS title match would differ
    assert_eq!(lore.search("Disorder", 10).unwrap().hits[0].slug, "entropy");
    // plural falls back to the singular article
    assert_eq!(lore.search("temperatures", 10).unwrap().hits[0].slug, "temperature");
    // a real slug always wins over its alias
    assert_eq!(lore.pin_candidates("heat")[0], "heat");
    assert_eq!(lore.canonical_slug("disorder").unwrap().as_deref(), Some("entropy"));
    assert_eq!(lore.canonical_slug("heats").unwrap().as_deref(), Some("heat"));
    assert_eq!(lore.canonical_slug("zzz").unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn aliases_missing_file_or_table_is_noop() {
    let lore = fixture().with_aliases(std::path::Path::new("/nonexistent/aliases.db"));
    assert_eq!(lore.alias("disorder"), None);
    let (lore, dir) = {
        let dir = std::env::temp_dir().join(format!("lore-q-noalias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("empty.db");
        rusqlite::Connection::open(&p).unwrap().execute_batch("CREATE TABLE x (y)").unwrap();
        (fixture().with_aliases(&p), dir)
    };
    assert_eq!(lore.alias("disorder"), None);
    assert_eq!(lore.search("entropy", 10).unwrap().hits[0].slug, "entropy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn images_read_in_order_and_missing_is_empty() {
    assert!(fixture().with_images(std::path::Path::new("/nonexistent/images.db")).images("entropy").unwrap().is_empty());
    let dir = std::env::temp_dir().join(format!("lore-q-images-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("images.db");
    let _ = std::fs::remove_file(&p);
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "CREATE TABLE images (slug TEXT NOT NULL, ord INTEGER NOT NULL, file TEXT NOT NULL, caption TEXT NOT NULL,
          section TEXT NOT NULL, para INTEGER NOT NULL, kind TEXT NOT NULL, PRIMARY KEY (slug, ord)) WITHOUT ROWID;
         INSERT INTO images VALUES ('entropy', 1, 'B.jpg', '', 'history', 2, 'thumb');
         INSERT INTO images VALUES ('entropy', 0, 'A.jpg', 'Cap', '', 0, 'infobox');",
    )
    .unwrap();
    drop(c);
    let lore = fixture().with_images(&p);
    let v = lore.images("entropy").unwrap();
    assert_eq!(v.iter().map(|i| i.file.as_str()).collect::<Vec<_>>(), ["A.jpg", "B.jpg"]);
    assert_eq!((v[1].section.as_str(), v[1].para), ("history", 2));
    assert!(lore.images("heat").unwrap().is_empty());
    // a db without the table is not an error
    let q = dir.join("empty.db");
    rusqlite::Connection::open(&q).unwrap().execute_batch("CREATE TABLE IF NOT EXISTS x (y)").unwrap();
    assert!(fixture().with_images(&q).images("entropy").unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keyword_form_strips_question_scaffolding() {
    assert_eq!(keyword_form("how does photosynthesis work"), "photosynthesis");
    assert_eq!(keyword_form("What is the speed of light?"), "speed of light");
    assert_eq!(keyword_form("what is inflation"), "inflation");
    assert_eq!(keyword_form("how do airplanes fly"), "airplanes fly");
    // why/who/when/where ask about something other than the topic: whole
    assert_eq!(keyword_form("why is the sky blue"), "why is the sky blue");
    assert_eq!(keyword_form("who invented the telephone"), "who invented the telephone");
    // not questions, or nothing left: unchanged
    assert_eq!(keyword_form("the who"), "the who");
    assert_eq!(keyword_form("how the west was won"), "west was won");
    assert_eq!(keyword_form("what is the"), "what is the");
    assert_eq!(keyword_form("black hole"), "black hole");
}

#[test]
fn disambiguation_text_detected_by_opening() {
    use crate::rank::is_disambiguation_text as d;
    assert!(d("Python may refer to:  Snakes Pythonidae, a family"));
    assert!(d("Battery most often refers to:  Electric battery, a device"));
    assert!(d("AI commonly refers to artificial intelligence, which is intelligence demonstrated by machines.  Ai, ai, or AI may also refer to:"));
    assert!(!d("In economics, inflation is an increase in the average price of goods"));
    assert!(!d(".uk is the Internet country code top-level domain (ccTLD) for the United Kingdom."));
}

#[test]
fn body_disambiguation_gets_nav_prior() {
    let r = Ranker::new("python", HashMap::new());
    let d = hit("python", "Python");
    let base = r.prior(&d);
    let r = Ranker::new("python", HashMap::new()).with_nav(["python".to_string()].into_iter().collect());
    assert!(r.prior(&d) < base);
}

#[test]
fn textbook_hits_merge_under_lore() {
    let h = |s: &str| Hit { slug: s.into(), title: s.into(), source: "x".into(), domains: vec![], snippet: String::new() };
    let main: Vec<Hit> = (0..8).map(|i| h(&format!("w{i}"))).collect();
    let books = vec![h("b0"), h("w1"), h("b1")];
    let out = merge_textbook_hits(main.clone(), books, Some("w0"), 10);
    let slugs: Vec<&str> = out.iter().map(|x| x.slug.as_str()).collect();
    assert_eq!(slugs[0], "w0");
    assert_eq!(slugs[1], "w1");
    assert!(slugs.contains(&"b0") && slugs.iter().position(|s| *s == "b0").unwrap() > 1);
    assert_eq!(out.len(), 10); // 8 + b0 + b1, w1 deduped
    assert_eq!(merge_textbook_hits(main, vec![], None, 6).len(), 8);
}

#[test]
fn hits_merge_across_several_supplements() {
    let h = |s: &str| Hit { slug: s.into(), title: s.into(), source: "x".into(), domains: vec![], snippet: String::new() };
    let main: Vec<Hit> = (0..4).map(|i| h(&format!("w{i}"))).collect();
    let a = vec![h("a0"), h("w1"), h("same")];
    let b = vec![h("b0"), h("same"), h("b1")];
    let out = merge_supplement_hits(main, vec![a, vec![], b], Some("w0"), 20);
    let slugs: Vec<&str> = out.iter().map(|x| x.slug.as_str()).collect();
    assert_eq!(slugs[0], "w0");
    for s in ["a0", "b0", "b1", "same"] {
        assert!(slugs.contains(&s), "{s} missing from {slugs:?}");
    }
    assert_eq!(out.len(), 8, "w0..w3 a0 b0 same b1: w1 and same deduped");
}

/// A primary db plus two supplement dbs on disk: every supplement is searched,
/// its articles open by slug, and the license comes from the db that holds the
/// article (a row override in a supplement beats the source default).
#[test]
fn several_supplements_are_searched_and_open() {
    let dir = std::env::temp_dir().join(format!("lore-q-supps-{}-{}", std::process::id(), rand_u64()));
    std::fs::create_dir_all(&dir).unwrap();
    let mk = |name: &str, rows: &[(&str, &str, &str, &str)]| -> PathBuf {
        let p = dir.join(format!("{name}.db"));
        let db = LoreDb::open(p.to_str().unwrap()).unwrap();
        for (slug, title, body, source) in rows {
            db.conn()
                .execute(
                    "INSERT INTO articles (slug, title, body, stage, source, domains, created_at)
                     VALUES (?1, ?2, ?3, 'raw', ?4, '[]', '2026-01-01T00:00:00Z')",
                    params![slug, title, body, source],
                )
                .unwrap();
        }
        db.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;").unwrap();
        p
    };
    let nasa = mk(
        "nasa",
        &[
            ("19800018197", "19800018197", "Vibration analysis of the LDEF\n\nThe spacecraft structure.", "nasa"),
            ("shared", "Shared slug", "First supplement holds the spacecraft too.", "nasa"),
        ],
    );
    let oeis = mk(
        "oeis",
        &[
            ("a000045", "A000045", "Fibonacci numbers counted by a spacecraft clock.", "oeis"),
            ("shared", "Shared slug again", "Second supplement copy of the spacecraft row.", "oeis"),
        ],
    );
    {
        let db = LoreDb::open(oeis.to_str().unwrap()).unwrap();
        db.set_license("a000045", "CC0-1.0").unwrap();
        db.conn().execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
    }
    // a pack.json beside the nasa db whose license differs from the source default
    let nasa_dir = dir.join("nasa-pack");
    std::fs::create_dir_all(&nasa_dir).unwrap();
    std::fs::rename(&nasa, nasa_dir.join("lore.db")).unwrap();
    let nasa = nasa_dir.join("lore.db");
    std::fs::write(nasa_dir.join("pack.json"), r#"{"license":{"spdx":"LicenseRef-test-pack"}}"#).unwrap();
    assert_eq!(pack_license(&nasa).as_deref(), Some("LicenseRef-test-pack"));
    assert_eq!(pack_license(&oeis), None);
    let lore = fixture()
        .with_supplement(&nasa, &dir.join("no-vec"))
        .with_supplement(&dir.join("missing.db"), &dir.join("no-vec"))
        .with_supplement(&oeis, &dir.join("no-vec"));
    assert_eq!(lore.supplements(), 2, "a missing db is skipped");

    let r = lore.search("spacecraft", 10).unwrap();
    let got = slugs(&r.hits);
    assert!(got.contains(&"19800018197") && got.contains(&"a000045"), "{got:?}");
    assert_eq!(got.iter().filter(|s| **s == "shared").count(), 1);

    // primary first, then supplements in attach order
    assert_eq!(lore.article("entropy").unwrap().unwrap().source.to_string(), "wikipedia");
    let a = lore.article("19800018197").unwrap().unwrap();
    assert_eq!(a.source.to_string(), "nasa");
    assert_eq!(a.title, "Vibration analysis of the LDEF", "ID-like title from the body");
    assert_eq!(lore.article("a000045").unwrap().unwrap().source.to_string(), "oeis");
    assert_eq!(lore.article("shared").unwrap().unwrap().title, "Shared slug");
    assert!(lore.article("nope").unwrap().is_none());

    assert_eq!(lore.license_of("entropy").unwrap().as_deref(), Some("CC-BY-SA-4.0"));
    assert_eq!(lore.license_of("19800018197").unwrap().as_deref(), Some("LicenseRef-test-pack"), "the pack's license");
    assert_eq!(lore.license_of("a000045").unwrap().as_deref(), Some("CC0-1.0"), "row override, not the OEIS default");
    assert_eq!(lore.license_of("shared").unwrap().as_deref(), Some("LicenseRef-test-pack"), "the holder's pack");
    let c = lore.cited("a000045", None).unwrap().unwrap();
    assert_eq!((c.source.as_str(), c.license.as_str()), ("oeis", "CC0-1.0"));

    let counts = lore.source_counts().unwrap();
    let n = |s: &str| counts.iter().find(|c| c.source == s).map(|c| c.articles);
    assert_eq!((n("nasa"), n("oeis")), (Some(2), Some(2)));
    std::fs::remove_dir_all(&dir).unwrap();
}
