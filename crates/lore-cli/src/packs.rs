//! Data packs: `lore pull`, `lore packs …`, `lore pack build`, and pack
//! discovery for `lore serve`. The contract is `docs/PACKS.md` (format 1).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Manifest format this build understands.
pub const FORMAT: u32 = 1;

/// Placeholder packs URL until there is a real public host; override with
/// `--from` or `LORE_PACKS_URL`.
pub const DEFAULT_PACKS_URL: &str = "https://huggingface.co/datasets/municipal-robotics/lore/resolve/main";

/// Part name → the only paths it may contain (docs/PACKS.md, "Parts and their files").
pub const PARTS: &[(&str, &[&str])] = &[
    ("core", &["lore.db"]),
    ("vectors", &["vec/meta.json", "vec/ids.u32", "vec/i8.bin", "vec/bits.bin", "vec/scale.f32"]),
    ("links", &["links.db"]),
    ("rank", &["rank.db"]),
    ("spell", &["spell.db"]),
    ("aliases", &["aliases.db"]),
    ("images", &["images.db"]),
    ("wikidata", &["wikidata.db"]),
    (
        "atlas",
        &[
            "atlas/atlas.json",
            "atlas/ids.u32",
            "atlas/xyz.u16",
            "atlas/sample.bin",
            "atlas/titles.txt",
            "atlas/overview.bin",
            "atlas/tiles.json",
            "atlas/tiles.bin",
            "atlas/tilenames.json",
        ],
    ),
];

#[derive(Subcommand)]
pub enum PacksCmd {
    /// Show installed packs.
    List,
    /// Delete an installed pack.
    Remove { name: String },
    /// Re-hash installed packs (all, or one).
    Verify { name: Option<String> },
    /// List packs offered at the packs URL (`<base>/index.json`).
    Available {
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum PackCmd {
    /// Build a pack from a dir of built dbs.
    Build {
        /// Dir holding lore.db and friends.
        #[arg(long)]
        from: String,
        /// Packs dir to write `<name>/` and `index.json` into.
        #[arg(long)]
        out: String,
        /// Manifest template (name, version, title, description, role, source, license, embedding).
        #[arg(long)]
        manifest: String,
        /// Store files raw instead of zstd-compressed `<path>.zst`.
        #[arg(long)]
        no_compress: bool,
        /// Leave `<out>/index.json` alone (for parallel builds into one packs dir).
        #[arg(long)]
        no_index: bool,
    },
    /// Copy the articles of some sources, and the matching vectors, out of a
    /// corpus dir into a new dir to build a pack from (docs/PACKS.md).
    Extract {
        /// Corpus dir holding lore.db and optionally vec/ (opened read-only).
        #[arg(long)]
        from: String,
        /// Source to take (repeatable), as in the `source` column.
        #[arg(long = "source", required = true)]
        sources: Vec<String>,
        /// New dir to write lore.db, vec/ and extract.json into; must not exist.
        #[arg(long)]
        out: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// Installed path, relative to the pack dir.
    pub path: String,
    pub part: String,
    /// Size of the download (the `.zst` when compressed).
    pub size: u64,
    /// sha256 of the download (the `.zst` when compressed).
    pub sha256: String,
    /// `"zstd"`: the file is served as `<path>.zst`. Absent: served raw at `<path>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<serde_json::Value>,
    /// Installed (decompressed) size; required when compressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_size: Option<u64>,
    /// Installed (decompressed) sha256; required when compressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sha256: Option<String>,
}

impl FileEntry {
    pub fn is_zstd(&self) -> bool {
        self.compression.as_ref().and_then(|c| c.as_str()) == Some("zstd")
    }
    /// Path under the pack URL dir: `<path>.zst` when compressed.
    pub fn remote_path(&self) -> String {
        if self.is_zstd() { format!("{}.zst", self.path) } else { self.path.clone() }
    }
    /// Size of the installed file.
    pub fn installed_size(&self) -> u64 {
        if self.is_zstd() { self.raw_size.unwrap_or(0) } else { self.size }
    }
    /// sha256 of the installed file.
    pub fn installed_sha256(&self) -> &str {
        if self.is_zstd() { self.raw_sha256.as_deref().unwrap_or("") } else { &self.sha256 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub source: serde_json::Value,
    #[serde(default)]
    pub license: serde_json::Value,
    #[serde(default)]
    pub embedding: serde_json::Value,
    #[serde(default)]
    pub parts: Vec<String>,
    #[serde(default)]
    pub articles: u64,
    #[serde(default)]
    pub built_at: String,
    #[serde(default)]
    pub lore: String,
    pub files: Vec<FileEntry>,
}

fn default_role() -> String {
    "base".into()
}

impl Manifest {
    /// Bytes to download.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    /// Bytes on disk once installed.
    pub fn installed_size(&self) -> u64 {
        self.files.iter().map(FileEntry::installed_size).sum()
    }
}

// ── resolution helpers ───────────────────────────────────────────────

pub fn packs_url(from: Option<&str>) -> String {
    let base = from
        .map(str::to_string)
        .or_else(|| std::env::var("LORE_PACKS_URL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| DEFAULT_PACKS_URL.to_string());
    base.trim_end_matches('/').to_string()
}

pub fn data_dir(dir: Option<&str>) -> PathBuf {
    dir.map(PathBuf::from)
        .or_else(|| std::env::var("LORE_DATA_DIR").ok().filter(|s| !s.is_empty()).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("data"))
}

pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn part_of(path: &str) -> Option<&'static str> {
    PARTS.iter().find(|(_, ps)| ps.contains(&path)).map(|(p, _)| *p)
}

/// Check a manifest against format 1. `expected` is the name it was fetched as.
pub fn validate(m: &Manifest, expected: Option<&str>) -> Result<()> {
    if m.format != FORMAT {
        bail!("pack format {} not supported (this lore reads format {FORMAT})", m.format);
    }
    if !valid_name(&m.name) {
        bail!("invalid pack name {:?}", m.name);
    }
    if let Some(e) = expected
        && e != m.name
    {
        bail!("manifest names pack {:?}, expected {e:?}", m.name);
    }
    if m.version.is_empty() || m.version.contains(['/', '\\']) || m.version.contains("..") {
        bail!("invalid pack version {:?}", m.version);
    }
    if m.role != "base" && m.role != "supplement" {
        bail!("unknown role {:?}", m.role);
    }
    let mut seen = std::collections::HashSet::new();
    for f in &m.files {
        let p = &f.path;
        if p.is_empty() || p.starts_with('/') || p.starts_with('\\') || p.contains('\\') || p.contains(':') {
            bail!("file path {p:?} is not relative");
        }
        if p.split('/').any(|c| c == ".." || c == "." || c.is_empty()) {
            bail!("file path {p:?} has '..', '.' or an empty component");
        }
        if !PARTS.iter().any(|(n, _)| *n == f.part) {
            bail!("file {p:?} has unknown part {:?}", f.part);
        }
        match part_of(p) {
            Some(part) if part == f.part => {}
            Some(part) => bail!("file {p:?} belongs to part {part:?}, not {:?}", f.part),
            None => bail!("file {p:?} is not on the allowlist"),
        }
        match &f.compression {
            None => {}
            Some(c) if c.as_str() == Some("zstd") => {
                if f.raw_size.is_none() {
                    bail!("file {p:?} is zstd-compressed but has no raw_size");
                }
                if !is_sha256(f.raw_sha256.as_deref().unwrap_or("")) {
                    bail!("file {p:?} has a missing or malformed raw_sha256");
                }
            }
            Some(c) => bail!("file {p:?} has unsupported compression {c}"),
        }
        if !is_sha256(&f.sha256) {
            bail!("file {p:?} has a malformed sha256");
        }
        if !seen.insert(p.as_str()) {
            bail!("file {p:?} listed twice");
        }
    }
    for part in &m.parts {
        if !PARTS.iter().any(|(n, _)| n == part) {
            bail!("unknown part {part:?}");
        }
    }
    if !m.files.iter().any(|f| f.path == "lore.db") {
        bail!("pack has no lore.db (the core part is required)");
    }
    Ok(())
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn mb(n: u64) -> f64 {
    n as f64 / 1e6
}

/// Installed packs, sorted by name: `(dir, manifest)`.
pub fn installed(data: &Path) -> Result<Vec<(PathBuf, Manifest)>> {
    let dir = data.join("packs");
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&dir) else { return Ok(out) };
    for e in rd {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || !e.file_type()?.is_dir() {
            continue;
        }
        let mpath = e.path().join("pack.json");
        let Ok(bytes) = fs::read(&mpath) else { continue };
        match serde_json::from_slice::<Manifest>(&bytes) {
            Ok(m) => out.push((e.path(), m)),
            Err(err) => eprintln!("warning: skipping {}: {err}", mpath.display()),
        }
    }
    out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    Ok(out)
}

/// Remove `dir` by first renaming it aside (so a crash never leaves half a pack under its name).
fn move_aside_and_delete(dir: &Path, aside: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let _ = fs::remove_dir_all(aside);
    fs::rename(dir, aside).with_context(|| format!("move {} aside", dir.display()))?;
    fs::remove_dir_all(aside)?;
    Ok(())
}

// ── pull ─────────────────────────────────────────────────────────────

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(concat!("lore/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(None)
        .build()?)
}

/// `lore pull`: download, verify and install a pack. Returns the installed dir.
pub fn pull(name: &str, from: Option<&str>, data: Option<&str>) -> Result<PathBuf> {
    if !valid_name(name) {
        bail!("invalid pack name {name:?}");
    }
    let base = packs_url(from);
    let data = data_dir(data);
    let packs = data.join("packs");
    let client = client()?;

    let url = format!("{base}/{name}/pack.json");
    let resp = client.get(&url).send().with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET {url}: {}", resp.status());
    }
    let raw = resp.bytes()?;
    let m: Manifest = serde_json::from_slice(&raw).with_context(|| format!("parse {url}"))?;
    validate(&m, Some(name))?;

    let dest = packs.join(name);
    if let Ok(bytes) = fs::read(dest.join("pack.json"))
        && let Ok(cur) = serde_json::from_slice::<Manifest>(&bytes)
        && cur.version == m.version
        && cur.files.iter().all(|f| fs::metadata(dest.join(&f.path)).map(|md| md.len() == f.installed_size()).unwrap_or(false))
    {
        eprintln!("{name} {} is already installed ({})", m.version, dest.display());
        return Ok(dest);
    }

    let total = m.total_size();
    eprintln!(
        "pulling {name} {} ({:.1} MB download, {:.1} MB installed, {} files) from {base}",
        m.version,
        mb(total),
        mb(m.installed_size()),
        m.files.len()
    );
    let partial = packs.join(".partial").join(format!("{name}-{}", m.version));
    fs::create_dir_all(&partial)?;
    for f in &m.files {
        let target = partial.join(&f.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        if f.is_zstd() {
            fetch_zstd(&client, &format!("{base}/{name}/{}", f.remote_path()), &target, f)?;
        } else {
            download(&client, &format!("{base}/{name}/{}", f.path), &target, f)?;
        }
    }
    fs::write(partial.join("pack.json"), &raw)?;

    let aside = packs.join(".partial").join(format!("{name}.old"));
    let _ = fs::remove_dir_all(&aside);
    if dest.exists() {
        fs::rename(&dest, &aside)?;
    }
    fs::rename(&partial, &dest).with_context(|| format!("install into {}", dest.display()))?;
    let _ = fs::remove_dir_all(&aside);
    eprintln!("installed {name} {} into {}", m.version, dest.display());
    Ok(dest)
}

/// A compressed entry: download `<path>.zst` beside `target` (resumable, checked
/// against `size`/`sha256`), then stream-decompress into `target` while hashing,
/// check `raw_size`/`raw_sha256`, and drop the `.zst`. A `target` that already
/// matches `raw_size`/`raw_sha256` (an earlier run got that far) is kept as is.
fn fetch_zstd(client: &reqwest::blocking::Client, url: &str, target: &Path, f: &FileEntry) -> Result<()> {
    let raw_size = f.installed_size();
    let raw_sha = f.installed_sha256();
    if fs::metadata(target).map(|m| m.len() == raw_size).unwrap_or(false) {
        if sha256_file(target)? == raw_sha {
            eprintln!("  {} ok (already decompressed)", f.path);
            let _ = fs::remove_file(zst_path(target));
            return Ok(());
        }
        fs::remove_file(target)?;
    }
    let zst = zst_path(target);
    download(client, url, &zst, f)?;

    let tmp = target.with_file_name(format!(
        "{}.tmp",
        target.file_name().and_then(|n| n.to_str()).ok_or_else(|| anyhow!("bad path {}", target.display()))?
    ));
    let t0 = Instant::now();
    let (n, sha) = {
        let mut dec = zstd::stream::read::Decoder::new(File::open(&zst)?)?;
        dec.window_log_max(ZSTD_WINDOW_LOG)?;
        let mut out = std::io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        let mut w = HashWriter::new(&mut out);
        std::io::copy(&mut dec, &mut w).with_context(|| format!("decompress {}", f.path))?;
        let r = w.finish();
        out.flush()?;
        r
    };
    if n != raw_size || sha != raw_sha {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&zst);
        bail!("{}: decompressed to {n} bytes sha256 {sha}, expected {raw_size} bytes sha256 {raw_sha}", f.path);
    }
    fs::rename(&tmp, target)?;
    fs::remove_file(&zst)?;
    eprintln!("  {} decompressed {:.1} MB ({:.1}s)", f.path, mb(n), t0.elapsed().as_secs_f64());
    Ok(())
}

fn zst_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".zst");
    PathBuf::from(s)
}

/// zstd window (2^27 = 128 MiB). Builds use it with long-distance matching;
/// decoders must allow it.
const ZSTD_WINDOW_LOG: u32 = 27;

/// A writer that hashes and counts what passes through it.
struct HashWriter<W: Write> {
    inner: W,
    h: Sha256,
    n: u64,
}

impl<W: Write> HashWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, h: Sha256::new(), n: 0 }
    }
    fn finish(self) -> (u64, String) {
        (self.n, hex(&self.h.finalize()))
    }
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let k = self.inner.write(buf)?;
        self.h.update(&buf[..k]);
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Download one file with resume, hashing as it streams. Never holds the file in memory.
fn download(client: &reqwest::blocking::Client, url: &str, target: &Path, f: &FileEntry) -> Result<()> {
    let mut have = fs::metadata(target).map(|m| m.len()).unwrap_or(0);
    if have > f.size {
        fs::remove_file(target)?;
        have = 0;
    }
    if have == f.size && target.exists() {
        if sha256_file(target)? == f.sha256 {
            eprintln!("  {} ok (already downloaded)", f.path);
            return Ok(());
        }
        fs::remove_file(target)?;
        have = 0;
    }

    let mut req = client.get(url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut resp = req.send().with_context(|| format!("GET {url}"))?;
    let status = resp.status();
    let mut hasher = Sha256::new();
    let mut out = if have > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
        // Re-hash the prefix we already have, then append.
        let mut prefix = File::open(target)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = prefix.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        eprintln!("  {} resuming at {:.1} MB", f.path, mb(have));
        fs::OpenOptions::new().append(true).open(target)?
    } else if status.is_success() {
        // 200 (or a server that ignores Range): start over.
        have = 0;
        File::create(target)?
    } else {
        bail!("GET {url}: {status}");
    };

    let t0 = Instant::now();
    let mut last = Instant::now();
    let start = have;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = resp.read(&mut buf).with_context(|| format!("read {url}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        have += n as u64;
        if last.elapsed() >= Duration::from_secs(3) {
            last = Instant::now();
            let rate = mb(have - start) / t0.elapsed().as_secs_f64().max(1e-3);
            eprintln!("  {} {:.1}/{:.1} MB ({rate:.1} MB/s)", f.path, mb(have), mb(f.size));
        }
    }
    out.flush()?;
    drop(out);
    let sha = hex(&hasher.finalize());
    if have != f.size || sha != f.sha256 {
        let _ = fs::remove_file(target);
        bail!("{}: got {have} bytes sha256 {sha}, expected {} bytes sha256 {}", f.path, f.size, f.sha256);
    }
    let secs = t0.elapsed().as_secs_f64().max(1e-3);
    eprintln!("  {} {:.1} MB ({:.1} MB/s)", f.path, mb(f.size), mb(have - start) / secs);
    Ok(())
}

// ── packs list|remove|verify|available ───────────────────────────────

pub fn run_packs(cmd: PacksCmd, data: Option<&str>) -> Result<()> {
    let data = data_dir(data);
    match cmd {
        PacksCmd::List => {
            let packs = installed(&data)?;
            if packs.is_empty() {
                println!("no packs installed in {}", data.join("packs").display());
            }
            for (_, m) in packs {
                println!(
                    "{:<24} {:<14} {:<10} {:>10.1} MB  {}",
                    m.name,
                    m.version,
                    m.role,
                    mb(m.installed_size()),
                    m.parts.join(",")
                );
            }
            Ok(())
        }
        PacksCmd::Remove { name } => remove(&data, &name),
        PacksCmd::Verify { name } => {
            let packs = installed(&data)?;
            let mut bad = 0;
            let mut n = 0;
            for (dir, m) in packs.iter().filter(|(_, m)| name.as_deref().is_none_or(|x| x == m.name)) {
                n += 1;
                let errs = verify(dir, m)?;
                if errs.is_empty() {
                    println!("{} {}: ok", m.name, m.version);
                }
                for e in &errs {
                    println!("{} {}: {e}", m.name, m.version);
                }
                bad += errs.len();
            }
            if n == 0 {
                bail!("no matching packs installed");
            }
            if bad > 0 {
                bail!("{bad} file(s) failed verification");
            }
            Ok(())
        }
        PacksCmd::Available { from } => {
            let base = packs_url(from.as_deref());
            let url = format!("{base}/index.json");
            let resp = client()?.get(&url).send().with_context(|| format!("GET {url}"))?;
            if !resp.status().is_success() {
                bail!("GET {url}: {}", resp.status());
            }
            let idx: serde_json::Value = resp.json()?;
            let installed = installed(&data)?;
            for p in idx["packs"].as_array().into_iter().flatten() {
                let name = p["name"].as_str().unwrap_or("?");
                let version = p["version"].as_str().unwrap_or("?");
                let mark = match installed.iter().find(|(_, m)| m.name == name) {
                    Some((_, m)) if m.version == version => "installed",
                    Some(_) => "update",
                    None => "",
                };
                println!(
                    "{:<24} {:<14} {:>10.1} MB  {:<10} {}",
                    name,
                    version,
                    mb(p["size"].as_u64().unwrap_or(0)),
                    mark,
                    p["title"].as_str().unwrap_or("")
                );
            }
            Ok(())
        }
    }
}

pub fn remove(data: &Path, name: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("invalid pack name {name:?}");
    }
    let dir = data.join("packs").join(name);
    if !dir.exists() {
        bail!("{name} is not installed");
    }
    move_aside_and_delete(&dir, &data.join("packs").join(".partial").join(format!("{name}.removing")))?;
    eprintln!("removed {name}");
    Ok(())
}

/// Re-hash every file; returns one message per problem.
pub fn verify(dir: &Path, m: &Manifest) -> Result<Vec<String>> {
    let mut errs = Vec::new();
    for f in &m.files {
        let p = dir.join(&f.path);
        match fs::metadata(&p) {
            Err(_) => errs.push(format!("{} missing", f.path)),
            Ok(md) if md.len() != f.installed_size() => {
                errs.push(format!("{} is {} bytes, expected {}", f.path, md.len(), f.installed_size()))
            }
            Ok(_) => {
                if sha256_file(&p)? != f.installed_sha256() {
                    errs.push(format!("{} sha256 mismatch", f.path));
                }
            }
        }
    }
    Ok(errs)
}

// ── pack build ───────────────────────────────────────────────────────

pub fn run_pack(cmd: PackCmd) -> Result<()> {
    match cmd {
        PackCmd::Build { from, out, manifest, no_compress, no_index } => {
            build(Path::new(&from), Path::new(&out), Path::new(&manifest), !no_compress, !no_index).map(|_| ())
        }
        PackCmd::Extract { from, sources, out } => crate::extract::run(&from, &sources, &out),
    }
}

/// Build a pack. With `compress`, every file is stored as `<path>.zst`; with
/// `index`, the pack is listed in `<out>/index.json`.
pub fn build(from: &Path, out: &Path, template: &Path, compress: bool, index: bool) -> Result<Manifest> {
    let mut tpl: serde_json::Value =
        serde_json::from_slice(&fs::read(template).with_context(|| format!("read {}", template.display()))?)?;
    let obj = tpl.as_object_mut().ok_or_else(|| anyhow!("manifest template must be a JSON object"))?;
    let name = obj.get("name").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("template has no name"))?.to_string();
    if !valid_name(&name) {
        bail!("invalid pack name {name:?}");
    }
    if !from.join("lore.db").exists() {
        bail!("{} has no lore.db", from.display());
    }
    fs::create_dir_all(out)?;
    let tmp = out.join(format!(".build-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;

    let mut files = Vec::new();
    let mut parts = Vec::new();
    let mut articles = 0u64;
    for (part, paths) in PARTS {
        for path in *paths {
            let src = from.join(path);
            if !src.is_file() {
                continue;
            }
            let dst = tmp.join(path);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            if path.ends_with(".db") {
                normalise_db(&src, &dst)?;
                if *path == "lore.db" {
                    let c = rusqlite::Connection::open_with_flags(&dst, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    articles = c.query_row("SELECT COUNT(*) FROM articles", [], |r| r.get::<_, i64>(0))? as u64;
                }
            } else {
                fs::copy(&src, &dst).with_context(|| format!("copy {}", src.display()))?;
            }
            let entry = if compress {
                let t0 = Instant::now();
                let zst = zst_path(&dst);
                let (raw_size, raw_sha, size, sha) = compress_file(&dst, &zst)?;
                fs::remove_file(&dst)?;
                eprintln!(
                    "  {path} {:.1} MB -> {:.1} MB zstd ({:.1}s)",
                    mb(raw_size),
                    mb(size),
                    t0.elapsed().as_secs_f64()
                );
                FileEntry {
                    path: path.to_string(),
                    part: part.to_string(),
                    size,
                    sha256: sha,
                    compression: Some("zstd".into()),
                    raw_size: Some(raw_size),
                    raw_sha256: Some(raw_sha),
                }
            } else {
                let size = fs::metadata(&dst)?.len();
                eprintln!("  {path} {:.1} MB", mb(size));
                FileEntry {
                    path: path.to_string(),
                    part: part.to_string(),
                    size,
                    sha256: sha256_file(&dst)?,
                    compression: None,
                    raw_size: None,
                    raw_sha256: None,
                }
            };
            files.push(entry);
            if !parts.contains(part) {
                parts.push(*part);
            }
        }
    }

    obj.insert("format".into(), FORMAT.into());
    obj.entry("role").or_insert_with(|| "base".into());
    obj.entry("embedding").or_insert(serde_json::Value::Null);
    obj.insert("parts".into(), serde_json::json!(parts));
    obj.insert("articles".into(), articles.into());
    obj.insert("built_at".into(), chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string().into());
    obj.insert("lore".into(), env!("CARGO_PKG_VERSION").into());
    obj.insert("files".into(), serde_json::to_value(&files)?);
    let m: Manifest = serde_json::from_value(tpl.clone())?;
    validate(&m, None)?;
    fs::write(tmp.join("pack.json"), serde_json::to_vec_pretty(&tpl)?)?;

    let dest = out.join(&name);
    move_aside_and_delete(&dest, &out.join(format!(".old-{name}-{}", std::process::id())))?;
    fs::rename(&tmp, &dest)?;
    if index {
        update_index(out, &m)?;
    }
    eprintln!(
        "built {name} {} ({} articles, {:.1} MB download, {:.1} MB installed) in {}",
        m.version,
        articles,
        mb(m.total_size()),
        mb(m.installed_size()),
        dest.display()
    );
    Ok(m)
}

/// Stream `src` through zstd into `dst`, hashing both sides.
/// Returns `(raw_size, raw_sha256, zst_size, zst_sha256)`.
fn compress_file(src: &Path, dst: &Path) -> Result<(u64, String, u64, String)> {
    let mut input = std::io::BufReader::with_capacity(1 << 20, File::open(src).with_context(|| format!("open {}", src.display()))?);
    let raw_len = fs::metadata(src)?.len();
    let out = std::io::BufWriter::with_capacity(1 << 20, File::create(dst).with_context(|| format!("create {}", dst.display()))?);
    let mut zout = HashWriter::new(out);
    let (raw_n, raw_sha) = {
        let mut enc = zstd::stream::write::Encoder::new(&mut zout, 19)?;
        enc.long_distance_matching(true)?;
        enc.window_log(ZSTD_WINDOW_LOG)?;
        enc.set_pledged_src_size(Some(raw_len))?;
        enc.include_checksum(true)?;
        let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1);
        enc.multithread(threads)?;
        let mut w = HashWriter::new(enc);
        std::io::copy(&mut input, &mut w).with_context(|| format!("compress {}", src.display()))?;
        let HashWriter { inner, h, n } = w;
        inner.finish()?;
        (n, hex(&h.finalize()))
    };
    zout.flush()?;
    let (zn, zsha) = zout.finish();
    Ok((raw_n, raw_sha, zn, zsha))
}

/// `VACUUM INTO` a fresh copy (source opened read-only), then switch it to `journal_mode=DELETE`.
fn normalise_db(src: &Path, dst: &Path) -> Result<()> {
    let _ = fs::remove_file(dst);
    let c = rusqlite::Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {}", src.display()))?;
    let target = dst.to_str().ok_or_else(|| anyhow!("non-UTF-8 path {}", dst.display()))?;
    c.execute("VACUUM INTO ?1", [target]).with_context(|| format!("VACUUM INTO {target}"))?;
    drop(c);
    let d = rusqlite::Connection::open(dst)?;
    let mode: String = d.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        bail!("{}: could not set journal_mode=DELETE (got {mode})", dst.display());
    }
    Ok(())
}

fn update_index(out: &Path, m: &Manifest) -> Result<()> {
    let path = out.join("index.json");
    let mut idx: serde_json::Value = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({ "format": FORMAT, "packs": [] }));
    if !idx["packs"].is_array() {
        idx["packs"] = serde_json::json!([]);
    }
    let packs = idx["packs"].as_array_mut().expect("array");
    packs.retain(|p| p["name"].as_str() != Some(m.name.as_str()));
    packs.push(serde_json::json!({
        "name": m.name,
        "version": m.version,
        "title": m.title,
        "size": m.total_size(),
        "installed_size": m.installed_size(),
    }));
    packs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let tmp = out.join(".index.json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(&idx)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// ── serve ────────────────────────────────────────────────────────────

/// Set an env var during single-threaded startup.
fn set_env(key: &str, val: &Path) {
    // SAFETY: called from `main` before any thread is spawned (before telemetry,
    // the daemon fork and the tokio runtime), so nothing can read the
    // environment concurrently.
    unsafe { std::env::set_var(key, val) };
}

fn set_env_if_unset(key: &str, val: &Path) {
    if std::env::var_os(key).is_none() {
        set_env(key, val);
    }
}

/// What `lore serve` opens from the installed packs.
#[derive(Debug, PartialEq)]
pub struct ServePlan {
    /// The pack whose `lore.db` is the primary db (its vec/atlas/links… are used).
    pub primary: String,
    pub primary_dir: PathBuf,
    /// Supplement pack dirs searched beside it, by pack name.
    pub supplements: Vec<PathBuf>,
    /// Packs installed but not served, and why.
    pub skipped: Vec<String>,
}

/// Choose the primary pack and the supplements from `packs` (sorted by name,
/// as [`installed`] returns them). The primary is `--pack <name>` if given,
/// else the largest base pack, else (no base installed) the largest pack.
/// Every other supplement pack is served beside it; other base packs are not.
pub fn plan_serve(packs: &[(PathBuf, Manifest)], pack: Option<&str>) -> Result<Option<ServePlan>> {
    if packs.is_empty() {
        if let Some(p) = pack {
            bail!("--pack {p}: no packs installed");
        }
        return Ok(None);
    }
    let largest = |role: Option<&str>| {
        packs.iter().filter(|(_, m)| role.is_none_or(|r| m.role == r)).max_by_key(|(_, m)| m.installed_size())
    };
    let (dir, m) = match pack {
        Some(p) => packs.iter().find(|(_, m)| m.name == p).ok_or_else(|| anyhow!("no installed pack named {p}"))?,
        None => largest(Some("base")).or_else(|| largest(None)).expect("packs is not empty"),
    };
    let mut plan =
        ServePlan { primary: m.name.clone(), primary_dir: dir.clone(), supplements: Vec::new(), skipped: Vec::new() };
    for (d, other) in packs.iter().filter(|(_, o)| o.name != m.name) {
        if other.role == "supplement" {
            plan.supplements.push(d.clone());
        } else {
            plan.skipped.push(format!("{} (a second base pack; choose one with --pack)", other.name));
        }
    }
    Ok(Some(plan))
}

/// Pick the packs for `lore serve` and point the engine's env vars at them.
/// Returns the primary pack's `lore.db`, or `None` if no packs are installed.
/// Must be called before any thread is spawned.
pub fn resolve_serve(data: Option<&str>, pack: Option<&str>) -> Result<Option<String>> {
    let data = data_dir(data);
    let packs = installed(&data)?;
    let Some(plan) = plan_serve(&packs, pack).with_context(|| format!("packs in {}", data.join("packs").display()))? else {
        return Ok(None);
    };
    let (dir, m) = packs.iter().find(|(_, m)| m.name == plan.primary).expect("planned from these packs");
    if m.role != "base" && pack.is_none() {
        eprintln!("no base pack installed; serving the largest pack, {}, as the primary", m.name);
    }
    let db = dir.join("lore.db");
    if dir.join("vec").is_dir() {
        set_env_if_unset("LORE_VEC_DIR", &dir.join("vec"));
        if std::env::var_os("LORE_EMBED_URL").is_none() {
            eprintln!("{} has vectors; semantic search needs LORE_EMBED_URL (an embeddings server for {})", m.name, m.embedding["model"].as_str().unwrap_or("its embedding model"));
        }
    }
    if dir.join("atlas").is_dir() {
        set_env_if_unset("LORE_ATLAS_DIR", &dir.join("atlas"));
    }
    // Supplements reach lore-query as a path list; LORE_TEXTBOOKS_* stay separate.
    if !plan.supplements.is_empty() {
        if std::env::var_os("LORE_SUPPLEMENTS").is_some() {
            eprintln!("LORE_SUPPLEMENTS is set; not adding the installed supplement packs");
        } else {
            let joined = std::env::join_paths(&plan.supplements).context("supplement pack path")?;
            set_env("LORE_SUPPLEMENTS", Path::new(&joined));
            for d in &plan.supplements {
                eprintln!("supplement pack: {}", d.file_name().unwrap_or_default().to_string_lossy());
            }
        }
    }
    for s in &plan.skipped {
        eprintln!("not served: {s}");
    }
    eprintln!("serving pack {} {} ({})", m.name, m.version, db.display());
    Ok(Some(db.to_string_lossy().into_owned()))
}

// ── tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn tmpdir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "lore-packs-test-{}-{tag}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest(files: Vec<FileEntry>) -> Manifest {
        Manifest {
            format: 1,
            name: "test-pack".into(),
            version: "1".into(),
            title: String::new(),
            description: String::new(),
            role: "base".into(),
            source: serde_json::Value::Null,
            license: serde_json::Value::Null,
            embedding: serde_json::Value::Null,
            parts: vec!["core".into()],
            articles: 0,
            built_at: String::new(),
            lore: String::new(),
            files,
        }
    }

    fn fe(path: &str, part: &str) -> FileEntry {
        FileEntry {
            path: path.into(),
            part: part.into(),
            size: 1,
            sha256: "a".repeat(64),
            compression: None,
            raw_size: None,
            raw_sha256: None,
        }
    }

    #[test]
    fn serve_plan_opens_every_supplement() {
        let pk = |name: &str, role: &str, size: u64| {
            let mut m = manifest(vec![FileEntry { size, ..fe("lore.db", "core") }]);
            m.name = name.into();
            m.role = role.into();
            (PathBuf::from("/p").join(name), m)
        };
        assert_eq!(plan_serve(&[], None).unwrap(), None);
        assert!(plan_serve(&[], Some("x")).is_err());

        // base + three supplements: all three served beside the base
        let packs = vec![pk("nasa", "supplement", 5), pk("oeis", "supplement", 9), pk("simple", "base", 3), pk("tb", "supplement", 1)];
        let p = plan_serve(&packs, None).unwrap().unwrap();
        assert_eq!(p.primary, "simple");
        assert_eq!(p.supplements, vec![PathBuf::from("/p/nasa"), PathBuf::from("/p/oeis"), PathBuf::from("/p/tb")]);
        assert!(p.skipped.is_empty());

        // no base: the largest pack is primary, the rest are supplements
        let p = plan_serve(&packs[..2], None).unwrap().unwrap();
        assert_eq!((p.primary.as_str(), p.supplements.clone()), ("oeis", vec![PathBuf::from("/p/nasa")]));
        let p = plan_serve(&packs[..1], None).unwrap().unwrap();
        assert_eq!((p.primary.as_str(), p.supplements.len()), ("nasa", 0));

        // two bases: the largest wins, the other is reported; --pack picks any pack
        let mut two = packs.clone();
        two.push(pk("wiki-en", "base", 100));
        let p = plan_serve(&two, None).unwrap().unwrap();
        assert_eq!(p.primary, "wiki-en");
        assert_eq!(p.supplements.len(), 3);
        assert_eq!(p.skipped.len(), 1);
        let p = plan_serve(&two, Some("nasa")).unwrap().unwrap();
        assert_eq!(p.primary, "nasa");
        assert_eq!(p.supplements, vec![PathBuf::from("/p/oeis"), PathBuf::from("/p/tb")]);
        assert!(plan_serve(&two, Some("missing")).is_err());
    }

    #[test]
    fn validation() {
        let ok = manifest(vec![fe("lore.db", "core"), fe("vec/i8.bin", "vectors")]);
        validate(&ok, Some("test-pack")).unwrap();
        assert!(validate(&ok, Some("other")).is_err());

        let mut m = ok.clone();
        m.format = 2;
        assert!(validate(&m, None).is_err(), "unknown format");

        for (path, part) in [
            ("/etc/passwd", "core"),
            ("../lore.db", "core"),
            ("vec/../lore.db", "core"),
            ("vec//i8.bin", "vectors"),
            ("C:\\lore.db", "core"),
            ("evil.db", "core"),
            ("vec/i8.bin", "core"),
            ("lore.db", "bogus"),
        ] {
            let m = manifest(vec![fe("lore.db", "core"), fe(path, part)]);
            assert!(validate(&m, None).is_err(), "{path} / {part} should be rejected");
        }

        let mut m = ok.clone();
        m.parts.push("bogus".into());
        assert!(validate(&m, None).is_err(), "unknown part in parts");

        let mut m = ok.clone();
        m.files[0].compression = Some("zstd".into());
        assert!(validate(&m, None).is_err(), "zstd without raw_size/raw_sha256");
        m.files[0].raw_size = Some(2);
        assert!(validate(&m, None).is_err(), "zstd without raw_sha256");
        m.files[0].raw_sha256 = Some("b".repeat(64));
        validate(&m, None).unwrap();
        assert_eq!(m.files[0].remote_path(), "lore.db.zst");
        assert_eq!(m.files[0].installed_size(), 2);
        m.files[0].raw_sha256 = Some("B".repeat(64));
        assert!(validate(&m, None).is_err(), "malformed raw_sha256");
        m.files[0].raw_sha256 = Some("b".repeat(64));
        m.files[0].compression = Some("gzip".into());
        assert!(validate(&m, None).is_err(), "unknown compression");
        m.files[0].compression = Some(serde_json::json!({"zstd": 1}));
        assert!(validate(&m, None).is_err(), "non-string compression");

        assert!(validate(&manifest(vec![fe("links.db", "links")]), None).is_err(), "no core");

        for bad in ["", "Bad", "-x", "a_b", &"a".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_name("wikipedia-simple") && valid_name("0x"));
    }

    type Log = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// Minimal static HTTP/1.1 server over `root` that honours `Range: bytes=N-`.
    fn serve(root: PathBuf) -> (String, Log) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let log: Log = Arc::default();
        let log2 = log.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut range = None;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                    {
                        range = Some(v.trim().to_string());
                    }
                }
                log2.lock().unwrap().push((path.clone(), range.clone()));
                let file = root.join(path.trim_start_matches('/'));
                let Ok(body) = fs::read(&file) else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                let start: usize = range
                    .as_deref()
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.strip_suffix('-'))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let head = if range.is_some() {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len() - 1,
                        body.len(),
                        body.len() - start
                    )
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                };
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body[start..]);
            }
        });
        (format!("http://{addr}"), log)
    }

    #[test]
    fn build_pull_noop_resume() {
        let src = tmpdir("src");
        {
            let db = lore_db::LoreDb::open(src.join("lore.db").to_str().unwrap()).unwrap();
            db.upsert_article(&lore_core::Article {
                slug: "hello".into(),
                title: "Hello".into(),
                body: "Hello, world.".into(),
                stage: lore_core::Stage::Raw,
                source: lore_core::Source::Wikipedia,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: None,
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        }
        fs::create_dir_all(src.join("vec")).unwrap();
        fs::write(src.join("vec/meta.json"), br#"{"dims":4}"#).unwrap();
        let big: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        fs::write(src.join("vec/i8.bin"), &big).unwrap();
        fs::write(src.join("stray.txt"), b"not on the allowlist").unwrap();
        let tpl = src.join("template.json");
        fs::write(
            &tpl,
            br#"{"name":"tiny","version":"1","title":"Tiny","description":"d","role":"base",
                 "source":{"name":"test"},"license":{"spdx":"CC0-1.0","attribution":"x"},
                 "embedding":{"model":"m","dims":4,"dtype":"int8"}}"#,
        )
        .unwrap();

        let host = tmpdir("host");
        let m = build(&src, &host, &tpl, true, true).unwrap();
        assert_eq!(m.articles, 1);
        assert_eq!(m.parts, vec!["core", "vectors"]);
        let paths: Vec<_> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["lore.db", "vec/meta.json", "vec/i8.bin"]);
        for f in &m.files {
            assert!(f.is_zstd(), "{}", f.path);
            let zst = host.join("tiny").join(format!("{}.zst", f.path));
            assert!(zst.exists() && !host.join("tiny").join(&f.path).exists(), "{}", f.path);
            assert_eq!(sha256_file(&zst).unwrap(), f.sha256, "{}", f.path);
        }
        let i8 = m.files.iter().find(|f| f.path == "vec/i8.bin").unwrap();
        assert_eq!(i8.raw_size, Some(big.len() as u64));
        assert_eq!(i8.raw_sha256.as_deref(), Some(hex(&Sha256::digest(&big)).as_str()));
        assert!(!host.join("tiny/stray.txt").exists() && !host.join("tiny/stray.txt.zst").exists());
        let idx: serde_json::Value = serde_json::from_slice(&fs::read(host.join("index.json")).unwrap()).unwrap();
        assert_eq!(idx["packs"][0]["name"], "tiny");
        assert_eq!(idx["packs"][0]["size"], m.total_size());
        assert_eq!(idx["packs"][0]["installed_size"], m.installed_size());

        let (base, log) = serve(host.clone());
        let data = tmpdir("data");
        let d = data.to_str().unwrap();
        let dest = pull("tiny", Some(&base), Some(d)).unwrap();
        for f in &m.files {
            assert_eq!(sha256_file(&dest.join(&f.path)).unwrap(), f.installed_sha256(), "{}", f.path);
            assert!(!dest.join(format!("{}.zst", f.path)).exists(), "{}", f.path);
        }
        let mut reqs: Vec<_> = log.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        reqs.sort();
        assert_eq!(reqs, vec!["/tiny/lore.db.zst", "/tiny/pack.json", "/tiny/vec/i8.bin.zst", "/tiny/vec/meta.json.zst"]);
        {
            let c = rusqlite::Connection::open(dest.join("lore.db")).unwrap();
            let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode, "delete");
        }
        assert_eq!(fs::read(dest.join("vec/i8.bin")).unwrap(), big);
        assert!(dest.join("pack.json").exists());
        assert!(verify(&dest, &m).unwrap().is_empty());
        assert_eq!(installed(&data).unwrap().len(), 1);

        // verify checks the installed (raw) bytes.
        let mut bad = fs::read(dest.join("vec/meta.json")).unwrap();
        bad[0] ^= 1;
        fs::write(dest.join("vec/meta.json"), &bad).unwrap();
        assert_eq!(verify(&dest, &m).unwrap(), vec!["vec/meta.json sha256 mismatch".to_string()]);
        bad[0] ^= 1;
        fs::write(dest.join("vec/meta.json"), &bad).unwrap();

        // Same version again: only pack.json is fetched.
        log.lock().unwrap().clear();
        pull("tiny", Some(&base), Some(d)).unwrap();
        let reqs: Vec<_> = log.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(reqs, vec!["/tiny/pack.json"]);

        // Resume: remove, then pre-place half of vec/i8.bin.zst in the partial dir.
        let zst = fs::read(host.join("tiny/vec/i8.bin.zst")).unwrap();
        let half = zst.len() / 2;
        remove(&data, "tiny").unwrap();
        let partial = data.join("packs/.partial/tiny-1/vec");
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("i8.bin.zst"), &zst[..half]).unwrap();
        log.lock().unwrap().clear();
        let dest = pull("tiny", Some(&base), Some(d)).unwrap();
        assert_eq!(fs::read(dest.join("vec/i8.bin")).unwrap(), big);
        let ranged: Vec<_> = log.lock().unwrap().iter().filter(|(_, r)| r.is_some()).cloned().collect();
        assert_eq!(ranged, vec![("/tiny/vec/i8.bin.zst".to_string(), Some(format!("bytes={half}-")))]);
        assert!(!data.join("packs/.partial/tiny-1").exists());

        // An already-decompressed file in the partial dir is kept: no download.
        remove(&data, "tiny").unwrap();
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("i8.bin"), &big).unwrap();
        log.lock().unwrap().clear();
        let dest = pull("tiny", Some(&base), Some(d)).unwrap();
        assert_eq!(fs::read(dest.join("vec/i8.bin")).unwrap(), big);
        assert!(!log.lock().unwrap().iter().any(|(p, _)| p.contains("i8.bin")));

        // A corrupt decompressed file of full length is re-downloaded, not kept.
        remove(&data, "tiny").unwrap();
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("i8.bin"), vec![0u8; big.len()]).unwrap();
        let dest = pull("tiny", Some(&base), Some(d)).unwrap();
        assert_eq!(fs::read(dest.join("vec/i8.bin")).unwrap(), big);

        // --no-compress: the raw layout still builds, serves and installs.
        let raw_host = tmpdir("rawhost");
        let rm = build(&src, &raw_host, &tpl, false, false).unwrap();
        assert!(!raw_host.join("index.json").exists(), "--no-index leaves index.json alone");
        assert!(rm.files.iter().all(|f| !f.is_zstd() && f.raw_size.is_none()));
        assert!(raw_host.join("tiny/lore.db").exists() && !raw_host.join("tiny/lore.db.zst").exists());
        assert_eq!(rm.total_size(), rm.installed_size());
        let (raw_base, raw_log) = serve(raw_host.clone());
        let raw_data = tmpdir("rawdata");
        let dest = pull("tiny", Some(&raw_base), Some(raw_data.to_str().unwrap())).unwrap();
        let mut reqs: Vec<_> = raw_log.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
        reqs.sort();
        assert_eq!(reqs, vec!["/tiny/lore.db", "/tiny/pack.json", "/tiny/vec/i8.bin", "/tiny/vec/meta.json"]);
        assert_eq!(fs::read(dest.join("vec/i8.bin")).unwrap(), big);
        assert!(verify(&dest, &rm).unwrap().is_empty());

        for p in [src, host, data, raw_host, raw_data] {
            let _ = fs::remove_dir_all(p);
        }
    }
}
