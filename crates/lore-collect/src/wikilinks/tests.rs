use super::*;
use crate::clean::make_slug;
use crate::wikipedia::strip_wikitext;

fn l(target: &str, anchor: &str) -> RawLink {
    RawLink { target: target.into(), anchor: anchor.into() }
}

fn links(t: &str) -> Vec<RawLink> {
    strip_with_links(t).1
}

#[test]
fn link_forms() {
    assert_eq!(links("[[Hydrogen|hydrogen]] gas"), vec![l("Hydrogen", "hydrogen")]);
    assert_eq!(links("[[Physics]]"), vec![l("Physics", "Physics")]);
    assert_eq!(links("[[atom]]s and"), vec![l("Atom", "atoms")]);
    assert_eq!(links("[[Entropy#Statistical|disorder]]"), vec![l("Entropy", "disorder")]);
    // No pipe: the body shows the raw text, section and all.
    assert_eq!(links("[[Entropy#History]]"), vec![l("Entropy", "Entropy#History")]);
    assert_eq!(links("[[#Notes|below]]"), vec![l("", "below")]);
    assert_eq!(links("[[heat_engine|engines]]"), vec![l("Heat engine", "engines")]);
}

#[test]
fn skipped_forms() {
    assert!(links("[[Category:Physics]]").is_empty());
    assert!(links("[[File:X.png|thumb|caption with [[Atom]]]]").is_empty());
    assert!(links("[[Image:X.png]]").is_empty());
    // Links inside templates never reach the body.
    assert!(links("{{Infobox|field=[[Atom]] {{nested|[[Ion]]}}}} text").is_empty());
}

#[test]
fn refs_and_tables_keep_links() {
    // Stored bodies lose <ref> contents, so links there are not emitted;
    // a self-closing <ref name=x/> doesn't open a ref.
    assert!(links("x<ref>see [[Atom]]</ref>").is_empty());
    assert_eq!(links("a<ref name=\"n\" /> [[Ion]]<ref>[[X]]</ref> [[Atom]]"), vec![l("Ion", "Ion"), l("Atom", "Atom")]);
    assert_eq!(
        links("{|\n|-\n| [[Hydrogen|H]] || [[Helium]]\n|}"),
        vec![l("Hydrogen", "H"), l("Helium", "Helium")]
    );
}

#[test]
fn anchors_appear_in_stripped_body() {
    let samples = [
        "The '''[[atom]]s''' of [[Hydrogen|hydrogen]] and [[Entropy#X|disorder]].",
        "{{cite|[[A]]}} a [[heat  engine|heat\tengine]] <ref name=x>[[Ion]]</ref> end",
        "== Head ==\n[[Category:Foo]] [[File:a.jpg|thumb|[[B]]]] [[Carbon]]",
        "{|\n| [[Neon]] |}\n<!-- [[Hidden]] --> [[Argon]]",
    ];
    for s in samples {
        let (body, ls) = strip_with_links(s);
        // Mirror is exact.
        assert_eq!(body, strip_wikitext(s), "mirror drift on {s:?}");
        let cleaned = crate::clean::clean_text(&body);
        for l in ls {
            assert!(cleaned.contains(&l.anchor), "{:?} not in {cleaned:?}", l.anchor);
        }
    }
}

#[test]
fn normalize() {
    assert_eq!(normalize_title(" heat_engine "), "Heat engine");
    assert_eq!(normalize_title(":Foo#Bar"), "Foo");
    assert_eq!(normalize_title("#Bar"), "");
    assert_eq!(normalize_title("électron"), "Électron");
}

#[test]
fn namespaces() {
    assert!(is_namespaced("Wikipedia:About"));
    assert!(is_namespaced("Fr:Atome"));
    assert!(is_namespaced("User talk:X"));
    assert!(!is_namespaced("Star Trek: Voyager"));
    assert!(!is_namespaced("Entropy"));
}

#[test]
fn slug_matches_importer() {
    // The builder trusts lore's stored slugs; they came from make_slug(title, 80).
    for t in ["Entropy", "Heat engine", "C++", "Schrödinger equation", "Euler's theorem"] {
        assert_eq!(make_slug(t, 80), slug::slugify(t).chars().take(80).collect::<String>().trim_end_matches('-'));
    }
    assert_eq!(make_slug("Heat engine", 80), "heat-engine");
}

#[test]
fn meta() {
    let (img, ib) = page_meta("{{Infobox element\n| image = Hydrogen_discharge.jpg\n}}\n[[File:Other.png]]");
    assert!(ib);
    assert_eq!(img.as_deref(), Some("Hydrogen discharge.jpg"));
    // Non-ASCII before the match must not shift offsets (İ lowercases to 3 bytes).
    let (img, _) = page_meta("四İİ [[File:Ç.png]] [[Image:x.jpg]]");
    assert_eq!(img.as_deref(), Some("Ç.png"));
    let (img, ib) = page_meta("Text [[File:Carnot.svg|thumb|x]]");
    assert!(!ib);
    assert_eq!(img.as_deref(), Some("Carnot.svg"));
}

const DUMP: &str = r#"<mediawiki>
<page><title>Entropy</title><ns>0</ns><revision><text>'''Entropy''' relates to [[heat]] and [[Thermo dynamics|thermodynamics]], see [[Ludwig Boltzmann|Boltzmann]] and [[heat]] again, [[Entropy|itself]], [[Category:Physics]], [[fr:Entropie]], [[#Notes|notes]].</text></revision></page>
<page><title>Heat</title><ns>0</ns><revision><text>[[Entropy]] and {{t|[[Temperature]]}} and [[Temperature]]s.</text></revision></page>
<page><title>Thermo dynamics</title><ns>0</ns><redirect title="Thermodynamics" /><revision><text>#REDIRECT [[Thermodynamics]]</text></revision></page>
<page><title>Thermodynamics</title><ns>0</ns><revision><text>[[Heat]]</text></revision></page>
<page><title>Talk:Heat</title><ns>1</ns><revision><text>[[Entropy]]</text></revision></page>
<page><title>Temperature</title><ns>0</ns><revision><text>[[Heat]]</text></revision></page>
</mediawiki>"#;

#[test]
fn build_fixture() {
    let titles: HashMap<String, String> = [
        ("Entropy", "entropy"),
        ("Heat", "heat"),
        ("Thermodynamics", "thermodynamics"),
        ("Temperature", "temperature"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let dir = std::env::temp_dir().join(format!("lore-links-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("links.db");
    let st = build_links(DUMP.as_bytes(), &titles, &out, None).unwrap();
    install(&out).unwrap();
    assert!(st.complete);
    assert_eq!(st.pages_scanned, 6);
    assert_eq!(st.redirects, 1);
    assert_eq!(st.sources_matched, 4);
    assert_eq!(st.resolved_via_redirect, 1);
    assert_eq!(st.dropped_not_in_lore, 1); // Ludwig Boltzmann
    assert_eq!(st.dropped_self, 1);
    assert_eq!(st.dropped_namespace, 0); // fr: interwikis are dropped by the stripper now
    assert_eq!(st.dropped_section_only, 1);

    let c = Connection::open(&out).unwrap();
    let rows: Vec<(String, String)> = c
        .prepare("SELECT anchor, dst FROM links WHERE src='entropy' ORDER BY ord")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        rows,
        vec![("heat".into(), "heat".into()), ("thermodynamics".into(), "thermodynamics".into())]
    );
    let heat: Vec<(String, String)> = c
        .prepare("SELECT anchor, dst FROM links WHERE src='heat' ORDER BY ord")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(heat, vec![("Entropy".into(), "entropy".into()), ("Temperatures".into(), "temperature".into())]);
    let back: i64 = c.query_row("SELECT COUNT(*) FROM links WHERE dst='heat'", [], |r| r.get(0)).unwrap();
    assert_eq!(back, 3);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn refs_parsed() {
    let t = r#"A.<ref name="c1">{{cite journal |last=Clausius |first=R. |title=On the [[heat|Moving Force]] of Heat |journal=Phil. Mag. |year=1851 |doi=10.1080/x}}</ref> B.<ref name="c1"/> C.<ref>Plain note, see [https://ex.org/p here].</ref><references/>"#;
    let r = extract_refs(t);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].name.as_deref(), Some("c1"));
    assert_eq!(r[0].author.as_deref(), Some("Clausius, R."));
    assert_eq!(r[0].title.as_deref(), Some("On the Moving Force of Heat"));
    assert_eq!(r[0].url.as_deref(), Some("https://doi.org/10.1080/x"));
    assert_eq!(r[0].text, "Clausius, R. 1851. On the Moving Force of Heat. Phil. Mag");
    assert_eq!(r[1].text, "Plain note, see here.");
    assert_eq!(r[1].url.as_deref(), Some("https://ex.org/p"));
}

#[test]
fn external_links() {
    let t = "x [https://a.org A site] <ref>[https://in.ref no]</ref> {{cite|[https://tpl no]}}\n== External links ==\n* [http://b.org]";
    assert_eq!(
        extract_external(t),
        vec![("https://a.org".into(), Some("A site".into())), ("http://b.org".into(), None)]
    );
}

#[test]
fn categories_and_sections() {
    let t = "x\n== History ==\ny\n=== Early [[work]] ===\n==Notes==\n[[Category:Thermodynamics|S]] [[category:state_functions]] [[Category:Thermodynamics]]";
    assert_eq!(extract_categories(t), vec!["Thermodynamics".to_string(), "State functions".into()]);
    assert_eq!(
        extract_sections(t),
        vec![(2, "History".to_string()), (3, "Early work".into()), (2, "Notes".into())]
    );
}

#[test]
fn sections_tolerate_rule_lines() {
    assert_eq!(extract_sections("=====\n======\n== A ==\n"), vec![(2, "A".to_string())]);
}

#[test]
fn recased_titles_match_by_slug_with_importer_rules() {
    let filler = "Engines and the transfer of heat between bodies. ".repeat(10);
    let dump = format!(r#"<mediawiki>
<page><title>Heat Engine (thermo)</title><ns>0</ns><revision><text>short page with the same slug</text></revision></page>
<page><title>Heat engine (thermo)</title><ns>0</ns><revision><text>{filler} See [[Carnot Cycle]].</text></revision></page>
<page><title>Carnot Cycle</title><ns>0</ns><redirect title="Carnot cycle" /><revision><text>#REDIRECT [[Carnot cycle]]</text></revision></page>
<page><title>Carnot cycle</title><ns>0</ns><revision><text>{filler} Back to [[heat engine (thermo)|engines]].</text></revision></page>
</mediawiki>"#);
    // Stored titles were re-cased after import; slugs are the importer's.
    let titles: HashMap<String, String> = [
        ("Heat Engine (Thermo)", "heat-engine-thermo"),
        ("Carnot Cycle", "carnot-cycle"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let dir = std::env::temp_dir().join(format!("lore-links-recase-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("links.db");
    let st = build_links(dump.as_bytes(), &titles, &out, None).unwrap();
    // The short page is under the importer's length floor, so the real one claims the slug.
    assert_eq!(st.sources_rejected, 1);
    assert_eq!((st.sources_matched, st.sources_by_slug), (2, 2));
    let c = Connection::open(out.with_extension("db.tmp")).unwrap();
    let rows: Vec<(String, String, String)> = c
        .prepare("SELECT src, anchor, dst FROM links ORDER BY src, ord")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        rows,
        vec![
            ("carnot-cycle".into(), "engines".into(), "heat-engine-thermo".into()),
            ("heat-engine-thermo".into(), "Carnot Cycle".into(), "carnot-cycle".into()),
        ]
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn aliases_follow_chains() {
    let r: HashMap<String, String> = [
        ("Mitochondria", "Mitochondrion"),
        ("USA", "United States of America"),
        ("United States of America", "United States"),
        ("Loop A", "Loop B"),
        ("Loop B", "Loop A"),
        ("Gone", "Not In Lore"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let slugs: HashSet<&str> = ["mitochondrion", "united-states"].into_iter().collect();
    assert_eq!(resolve_alias("Mitochondria", &r, &slugs), Some(("mitochondrion".into(), 1)));
    assert_eq!(resolve_alias("USA", &r, &slugs), Some(("united-states".into(), 2)));
    assert_eq!(resolve_alias("Loop A", &r, &slugs), None);
    assert_eq!(resolve_alias("Gone", &r, &slugs), None);
    assert_eq!(resolve_alias("Mitochondrion", &r, &slugs), None);
}

#[test]
fn build_aliases_from_xml() {
    let xml = r#"<mediawiki>
<page><title>Mitochondria</title><ns>0</ns><redirect title="Mitochondrion" /><revision><text>#REDIRECT [[Mitochondrion]]</text></revision></page>
<page><title>Mitochondrion</title><ns>0</ns><revision><text>An organelle.</text></revision></page>
<page><title>WWII</title><ns>0</ns><redirect title="World War II" /><revision><text>x</text></revision></page>
<page><title>Talk:WWII</title><ns>1</ns><redirect title="Talk:World War II" /><revision><text>x</text></revision></page>
<page><title>Thermodinamics</title><ns>0</ns><redirect title="Thermodynamics#History" /><revision><text>x</text></revision></page>
</mediawiki>"#;
    let titles: HashMap<String, String> = [
        ("Mitochondrion", "mitochondrion"),
        ("World War II", "world-war-ii"),
        ("Thermodynamics", "thermodynamics"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let dir = std::env::temp_dir().join(format!("lore-aliases-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("aliases.db");
    let st = build_aliases(xml.as_bytes(), &titles, &out, None).unwrap();
    assert!(st.complete);
    assert_eq!((st.redirects, st.resolved, st.aliases_kept), (3, 3, 3));
    install(&out).unwrap();
    let c = Connection::open(&out).unwrap();
    let get = |k: &str| -> Option<String> {
        c.query_row("SELECT slug FROM aliases WHERE alias_slug = ?1", [k], |r| r.get(0)).ok()
    };
    assert_eq!(get("mitochondria").as_deref(), Some("mitochondrion"));
    assert_eq!(get("wwii").as_deref(), Some("world-war-ii"));
    assert_eq!(get("thermodinamics").as_deref(), Some("thermodynamics"));
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn alias_conflicts_prefer_acronyms() {
    let r: HashMap<String, String> = [("GdP", "Gadolinium phosphide"), ("GDP", "Gross domestic product")]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert!(alias_pref("GDP") < alias_pref("GdP"));
    let mut xml = String::from("<mediawiki>");
    for (a, b) in &r {
        xml += &format!("<page><title>{a}</title><ns>0</ns><redirect title=\"{b}\" /></page>");
    }
    xml += "</mediawiki>";
    let titles: HashMap<String, String> = [("Gadolinium phosphide", "gadolinium-phosphide"), ("Gross domestic product", "gross-domestic-product")]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    let dir = std::env::temp_dir().join(format!("lore-aliases-pref-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("aliases.db");
    let st = build_aliases(xml.as_bytes(), &titles, &out, None).unwrap();
    assert_eq!((st.conflicts, st.aliases_kept), (1, 1));
    let c = Connection::open(out.with_extension("db.tmp")).unwrap();
    let got: String = c.query_row("SELECT slug FROM aliases WHERE alias_slug = \"gdp\"", [], |r| r.get(0)).unwrap();
    assert_eq!(got, "gross-domestic-product");
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}
