//! Finds KiCad's symbol libraries, searches them and reads symbols in the
//! form a schematic embeds.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::{json, Value};

use crate::schematic::{self, LibSymbol};
use crate::sexpr::{self, item_spans, quote, Node};
use crate::table::table;

/// Where this computer keeps KiCad and its settings.
#[derive(Debug, Clone, Default)]
pub struct Machine {
    /// `windows`, `macos` or `linux`.
    pub os: String,
    pub env: HashMap<String, String>,
    /// kicad-cli of the running KiCad, when known. Its folder leads to the stock libraries.
    pub cli: Option<PathBuf>,
    /// Major and minor version of the running KiCad, when known.
    pub version: Option<(u32, u32)>,
}

fn version_of(name: &str) -> Option<(u32, u32)> {
    let (a, b) = name.split_once('.')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Sub-folders named like a KiCad version, newest first.
fn version_dirs(dir: &Path) -> Vec<((u32, u32), PathBuf)> {
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((version_of(&e.file_name().to_string_lossy())?, e.path())))
        .collect();
    out.sort();
    out.reverse();
    out
}

impl Machine {
    pub fn current(cli: Option<String>, version: Option<(u32, u32)>) -> Machine {
        Machine {
            os: std::env::consts::OS.to_string(),
            env: std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect(),
            cli: cli.map(PathBuf::from),
            version,
        }
    }

    fn var(&self, name: &str) -> Option<&str> {
        self.env
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    fn home(&self) -> PathBuf {
        self.var(if self.os == "windows" {
            "USERPROFILE"
        } else {
            "HOME"
        })
        .map(PathBuf::from)
        .unwrap_or_default()
    }

    /// Install folders of KiCad on Windows, the running version first.
    fn windows_installs(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for var in ["ProgramFiles", "PROGRAMFILES", "LOCALAPPDATA"] {
            if let Some(v) = self.var(var) {
                let base = if var == "LOCALAPPDATA" {
                    Path::new(v).join("Programs")
                } else {
                    PathBuf::from(v)
                };
                found.extend(version_dirs(&base.join("KiCad")));
            }
        }
        found.sort_by_key(|(v, _)| (Some(*v) != self.version, std::cmp::Reverse(*v)));
        found.into_iter().map(|(_, p)| p).collect()
    }

    /// A kicad-cli that exists: the one KiCad named, or one in the usual places.
    pub fn find_cli(&self) -> Option<PathBuf> {
        if let Some(c) = self.cli.as_ref().filter(|c| c.is_file()) {
            return Some(c.clone());
        }
        let mut spots = Vec::new();
        match self.os.as_str() {
            "windows" => {
                for i in self.windows_installs() {
                    spots.push(i.join("bin").join("kicad-cli.exe"));
                }
            }
            "macos" => spots.push(PathBuf::from(
                "/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli",
            )),
            _ => spots.extend(["/usr/bin/kicad-cli", "/usr/local/bin/kicad-cli"].map(Into::into)),
        }
        spots.into_iter().find(|p| p.is_file())
    }

    /// The folder that holds KiCad's own `symbols` and `template` folders.
    fn stock_dir(&self) -> Option<PathBuf> {
        let mut spots: Vec<PathBuf> = Vec::new();
        if let Some(bin) = self.cli.as_ref().and_then(|c| c.parent()) {
            if let Some(up) = bin.parent() {
                spots.extend([up.join("share").join("kicad"), up.join("SharedSupport")]);
            }
        }
        match self.os.as_str() {
            "windows" => spots.extend(
                self.windows_installs()
                    .into_iter()
                    .map(|i| i.join("share").join("kicad")),
            ),
            "macos" => spots.push("/Applications/KiCad/KiCad.app/Contents/SharedSupport".into()),
            _ => spots.extend(["/usr/share/kicad", "/usr/local/share/kicad"].map(Into::into)),
        }
        spots.into_iter().find(|p| p.join("symbols").is_dir())
    }

    /// KiCad's settings folder for the running version, or else the newest one.
    fn config_dir(&self) -> Option<PathBuf> {
        let base = match self.var("KICAD_CONFIG_HOME") {
            Some(v) => PathBuf::from(v),
            None => match self.os.as_str() {
                "windows" => Path::new(self.var("APPDATA")?).join("kicad"),
                "macos" => self.home().join("Library/Preferences/kicad"),
                _ => self
                    .var("XDG_CONFIG_HOME")
                    .map_or_else(|| self.home().join(".config"), PathBuf::from)
                    .join("kicad"),
            },
        };
        let dirs = version_dirs(&base);
        match self.version {
            Some(v) => dirs.into_iter().find(|(d, _)| *d == v),
            None => dirs.into_iter().next(),
        }
        .map(|(_, p)| p)
    }

    /// Fills in `${NAME}` in a library table path.
    fn expand(&self, uri: &str, project_dir: Option<&Path>) -> Option<PathBuf> {
        let mut out = String::new();
        let mut rest = uri;
        while let Some(i) = rest.find("${") {
            out.push_str(&rest[..i]);
            let end = rest[i..].find('}')? + i;
            out.push_str(&self.lookup(&rest[i + 2..end], project_dir)?);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(PathBuf::from(out))
    }

    fn lookup(&self, name: &str, project_dir: Option<&Path>) -> Option<String> {
        if name == "KIPRJMOD" {
            return project_dir.map(|p| p.display().to_string());
        }
        if let Some(v) = self.var(name) {
            return Some(v.to_string());
        }
        let configured = self
            .config_dir()
            .and_then(|d| std::fs::read_to_string(d.join("kicad_common.json")).ok())
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["environment"]["vars"][name].as_str().map(String::from));
        if configured.as_ref().is_some_and(|v| !v.is_empty()) {
            return configured;
        }
        let stock = |sub: &str| self.stock_dir().map(|d| d.join(sub).display().to_string());
        if name.ends_with("_SYMBOL_DIR") {
            stock("symbols")
        } else if name.ends_with("_FOOTPRINT_DIR") {
            stock("footprints")
        } else if name.ends_with("_TEMPLATE_DIR") {
            stock("template")
        } else if name.ends_with("_3RD_PARTY") {
            let (a, b) = self
                .version
                .or_else(|| version_of(&self.config_dir()?.file_name()?.to_string_lossy()))?;
            let tail = format!("{a}.{b}");
            let bases = if self.os == "linux" {
                vec![self.home().join(".local/share/kicad")]
            } else {
                vec![
                    self.home().join("Documents/KiCad"),
                    self.home().join("OneDrive/Documents/KiCad"),
                ]
            };
            bases
                .into_iter()
                .map(|b| b.join(&tail).join("3rdparty"))
                .find(|p| p.is_dir())
                .map(|p| p.display().to_string())
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub name: String,
    /// A `.kicad_sym` file, or a folder of them (one symbol per file).
    pub path: PathBuf,
}

/// The libraries KiCad would offer for a project.
#[derive(Debug, Default)]
pub struct Libraries {
    pub list: Vec<Library>,
    /// Libraries in the tables whose files were not found.
    pub missing: Vec<String>,
}

fn read_table(
    m: &Machine,
    table: &Path,
    project_dir: Option<&Path>,
    depth: usize,
    out: &mut Libraries,
) {
    let Some(root) = std::fs::read_to_string(table)
        .ok()
        .and_then(|t| sexpr::parse(&t).ok())
    else {
        return;
    };
    for lib in root.children("lib") {
        let (Some(name), Some(uri)) = (lib.value("name"), lib.value("uri")) else {
            continue;
        };
        if lib.child("disabled").is_some() || out.list.iter().any(|l| l.name == name) {
            continue;
        }
        let path = m.expand(uri, project_dir).filter(|p| p.exists());
        match path {
            // KiCad 10 lets one table include another, such as the stock libraries.
            Some(p) if lib.value("type") == Some("Table") => {
                if depth < 4 {
                    read_table(m, &p, project_dir, depth + 1, out);
                }
            }
            Some(path) => out.list.push(Library {
                name: name.into(),
                path,
            }),
            None => out.missing.push(name.into()),
        }
    }
}

/// Which of KiCad's two sets of libraries to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Symbols,
    Footprints,
}

impl Kind {
    pub fn table(self) -> &'static str {
        match self {
            Kind::Symbols => "sym-lib-table",
            Kind::Footprints => "fp-lib-table",
        }
    }

    /// The stock folder, and what its libraries end in.
    fn stock(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Kind::Symbols => ("symbols", &["kicad_sym", "kicad_symdir"]),
            Kind::Footprints => ("footprints", &["pretty"]),
        }
    }
}

/// Reads the project's symbol library table, then the user's.
pub fn libraries(m: &Machine, project_dir: Option<&Path>) -> Libraries {
    libraries_of(m, project_dir, Kind::Symbols)
}

pub fn libraries_of(m: &Machine, project_dir: Option<&Path>, kind: Kind) -> Libraries {
    let mut out = Libraries::default();
    if let Some(d) = project_dir {
        read_table(m, &d.join(kind.table()), project_dir, 0, &mut out);
    }
    let own = out.list.len();
    if let Some(c) = m.config_dir() {
        read_table(m, &c.join(kind.table()), project_dir, 0, &mut out);
    }
    if out.list.len() == own {
        // KiCad has not been set up here yet: use what it ships with.
        if let Some(s) = m.stock_dir() {
            let (folder, endings) = kind.stock();
            let mut files: Vec<PathBuf> = std::fs::read_dir(s.join(folder))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .is_some_and(|e| endings.iter().any(|x| e == *x))
                })
                .collect();
            files.sort();
            for path in files {
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                if !out.list.iter().any(|l| l.name == name) {
                    out.list.push(Library {
                        name: name.into_owned(),
                        path,
                    });
                }
            }
        }
    }
    out
}

/// One symbol of a library file, located but not fully parsed.
#[derive(Debug, Clone)]
struct Raw {
    name: String,
    file: usize,
    span: Range<usize>,
    extends: Option<String>,
    description: String,
    keywords: String,
    power: bool,
}

/// A library's text with an index of its symbols.
struct Content {
    texts: Vec<String>,
    raws: Vec<Raw>,
    by_name: HashMap<String, usize>,
}

fn atom(text: &str, span: &Range<usize>) -> String {
    match sexpr::parse(&text[span.clone()]) {
        Ok(Node::Atom(a)) => a,
        _ => String::new(),
    }
}

fn head_is(text: &str, span: &Range<usize>, head: &str) -> bool {
    text[span.clone()]
        .strip_prefix('(')
        .and_then(|t| t.trim_start().strip_prefix(head))
        .is_some_and(|t| !t.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
}

fn index(texts: Vec<String>) -> Result<Content, String> {
    let mut raws = Vec::new();
    for (file, text) in texts.iter().enumerate() {
        let open = text.find('(').ok_or("empty library file")?;
        for span in item_spans(text, open).map_err(|e| e.to_string())? {
            if !head_is(text, &span, "symbol") {
                continue;
            }
            let items = item_spans(text, span.start).map_err(|e| e.to_string())?;
            let mut raw = Raw {
                name: items.get(1).map(|s| atom(text, s)).unwrap_or_default(),
                file,
                span,
                extends: None,
                description: String::new(),
                keywords: String::new(),
                power: false,
            };
            for it in &items {
                if head_is(text, it, "extends") {
                    raw.extends = sexpr::parse(&text[it.clone()])
                        .ok()
                        .and_then(|n| n.arg(0).map(String::from));
                } else if head_is(text, it, "power") {
                    raw.power = true;
                } else if head_is(text, it, "property") {
                    let body = &text[it.clone()];
                    let wanted = ["\"Description\"", "\"ki_description\"", "\"ki_keywords\""];
                    if wanted.iter().any(|w| body[9..].trim_start().starts_with(w)) {
                        if let Ok(n) = sexpr::parse(body) {
                            let v = n.arg(1).unwrap_or("").to_string();
                            match n.arg(0) {
                                Some("ki_keywords") => raw.keywords = v,
                                _ => raw.description = v,
                            }
                        }
                    }
                }
            }
            raws.push(raw);
        }
    }
    let by_name = raws
        .iter()
        .enumerate()
        .map(|(i, r)| (r.name.clone(), i))
        .collect();
    Ok(Content {
        texts,
        raws,
        by_name,
    })
}

pub(crate) fn stamp(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

type Cached = (Option<SystemTime>, Arc<Entries>);

/// What a search needs from a library, kept so the files are read once.
#[derive(Debug)]
pub(crate) struct Entries(pub Vec<Found>);

#[derive(Debug, Clone, Default)]
pub(crate) struct Found {
    pub name: String,
    pub description: String,
    pub keywords: String,
    pub power: bool,
}

fn read_content(lib: &Library) -> Result<Content, String> {
    let read = |p: &Path| {
        std::fs::read_to_string(p).map_err(|e| format!("Could not read {}: {e}", p.display()))
    };
    let texts = if lib.path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&lib.path)
            .map_err(|e| format!("Could not read {}: {e}", lib.path.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "kicad_sym"))
            .collect();
        files.sort();
        files.iter().map(|p| read(p)).collect::<Result<_, _>>()?
    } else {
        vec![read(&lib.path)?]
    };
    index(texts).map_err(|e| format!("Could not read library {}: {e}", lib.name))
}

fn entries(lib: &Library) -> Option<Arc<Entries>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Cached>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let now = stamp(&lib.path);
    if let Some((t, e)) = cache.lock().ok()?.get(&lib.path) {
        if *t == now {
            return Some(e.clone());
        }
    }
    let content = read_content(lib).ok()?;
    let found = content
        .raws
        .iter()
        .map(|r| {
            // Variants usually repeat the description; fall back to the parent's.
            let parent = r
                .extends
                .as_ref()
                .and_then(|p| content.by_name.get(p))
                .map(|&i| &content.raws[i]);
            let or = |own: &String, of: fn(&Raw) -> &String| {
                if own.is_empty() {
                    parent.map(of).cloned().unwrap_or_default()
                } else {
                    own.clone()
                }
            };
            Found {
                name: r.name.clone(),
                description: or(&r.description, |p| &p.description),
                keywords: or(&r.keywords, |p| &p.keywords),
                power: r.power || parent.is_some_and(|p| p.power),
            }
        })
        .collect();
    let e = Arc::new(Entries(found));
    cache
        .lock()
        .ok()?
        .insert(lib.path.clone(), (now, e.clone()));
    Some(e)
}

/// Lower is better. None when a word of the query is not found.
fn rank(lib: &str, f: &Found, words: &[String]) -> Option<(u32, usize)> {
    let name = f.name.to_lowercase();
    let lib_l = lib.to_lowercase();
    let keywords = f.keywords.to_lowercase();
    let description = f.description.to_lowercase();
    let mut score = 0;
    for w in words {
        score += if name == *w || format!("{lib_l}:{name}") == *w {
            0
        } else if name.starts_with(w.as_str()) {
            2
        } else if name.split(['_', '-', ' ']).any(|part| part == w) {
            3 // 0603 in R_0603_1608Metric, not in R_0201_0603Metric
        } else if name.contains(w.as_str()) {
            4
        } else if keywords.split([' ', ',']).any(|k| k == w) {
            5
        } else if lib_l.contains(w.as_str()) {
            6
        } else if keywords.contains(w.as_str()) || description.contains(w.as_str()) {
            8
        } else {
            return None;
        };
    }
    // The generic parts are what people mean by "resistor" or "npn".
    if lib != "Device" {
        score += 1;
    }
    // Libraries added by a plugin come after KiCad's own.
    if lib.starts_with("PCM_") {
        score += 1;
    }
    Some((score, f.name.len()))
}

/// Finds symbols whose name, keywords, description or library hold every word.
pub fn search(libs: &Libraries, query: &str, limit: usize) -> Value {
    let (total, hits) = find(libs, query, limit, entries);
    let symbols: Vec<Value> = hits
        .iter()
        .map(|(lib, f)| {
            let mut v =
                json!({ "lib_id": format!("{lib}:{}", f.name), "description": f.description });
            if f.power {
                v["power"] = json!(true);
            }
            v
        })
        .collect();
    let mut out = json!({ "total": total, "symbols": symbols });
    if libs.list.is_empty() {
        out["problem"] = json!("No KiCad symbol libraries were found on this computer.");
    }
    out
}

/// The best `limit` hits for a query with their library, and how many there are.
/// `read` gives a library's contents.
pub(crate) fn find(
    libs: &Libraries,
    query: &str,
    limit: usize,
    read: impl Fn(&Library) -> Option<Arc<Entries>> + Sync,
) -> (usize, Vec<(String, Found)>) {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    // The stock libraries are over 200 MB, so read them side by side.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let all: Mutex<Vec<(usize, Arc<Entries>)>> = Mutex::default();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(lib) = libs.list.get(i) else { break };
                if let (Some(e), Ok(mut all)) = (read(lib), all.lock()) {
                    all.push((i, e));
                }
            });
        }
    });
    let all = all.into_inner().unwrap_or_default();
    let mut hits: Vec<((u32, usize), &str, &Found)> = Vec::new();
    for (i, e) in &all {
        let lib = libs.list[*i].name.as_str();
        for f in &e.0 {
            if let Some(r) = rank(lib, f, &words) {
                hits.push((r, lib, f));
            }
        }
    }
    hits.sort_by(|a, b| (a.0, a.1, &a.2.name).cmp(&(b.0, b.1, &b.2.name)));
    let best = hits.iter().take(limit);
    let best = best
        .map(|(_, lib, f)| (lib.to_string(), (*f).clone()))
        .collect();
    (hits.len(), best)
}

/// A symbol ready to embed in a schematic.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub lib_id: String,
    /// The `(symbol "Lib:Name" ...)` text for the sheet's library cache.
    pub text: String,
    pub node: Node,
    pub symbol: LibSymbol,
}

impl Loaded {
    /// Reads a symbol from its text in a sheet's library cache.
    pub fn from_cache(lib_id: &str, text: &str) -> Result<Loaded, String> {
        let node = sexpr::parse(text).map_err(|e| e.to_string())?;
        Ok(Loaded {
            lib_id: lib_id.into(),
            text: text.into(),
            symbol: schematic::lib_symbol(&node),
            node,
        })
    }

    pub fn property(&self, key: &str) -> &str {
        self.node.property(key).unwrap_or("")
    }
}

/// Copies a symbol's text with a new name, taking what a variant leaves out
/// from the symbol it extends, as KiCad does when it places one.
fn flatten(c: &Content, name: &str, depth: usize) -> Result<Vec<String>, String> {
    let raw = c
        .by_name
        .get(name)
        .map(|&i| &c.raws[i])
        .ok_or_else(|| format!("no symbol {name}"))?;
    let text = &c.texts[raw.file];
    let own: Vec<&str> = item_spans(text, raw.span.start)
        .map_err(|e| e.to_string())?
        .into_iter()
        .skip(2)
        .map(|s| &text[s])
        .collect();
    let Some(parent) = &raw.extends else {
        return Ok(own.into_iter().map(String::from).collect());
    };
    if depth > 8 {
        return Err(format!("{name} extends itself"));
    }
    let key = |item: &str| -> (String, String) {
        let n = item_spans(item, 0).unwrap_or_default();
        let head = n.first().map(|s| atom(item, s)).unwrap_or_default();
        let arg = if head == "property" || head == "symbol" {
            n.get(1).map(|s| atom(item, s)).unwrap_or_default()
        } else {
            String::new()
        };
        (head, arg)
    };
    let mut own: Vec<((String, String), Option<&str>)> = own
        .into_iter()
        .map(|i| (key(i), Some(i)))
        .filter(|(k, _)| k.0 != "extends")
        .collect();
    let mut out = Vec::new();
    let mut last_property = 0;
    for item in flatten(c, parent, depth + 1)? {
        let k = key(&item);
        if k.0 == "symbol" {
            // Drawings are named after the symbol: PARENT_1_1 becomes NAME_1_1.
            let spans = item_spans(&item, 0).map_err(|e| e.to_string())?;
            let sub = k.1.strip_prefix(parent.as_str()).unwrap_or(&k.1);
            let mut renamed = item.clone();
            renamed.replace_range(spans[1].clone(), &quote(&format!("{name}{sub}")));
            out.push(renamed);
            continue;
        }
        let mine = own.iter_mut().find(|(o, v)| *o == k && v.is_some());
        out.push(match mine.and_then(|(_, v)| v.take()) {
            Some(v) => v.to_string(),
            None => item,
        });
        if k.0 == "property" {
            last_property = out.len();
        }
    }
    let rest: Vec<String> = own
        .into_iter()
        .filter_map(|(_, v)| v.map(String::from))
        .collect();
    out.splice(last_property..last_property, rest);
    Ok(out)
}

/// Reads `Library:Symbol` from the libraries.
pub fn load(libs: &Libraries, lib_id: &str) -> Result<Loaded, String> {
    let (lib_name, name) = lib_id.split_once(':').ok_or_else(|| {
        format!("{lib_id:?} is not a symbol id. Use Library:Symbol, such as Device:R.")
    })?;
    let lib = libs
        .list
        .iter()
        .find(|l| l.name == lib_name)
        .ok_or_else(|| {
            if libs.list.is_empty() {
                "No KiCad symbol libraries were found on this computer.".to_string()
            } else if libs.missing.iter().any(|m| m == lib_name) {
                format!("The files of library {lib_name} were not found.")
            } else {
                format!("There is no symbol library {lib_name}. Use search_symbols to find one.")
            }
        })?;
    let content = read_content(lib)?;
    if !content.by_name.contains_key(name) {
        let low = name.to_lowercase();
        let mut near: Vec<&str> = content
            .raws
            .iter()
            .map(|r| r.name.as_str())
            .filter(|n| {
                let n = n.to_lowercase();
                n.contains(&low) || low.contains(&n)
            })
            .take(5)
            .collect();
        near.sort_unstable();
        let hint = if near.is_empty() {
            "Use search_symbols to find one.".to_string()
        } else {
            format!("Close names: {}.", near.join(", "))
        };
        return Err(format!("Library {lib_name} has no symbol {name}. {hint}"));
    }
    let items = flatten(&content, name, 0).map_err(|e| format!("Could not read {lib_id}: {e}"))?;
    let text = format!("(symbol {}\n{}\n)", quote(lib_id), items.join("\n"));
    Loaded::from_cache(lib_id, &text).map_err(|e| format!("Could not read {lib_id}: {e}"))
}

/// Side of the body a pin sits on when the symbol is not rotated.
pub fn side(angle: i32) -> &'static str {
    match angle.rem_euclid(360) {
        0 => "left",
        90 => "bottom",
        180 => "right",
        _ => "top",
    }
}

/// What Claude needs to use a symbol: its pins by unit and its defaults.
pub fn describe(s: &Loaded) -> Value {
    let units: HashSet<u32> = s.symbol.pins.iter().map(|p| p.unit).collect();
    let mut units: Vec<u32> = units.into_iter().collect();
    units.sort_unstable();
    let units: Vec<Value> = units
        .into_iter()
        .map(|u| {
            let mut pins: Vec<_> = s
                .symbol
                .pins
                .iter()
                .filter(|p| p.unit == u && p.body_style <= 1)
                .collect();
            pins.sort_by_key(|p| crate::netlist::natural_key("", &p.number));
            let pins: Vec<Vec<Value>> = pins
                .into_iter()
                .map(|p| {
                    vec![
                        json!(p.number),
                        json!(p.name),
                        json!(p.kind),
                        json!(side(p.angle)),
                        if p.hidden { json!(true) } else { Value::Null },
                    ]
                })
                .collect();
            let count = pins.len();
            let pins = table(&["number", "name", "type", "side", "hidden"], pins, count);
            json!({ "unit": if u == 0 { json!("all") } else { json!(u) }, "pins": pins })
        })
        .collect();
    json!({
        "lib_id": s.lib_id,
        "description": s.node.property("Description").or(s.node.property("ki_description")).unwrap_or(""),
        "keywords": s.property("ki_keywords"),
        "datasheet": s.property("Datasheet"),
        "reference_prefix": s.property("Reference"),
        "footprint": s.property("Footprint"),
        "footprint_filters": s.property("ki_fp_filters"),
        "power": s.symbol.power,
        "unit_count": s.symbol.unit_count,
        "units": units,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const LIB: &str = r##"(kicad_symbol_lib (version 20251024) (generator "x")
      (symbol "Reg" (pin_names (offset 1)) (in_bom yes)
        (property "Reference" "U" (at 0 0 0)) (property "Value" "Reg" (at 0 0 0))
        (property "Description" "Linear regulator" (at 0 0 0)) (property "ki_keywords" "ldo power" (at 0 0 0))
        (symbol "Reg_0_1" (rectangle (start -5.08 5.08) (end 5.08 -5.08)))
        (symbol "Reg_1_1"
          (pin power_in line (at -7.62 0 0) (length 2.54) (name "VIN") (number "1"))
          (pin power_in line (at 0 -7.62 90) (length 2.54) (name "GND") (number "2"))
          (pin power_out line (at 7.62 0 180) (length 2.54) (name "VOUT") (number "3")))
        (embedded_fonts no))
      (symbol "Reg-3.3" (extends "Reg")
        (property "Reference" "U" (at 0 0 0)) (property "Value" "Reg-3.3" (at 0 0 0))
        (property "Footprint" "Package:SOT" (at 0 0 0)) (embedded_fonts no)))"##;

    fn setup(name: &str) -> (PathBuf, Machine) {
        let dir = std::env::temp_dir().join(format!("kicad-symlib-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stock = dir.join("kicad/share/kicad");
        for d in ["symbols", "template"] {
            std::fs::create_dir_all(stock.join(d)).unwrap();
        }
        std::fs::create_dir_all(dir.join("kicad/bin")).unwrap();
        std::fs::write(stock.join("symbols/Power_IC.kicad_sym"), LIB).unwrap();
        std::fs::write(
            stock.join("template/sym-lib-table"),
            r#"(sym_lib_table (version 7)
              (lib (name "Power_IC") (type "KiCad") (uri "${KICAD10_SYMBOL_DIR}/Power_IC.kicad_sym") (options "") (descr ""))
              (lib (name "Gone") (type "KiCad") (uri "${KICAD10_SYMBOL_DIR}/Gone.kicad_sym") (options "") (descr "")))"#,
        )
        .unwrap();
        let m = Machine {
            os: "windows".into(),
            env: HashMap::from([(
                "APPDATA".to_string(),
                dir.join("roaming").display().to_string(),
            )]),
            cli: Some(dir.join("kicad/bin/kicad-cli.exe")),
            version: Some((10, 0)),
        };
        (dir, m)
    }

    #[test]
    fn follows_nested_tables_and_project_libraries() {
        let (dir, m) = setup("tables");
        let cfg = dir.join("roaming/kicad/10.0");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("sym-lib-table"),
            r#"(sym_lib_table (version 7) (lib (name "KiCad") (type "Table") (uri "${KICAD10_TEMPLATE_DIR}/sym-lib-table") (options "") (descr "")))"#,
        )
        .unwrap();
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("mine.kicad_sym"), LIB).unwrap();
        std::fs::write(
            proj.join("sym-lib-table"),
            r#"(sym_lib_table (lib (name "mine")(type "KiCad")(uri "${KIPRJMOD}/mine.kicad_sym")(options "")(descr "")))"#,
        )
        .unwrap();
        let libs = libraries(&m, Some(&proj));
        let names: Vec<&str> = libs.list.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["mine", "Power_IC"]);
        assert_eq!(libs.missing, ["Gone"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uses_stock_libraries_without_settings_and_searches_variants() {
        let (dir, m) = setup("stock");
        let libs = libraries(&m, None);
        let r = search(&libs, "ldo reg-3.3", 10);
        assert_eq!(r["total"], 1);
        assert_eq!(r["symbols"][0]["lib_id"], "Power_IC:Reg-3.3");
        assert_eq!(r["symbols"][0]["description"], "Linear regulator");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn variants_take_drawings_from_their_parent() {
        let (dir, m) = setup("flat");
        let libs = libraries(&m, None);
        let s = load(&libs, "Power_IC:Reg-3.3").unwrap();
        assert_eq!(s.node.arg(0), Some("Power_IC:Reg-3.3"));
        assert!(s.node.child("extends").is_none());
        assert_eq!(s.property("Value"), "Reg-3.3");
        assert_eq!(s.property("Footprint"), "Package:SOT");
        assert_eq!(s.property("ki_keywords"), "ldo power");
        let subs: Vec<_> = s.node.children("symbol").filter_map(|c| c.arg(0)).collect();
        assert_eq!(subs, ["Reg-3.3_0_1", "Reg-3.3_1_1"]);
        assert_eq!(s.symbol.pins.len(), 3);
        assert_eq!(describe(&s)["units"][0]["pins"]["rows"][1][3], "bottom");
        assert!(load(&libs, "Power_IC:reg").unwrap_err().contains("Reg"));
        assert!(load(&libs, "Nope:R")
            .unwrap_err()
            .contains("search_symbols"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
