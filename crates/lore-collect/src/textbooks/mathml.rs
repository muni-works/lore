//! MathML → LaTeX, for OpenStax CNXML (`<m:math>`). Covers presentation
//! MathML as OpenStax writes it; an element it does not know marks the
//! formula as failed (the best-effort text is still emitted, never dropped).

use roxmltree::Node;

/// Convert one `<math>` element. Returns `(latex, ok)`; `ok` is false when an
/// unknown element was met or the result is empty.
pub fn to_latex(math: Node) -> (String, bool) {
    let mut c = Conv { ok: true };
    let s = c.children(math);
    let s = tidy(&s);
    let ok = c.ok && !s.trim().is_empty();
    (s, ok)
}

struct Conv {
    ok: bool,
}

fn elems<'a, 'i>(n: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    n.children().filter(|c| c.is_element()).collect()
}

/// Wrap in braces unless it is a single token.
fn grp(s: &str) -> String {
    let t = s.trim();
    let single = t.chars().count() == 1
        || (t.starts_with('\\') && t[1..].chars().all(|c| c.is_ascii_alphabetic()) && t.len() > 1);
    if single { t.to_string() } else { format!("{{{t}}}") }
}

impl Conv {
    fn children(&mut self, n: Node) -> String {
        let mut out = String::new();
        for c in elems(n) {
            let s = self.node(c);
            push_tok(&mut out, &s);
        }
        out
    }

    fn arg(&mut self, kids: &[Node], i: usize) -> String {
        match kids.get(i) {
            Some(k) => self.node(*k),
            None => {
                self.ok = false;
                String::new()
            }
        }
    }

    fn node(&mut self, n: Node) -> String {
        let kids = elems(n);
        match n.tag_name().name() {
            "math" | "mrow" | "mstyle" | "mpadded" | "merror" | "maction" | "none" => self.children(n),
            "semantics" => {
                // Prefer a TeX annotation if the source carries one.
                for k in &kids {
                    if k.tag_name().name() == "annotation" {
                        let enc = k.attribute("encoding").unwrap_or("").to_ascii_lowercase();
                        if enc.contains("tex") {
                            return k.text().unwrap_or("").trim().to_string();
                        }
                    }
                }
                kids.first().map(|k| self.node(*k)).unwrap_or_default()
            }
            "annotation" | "annotation-xml" => String::new(),
            "mi" => mi(&text(n), n.attribute("mathvariant")),
            "mn" => esc(&text(n)),
            "mo" => mo(&text(n)),
            "mtext" | "ms" => {
                let t = text(n);
                if t.trim().is_empty() { "\\ ".into() } else { format!("\\text{{{}}}", esc_text(&t)) }
            }
            "mspace" => "\\ ".into(),
            "mphantom" => format!("\\phantom{{{}}}", self.children(n)),
            "msup" => {
                let (b, s) = (self.arg(&kids, 0), self.arg(&kids, 1));
                format!("{}^{}", grp_base(&b), grp(&s))
            }
            "msub" => {
                let (b, s) = (self.arg(&kids, 0), self.arg(&kids, 1));
                format!("{}_{}", grp_base(&b), grp(&s))
            }
            "msubsup" => {
                let (b, s, p) = (self.arg(&kids, 0), self.arg(&kids, 1), self.arg(&kids, 2));
                format!("{}_{}^{}", grp_base(&b), grp(&s), grp(&p))
            }
            "mfrac" => {
                let (a, b) = (self.arg(&kids, 0), self.arg(&kids, 1));
                if n.attribute("linethickness").map(|t| t.trim_start_matches('0').is_empty() || t == "0px").unwrap_or(false) {
                    format!("\\binom{{{a}}}{{{b}}}")
                } else {
                    format!("\\frac{{{a}}}{{{b}}}")
                }
            }
            "msqrt" => format!("\\sqrt{{{}}}", self.children(n)),
            "mroot" => {
                let (b, r) = (self.arg(&kids, 0), self.arg(&kids, 1));
                format!("\\sqrt[{r}]{{{b}}}")
            }
            "mfenced" => {
                let open = n.attribute("open").unwrap_or("(");
                let close = n.attribute("close").unwrap_or(")");
                let seps: Vec<char> = n.attribute("separators").unwrap_or(",").chars().filter(|c| !c.is_whitespace()).collect();
                let mut inner = String::new();
                for (i, k) in kids.iter().enumerate() {
                    if i > 0 {
                        let sep = seps.get(i - 1).or(seps.last()).copied().unwrap_or(',');
                        inner.push(sep);
                        inner.push(' ');
                    }
                    inner.push_str(&self.node(*k));
                }
                format!("\\left{} {} \\right{}", fence(open), inner, fence(close))
            }
            "menclose" => {
                let body = self.children(n);
                match n.attribute("notation").unwrap_or("") {
                    "radical" => format!("\\sqrt{{{body}}}"),
                    "box" | "roundedbox" => format!("\\boxed{{{body}}}"),
                    "updiagonalstrike" | "downdiagonalstrike" => format!("\\cancel{{{body}}}"),
                    "top" => format!("\\overline{{{body}}}"),
                    "bottom" => format!("\\underline{{{body}}}"),
                    _ => body,
                }
            }
            "mover" => {
                let (b, o) = (self.arg(&kids, 0), self.arg(&kids, 1));
                let ot = kids.get(1).map(|k| text(*k)).unwrap_or_default();
                match ot.trim() {
                    "¯" | "‾" | "_" | "―" | "−" => format!("\\overline{{{b}}}"),
                    "→" | "⇀" | "⃗" => format!("\\vec{{{b}}}"),
                    "^" | "ˆ" | "̂" => format!("\\hat{{{b}}}"),
                    "~" | "˜" => format!("\\tilde{{{b}}}"),
                    "˙" | "." | "·" => format!("\\dot{{{b}}}"),
                    "¨" | ".." => format!("\\ddot{{{b}}}"),
                    "⏞" | "︷" => format!("\\overbrace{{{b}}}"),
                    "↔" => format!("\\overleftrightarrow{{{b}}}"),
                    _ if is_big_op(&b) => format!("{b}^{}", grp(&o)),
                    _ => format!("\\overset{{{o}}}{{{b}}}"),
                }
            }
            "munder" => {
                let (b, u) = (self.arg(&kids, 0), self.arg(&kids, 1));
                let ut = kids.get(1).map(|k| text(*k)).unwrap_or_default();
                match ut.trim() {
                    "_" | "¯" | "‾" => format!("\\underline{{{b}}}"),
                    "⏟" | "︸" => format!("\\underbrace{{{b}}}"),
                    _ if is_big_op(&b) => format!("{b}_{}", grp(&u)),
                    _ => format!("\\underset{{{u}}}{{{b}}}"),
                }
            }
            "munderover" => {
                let (b, u, o) = (self.arg(&kids, 0), self.arg(&kids, 1), self.arg(&kids, 2));
                if is_big_op(&b) {
                    format!("{b}_{}^{}", grp(&u), grp(&o))
                } else {
                    format!("\\overset{{{o}}}{{\\underset{{{u}}}{{{b}}}}}")
                }
            }
            "mmultiscripts" => {
                // base, then (sub, sup) pairs; <mprescripts/> then pre pairs.
                let mut post = Vec::new();
                let mut pre = Vec::new();
                let mut in_pre = false;
                let base = self.arg(&kids, 0);
                for k in kids.iter().skip(1) {
                    if k.tag_name().name() == "mprescripts" {
                        in_pre = true;
                        continue;
                    }
                    let s = self.node(*k);
                    if in_pre { pre.push(s) } else { post.push(s) }
                }
                let scripts = |v: &[String]| {
                    v.chunks(2)
                        .map(|p| {
                            let sub = p.first().map(|s| s.trim()).unwrap_or("");
                            let sup = p.get(1).map(|s| s.trim()).unwrap_or("");
                            format!("_{{{sub}}}^{{{sup}}}")
                        })
                        .collect::<String>()
                };
                let pre_s = if pre.is_empty() { String::new() } else { format!("{{}}{}", scripts(&pre)) };
                format!("{pre_s}{}{}", grp_base(&base), scripts(&post))
            }
            "mtable" => {
                let rows: Vec<String> = kids
                    .iter()
                    .map(|r| {
                        let cells = elems(*r);
                        let skip = usize::from(r.tag_name().name() == "mlabeledtr");
                        cells.iter().skip(skip).map(|c| self.node(*c)).collect::<Vec<_>>().join(" & ")
                    })
                    .collect();
                format!("\\begin{{matrix}} {} \\end{{matrix}}", rows.join(" \\\\ "))
            }
            "mtr" | "mlabeledtr" => kids.iter().map(|c| self.node(*c)).collect::<Vec<_>>().join(" & "),
            "mtd" => self.children(n),
            "maligngroup" | "malignmark" | "mprescripts" => String::new(),
            "mglyph" => {
                self.ok = false;
                n.attribute("alt").unwrap_or("").to_string()
            }
            _ => {
                self.ok = false;
                let t: String = n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect();
                esc(&t)
            }
        }
    }
}

fn grp_base(b: &str) -> String {
    let t = b.trim();
    if t.is_empty() { "{}".into() } else { grp(t) }
}

fn is_big_op(b: &str) -> bool {
    matches!(
        b.trim(),
        "\\sum" | "\\prod" | "\\int" | "\\oint" | "\\iint" | "\\iiint" | "\\lim" | "\\max" | "\\min" | "\\sup" | "\\inf"
            | "\\bigcup" | "\\bigcap" | "\\coprod" | "\\limsup" | "\\liminf"
    )
}

fn text(n: Node) -> String {
    n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>().trim().to_string()
}

/// Append a token, inserting a space when a control word would run into a letter.
fn push_tok(out: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    let needs_space = {
        let tail_cmd = out
            .rsplit(|c: char| !c.is_ascii_alphabetic() && c != '\\')
            .next()
            .map(|w| w.starts_with('\\') && w.len() > 1)
            .unwrap_or(false);
        tail_cmd && s.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
    };
    if needs_space {
        out.push(' ');
    }
    out.push_str(s);
}

fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

const FUNCS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "coth", "log", "ln",
    "lg", "exp", "lim", "max", "min", "sup", "inf", "det", "dim", "ker", "deg", "gcd", "arg", "Pr", "hom", "limsup",
    "liminf",
];

fn mi(t: &str, variant: Option<&str>) -> String {
    let t = t.trim();
    if t.is_empty() {
        return String::new();
    }
    if FUNCS.contains(&t) {
        return format!("\\{t}");
    }
    let mapped: String = t.chars().map(sym).collect::<Vec<_>>().join("");
    let single = t.chars().count() == 1;
    match variant {
        Some("normal") if single && t.chars().all(|c| c.is_ascii_alphabetic()) => format!("\\mathrm{{{mapped}}}"),
        Some("bold") | Some("bold-italic") => format!("\\mathbf{{{mapped}}}"),
        Some("double-struck") => format!("\\mathbb{{{mapped}}}"),
        Some("script") => format!("\\mathcal{{{mapped}}}"),
        _ if !single && t.chars().all(|c| c.is_ascii_alphabetic()) => format!("\\text{{{mapped}}}"),
        _ => mapped,
    }
}

fn mo(t: &str) -> String {
    let t = t.trim();
    match t {
        "" => String::new(),
        "\u{2061}" | "\u{2062}" | "\u{2063}" | "\u{2064}" => String::new(),
        _ if FUNCS.contains(&t) => format!("\\{t}"),
        _ => t.chars().map(sym).collect::<Vec<_>>().join(""),
    }
}

fn fence(s: &str) -> String {
    match s {
        "" => ".".into(),
        "{" => "\\{".into(),
        "}" => "\\}".into(),
        "|" => "|".into(),
        "‖" | "∥" => "\\|".into(),
        "⟨" | "〈" => "\\langle".into(),
        "⟩" | "〉" => "\\rangle".into(),
        "⌊" => "\\lfloor".into(),
        "⌋" => "\\rfloor".into(),
        "⌈" => "\\lceil".into(),
        "⌉" => "\\rceil".into(),
        other => other.to_string(),
    }
}

/// One character to LaTeX.
fn sym(c: char) -> String {
    let s: &str = match c {
        'α' => "\\alpha", 'β' => "\\beta", 'γ' => "\\gamma", 'δ' => "\\delta", 'ε' => "\\varepsilon", 'ϵ' => "\\epsilon",
        'ζ' => "\\zeta", 'η' => "\\eta", 'θ' => "\\theta", 'ϑ' => "\\vartheta", 'ι' => "\\iota", 'κ' => "\\kappa",
        'λ' => "\\lambda", 'μ' | 'µ' => "\\mu", 'ν' => "\\nu", 'ξ' => "\\xi", 'π' => "\\pi", 'ρ' => "\\rho",
        'σ' => "\\sigma", 'ς' => "\\varsigma", 'τ' => "\\tau", 'υ' => "\\upsilon", 'φ' => "\\phi", 'ϕ' => "\\phi",
        'χ' => "\\chi", 'ψ' => "\\psi", 'ω' => "\\omega",
        'Γ' => "\\Gamma", 'Δ' | '∆' => "\\Delta", 'Θ' => "\\Theta", 'Λ' => "\\Lambda", 'Ξ' => "\\Xi", 'Π' => "\\Pi",
        'Σ' => "\\Sigma", 'Υ' => "\\Upsilon", 'Φ' => "\\Phi", 'Ψ' => "\\Psi", 'Ω' | 'Ω' => "\\Omega",
        '×' => "\\times", '·' | '⋅' => "\\cdot", '−' | '–' => "-", '±' => "\\pm", '∓' => "\\mp", '÷' => "\\div",
        '≤' | '⩽' => "\\le", '≥' | '⩾' => "\\ge", '≠' => "\\neq", '≈' => "\\approx", '≅' => "\\cong", '≡' => "\\equiv",
        '∼' | '~' => "\\sim", '≃' => "\\simeq", '∝' => "\\propto", '≪' => "\\ll", '≫' => "\\gg",
        '→' | '⟶' => "\\to", '←' => "\\leftarrow", '↔' => "\\leftrightarrow", '⇒' => "\\Rightarrow",
        '⇐' => "\\Leftarrow", '⇔' => "\\Leftrightarrow", '⇌' => "\\rightleftharpoons", '↑' => "\\uparrow",
        '↓' => "\\downarrow", '↦' => "\\mapsto", '⟹' => "\\implies",
        '∞' => "\\infty", '∑' => "\\sum", '∏' => "\\prod", '∫' => "\\int", '∬' => "\\iint", '∭' => "\\iiint",
        '∮' => "\\oint", '∂' => "\\partial", '∇' => "\\nabla", '√' => "\\surd",
        '∈' => "\\in", '∉' => "\\notin", '∋' => "\\ni", '⊂' => "\\subset", '⊃' => "\\supset", '⊆' => "\\subseteq",
        '⊇' => "\\supseteq", '∪' => "\\cup", '∩' => "\\cap", '∅' | 'Ø' => "\\emptyset", '∖' => "\\setminus",
        '∀' => "\\forall", '∃' => "\\exists", '¬' => "\\neg", '∧' => "\\wedge", '∨' => "\\vee", '⊕' => "\\oplus",
        '⊗' => "\\otimes", '∘' => "\\circ", '°' => "^\\circ", '′' => "'", '″' => "''", '‴' => "'''",
        '∠' => "\\angle", '⊥' => "\\perp", '∥' => "\\parallel", '△' => "\\triangle", '∴' => "\\therefore",
        '…' => "\\ldots", '⋯' => "\\cdots", '⋮' => "\\vdots", '⋱' => "\\ddots", '⟨' | '〈' => "\\langle",
        '⟩' | '〉' => "\\rangle", 'ℏ' => "\\hbar", 'ℓ' => "\\ell", 'ℝ' => "\\mathbb{R}", 'ℕ' => "\\mathbb{N}",
        'ℤ' => "\\mathbb{Z}", 'ℚ' => "\\mathbb{Q}", 'ℂ' => "\\mathbb{C}", '|' => "|", '‖' => "\\|",
        '⌊' => "\\lfloor", '⌋' => "\\rfloor", '⌈' => "\\lceil", '⌉' => "\\rceil", 'Å' => "\\AA",
        '{' => "\\{", '}' => "\\}", '%' => "\\%", '#' => "\\#", '&' => "\\&", '$' => "\\$", '_' => "\\_",
        '\u{00a0}' => "~", '\u{2009}' | '\u{200a}' | '\u{2005}' => "\\,",
        '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{200b}' => "",
        _ => return c.to_string(),
    };
    s.to_string()
}

fn esc(t: &str) -> String {
    t.trim().chars().map(sym).collect()
}

fn esc_text(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            '{' => "\\{".into(),
            '}' => "\\}".into(),
            '%' => "\\%".into(),
            '#' => "\\#".into(),
            '&' => "\\&".into(),
            '$' => "\\$".into(),
            '_' => "\\_".into(),
            '\\' => "\\textbackslash{}".into(),
            _ => c.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(x: &str) -> (String, bool) {
        let doc = roxmltree::Document::parse(x).unwrap();
        to_latex(doc.root_element())
    }

    const NS: &str = r#"xmlns="http://www.w3.org/1998/Math/MathML""#;

    #[test]
    fn frac_sup_greek() {
        let x = format!(r#"<math {NS}><mrow><mi>F</mi><mo>=</mo><mfrac><mrow><mi>G</mi><msub><mi>m</mi><mn>1</mn></msub></mrow><msup><mi>r</mi><mn>2</mn></msup></mfrac><mo>+</mo><mi>θ</mi></mrow></math>"#);
        let (s, ok) = conv(&x);
        assert!(ok);
        assert_eq!(s, "F=\\frac{Gm_1}{r^2}+\\theta");
    }

    #[test]
    fn sqrt_func_and_fence() {
        let x = format!(r#"<math {NS}><mi>sin</mi><mo>&#x2061;</mo><mfenced><mi>x</mi></mfenced><mo>×</mo><msqrt><mn>2</mn></msqrt></math>"#);
        let (s, ok) = conv(&x);
        assert!(ok);
        assert_eq!(s, "\\sin\\left( x \\right)\\times\\sqrt{2}");
    }

    #[test]
    fn sum_and_vector() {
        let x = format!(r#"<math {NS}><munderover><mo>∑</mo><mrow><mi>i</mi><mo>=</mo><mn>1</mn></mrow><mi>n</mi></munderover><mover><mi>v</mi><mo>→</mo></mover></math>"#);
        let (s, ok) = conv(&x);
        assert!(ok, "{s}");
        assert_eq!(s, "\\sum_{i=1}^n\\vec{v}");
    }

    #[test]
    fn unknown_element_fails_but_keeps_text() {
        let x = format!(r#"<math {NS}><mfoo>7</mfoo></math>"#);
        let (s, ok) = conv(&x);
        assert!(!ok);
        assert_eq!(s, "7");
    }

    #[test]
    fn tex_annotation_wins() {
        let x = format!(r#"<math {NS}><semantics><mi>x</mi><annotation encoding="TeX">x^{{2}}</annotation></semantics></math>"#);
        assert_eq!(conv(&x).0, "x^{2}");
    }
}
