//! Social preview cards: the 1200x630 image a link shows when it is shared.
//!
//! One layout on a 72px margin: the mark and the host on top, the title set large
//! and flush left, a short rule and a caption at the foot. The type is big because
//! most previews are seen a few centimetres wide on a phone. Cards are drawn as SVG
//! and rasterised here, with the site's own fonts, so they need nothing installed.

use std::sync::{Arc, LazyLock};

use resvg::{tiny_skia, usvg};

const SANS: &[u8] = include_bytes!("../assets/og/plex-sans-600.ttf");
const MONO: &[u8] = include_bytes!("../assets/og/plex-mono-500.ttf");

pub const W: u32 = 1200;
pub const H: u32 = 630;
const M: f32 = 72.0; // margin
const COL: f32 = W as f32 - 2.0 * M; // text column
const TRACK: f32 = -0.022; // title letter-spacing, in em

const BG: &str = "#0b0907";
const FG: &str = "#e8e1d2";
const MU: &str = "#a08d70";
const AC: &str = "#e9b44c";
const RULE: &str = "#2a2119";

static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_font_data(SANS.to_vec());
    db.load_font_data(MONO.to_vec());
    Arc::new(db)
});

fn sans() -> ttf_parser::Face<'static> {
    ttf_parser::Face::parse(SANS, 0).expect("bundled font")
}

/// Text the title font can draw: other characters are dropped, runs of space joined.
fn drawable(face: &ttf_parser::Face, s: &str) -> String {
    let kept: String = s.chars().filter(|&c| c == ' ' || face.glyph_index(c).is_some()).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Width of `s` set in the title font at `size`.
fn width(face: &ttf_parser::Face, s: &str, size: f32) -> f32 {
    let em = face.units_per_em() as f32;
    s.chars()
        .map(|c| {
            let adv = face.glyph_index(c).and_then(|g| face.glyph_hor_advance(g)).unwrap_or(0) as f32;
            (adv / em + TRACK) * size
        })
        .sum()
}

/// Greedy line breaking at word spaces. `None` when a single word is wider than the column.
fn wrap(face: &ttf_parser::Face, s: &str, size: f32) -> Option<Vec<String>> {
    let mut lines: Vec<String> = vec![];
    for word in s.split(' ') {
        if width(face, word, size) > COL {
            return None;
        }
        match lines.last_mut() {
            Some(line) if width(face, &format!("{line} {word}"), size) <= COL => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    Some(lines)
}

/// The largest setting the title fits: (size, lines). Long titles step down and are
/// cut with an ellipsis at the smallest size.
fn fit(face: &ttf_parser::Face, title: &str) -> (f32, Vec<String>) {
    const STEPS: [(f32, usize); 5] = [(136.0, 2), (112.0, 2), (92.0, 3), (76.0, 3), (62.0, 4)];
    for (size, max) in STEPS {
        if let Some(lines) = wrap(face, title, size) {
            if lines.len() <= max {
                return (size, lines);
            }
        }
    }
    let (size, max) = STEPS[STEPS.len() - 1];
    // a word too long for the column is broken wherever it must be
    let mut lines = wrap(face, title, size).unwrap_or_else(|| {
        let mut out = vec![String::new()];
        for c in title.chars() {
            let last = out.last_mut().expect("one line");
            if width(face, &format!("{last}{c}"), size) > COL {
                out.push(c.to_string());
            } else {
                last.push(c);
            }
        }
        out
    });
    if lines.len() > max {
        lines.truncate(max);
        let last = lines.last_mut().expect("lines");
        while !last.is_empty() && width(face, &format!("{last}…"), size) > COL {
            last.pop();
        }
        *last = format!("{}…", last.trim_end());
    }
    (size, lines)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// What a card says. `lines` are the title, each with its colour.
struct Card<'a> {
    host: &'a str,
    size: f32,
    lines: Vec<(String, &'static str)>,
    caption: String,
}

fn svg(c: &Card) -> String {
    // the title sits on the foot: its last baseline is fixed and it grows upward
    let lead = c.size * 1.04;
    let last = 468.0;
    let mut title = String::new();
    for (i, (text, fill)) in c.lines.iter().enumerate() {
        let y = last - lead * (c.lines.len() - 1 - i) as f32;
        title.push_str(&format!(
            r#"<text x="{M}" y="{y}" font-family="IBM Plex Sans" font-weight="600" font-size="{}" letter-spacing="{}" fill="{fill}">{}</text>"#,
            c.size,
            TRACK * c.size,
            esc(text),
        ));
    }
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">
<rect width="{W}" height="{H}" fill="{BG}"/>
<g fill="{AC}"><rect x="{M}" y="72" width="26" height="10"/><rect x="{M}" y="93" width="46" height="10"/><rect x="{M}" y="114" width="66" height="10"/></g>
<text x="158" y="122" font-family="IBM Plex Sans" font-weight="600" font-size="58" letter-spacing="-1.6" fill="{FG}">lore<tspan fill="{AC}">.</tspan></text>
<text x="{right}" y="116" text-anchor="end" font-family="IBM Plex Mono" font-weight="500" font-size="27" fill="{MU}">{host}</text>
<rect x="{M}" y="160" width="{COL}" height="2" fill="{RULE}"/>
{title}
<rect x="{M}" y="512" width="112" height="6" fill="{AC}"/>
<text x="{M}" y="562" font-family="IBM Plex Mono" font-weight="500" font-size="27" letter-spacing="1.2" fill="{MU}">{caption}</text>
</svg>"#,
        right = W as f32 - M,
        host = esc(c.host),
        caption = esc(&c.caption),
    )
}

fn png(svg: &str) -> anyhow::Result<Vec<u8>> {
    let opt = usvg::Options { fontdb: FONTS.clone(), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &opt)?;
    let mut pixmap = tiny_skia::Pixmap::new(W, H).ok_or_else(|| anyhow::anyhow!("no pixmap"))?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
    Ok(pixmap.encode_png()?)
}

/// `https://lore.example/` as `lore.example`.
fn host_of(public_url: &str) -> &str {
    let rest = public_url.split("://").nth(1).unwrap_or(public_url);
    rest.split('/').next().unwrap_or(rest)
}

/// The card for an article: its title, with the source and license underneath.
pub fn article(public_url: &str, title: &str, source: &str, license: &str) -> anyhow::Result<Vec<u8>> {
    let face = sans();
    let title = drawable(&face, title);
    anyhow::ensure!(!title.is_empty(), "nothing in the title can be drawn");
    let (size, lines) = fit(&face, &title);
    let caption = [source, license].iter().filter(|s| !s.is_empty()).map(|s| s.to_uppercase()).collect::<Vec<_>>().join("  ·  ");
    png(&svg(&Card { host: host_of(public_url), size, lines: lines.into_iter().map(|l| (l, FG)).collect(), caption }))
}

/// The card for the site itself: the two lines from the front page.
pub fn site(public_url: &str, articles: &str) -> anyhow::Result<Vec<u8>> {
    let face = sans();
    let lines = ["Everything worth knowing.", "At the level you need it."];
    // one size for both lines, as large as the column allows
    let widest = lines.iter().map(|l| width(&face, l, 100.0)).fold(0.0, f32::max);
    let size = (100.0 * COL / widest).floor().min(96.0);
    png(&svg(&Card {
        host: host_of(public_url),
        size,
        lines: vec![(lines[0].into(), FG), (lines[1].into(), MU)],
        caption: format!("{articles} ARTICLES  ·  OPEN SOURCE"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_step_down_and_never_overflow() {
        let face = sans();
        let (big, lines) = fit(&face, "Oak");
        assert_eq!((big, lines.len()), (136.0, 1));
        // the marks the cards add themselves are in the bundled fonts
        assert!(face.glyph_index('…').is_some());
        assert!(ttf_parser::Face::parse(MONO, 0).unwrap().glyph_index('·').is_some());
        let long = "List of countries and dependencies by population density in the year 2020 and their capitals and largest cities by area, with notes on how each figure was measured and when";
        let (size, lines) = fit(&face, long);
        assert_eq!(size, 62.0);
        assert!(lines.len() <= 4 && lines.last().unwrap().ends_with('…'));
        assert!(lines.iter().all(|l| width(&face, l, size) <= COL));
        let (_, lines) = fit(&face, &"x".repeat(200));
        assert!(lines.iter().all(|l| width(&face, l, 62.0) <= COL));
    }

    #[test]
    fn cards_are_pngs_of_the_right_size() {
        for card in [article("https://lore.example/", "Photosynthesis & <light>", "wikipedia", "CC-BY-SA-4.0").unwrap(), site("https://lore.example", "222.2k").unwrap()] {
            assert_eq!(&card[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(card[16..20].try_into().unwrap()), W);
            assert_eq!(u32::from_be_bytes(card[20..24].try_into().unwrap()), H);
        }
        // a title with nothing the font can draw has no card
        assert!(article("https://lore.example", "日本語", "wikipedia", "").is_err());
    }
}

#[cfg(test)]
mod samples {
    /// `LORE_OG_SAMPLES=dir cargo test -p lore-web og::samples` writes a few cards to look at.
    #[test]
    fn write_samples() {
        let Ok(dir) = std::env::var("LORE_OG_SAMPLES") else { return };
        let host = "https://lore.muni.works";
        std::fs::write(format!("{dir}/site.png"), super::site(host, "222.2k").unwrap()).unwrap();
        for (i, t) in ["Oak", "Photosynthesis", "Great Oxygenation Event", "List of countries by population density", "Convention on the Prevention and Punishment of the Crime of Genocide and related instruments of international law"].iter().enumerate() {
            std::fs::write(format!("{dir}/a{i}.png"), super::article(host, t, "wikipedia", "CC-BY-SA-4.0").unwrap()).unwrap();
        }
    }
}
