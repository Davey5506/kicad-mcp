//! Searches KiCad's footprint libraries, shows a footprint, and copies one
//! into the project's own library with other holes or pad sizes. Works on the
//! library files; the board is not touched.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::{json, Value};

use crate::board::{courtyard, BBox};
use crate::edit::{f, s};
use crate::rules::Rules;
use crate::schfile::write;
use crate::sexpr::{self, item_spans, quote, Node};
use crate::shape::drawn;
use crate::symlib::{find, stamp, Entries, Found, Libraries, Library};
use crate::table::{num, table};

/// The description and tags stand at the top of a footprint file.
const HEAD_BYTES: u64 = 4096;
/// Sizes this close are the same, in mm.
const SAME_MM: f64 = 0.0005;
/// Characters KiCad or Windows refuse in a footprint's name.
const BAD_IN_NAME: &str = "%$<>\t\n\r\"\\/:|?*";

type Cached = (Option<SystemTime>, Arc<Entries>);

fn files(lib: &Library) -> Vec<PathBuf> {
    std::fs::read_dir(&lib.path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "kicad_mod"))
        .collect()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The text of `(head "text")` near the top of a file.
fn field(text: &str, head: &str) -> String {
    let Some(at) = text.find(&format!("({head} ")) else {
        return String::new();
    };
    item_spans(text, at)
        .ok()
        .and_then(|items| sexpr::parse(&text[items.get(1)?.clone()]).ok())
        .and_then(|n| n.as_atom().map(String::from))
        .unwrap_or_default()
}

fn found(path: &Path) -> Option<Found> {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    let text = String::from_utf8_lossy(&head);
    Some(Found {
        name: stem(path),
        description: field(&text, "descr"),
        keywords: field(&text, "tags"),
        power: false,
    })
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
    let e = Arc::new(Entries(
        files(lib).iter().filter_map(|p| found(p)).collect(),
    ));
    cache
        .lock()
        .ok()?
        .insert(lib.path.clone(), (now, e.clone()));
    Some(e)
}

/// Finds footprints whose name, tags, description or library hold every word.
pub fn search(libs: &Libraries, query: &str, limit: usize) -> Value {
    let (total, hits) = find(libs, query, limit, entries);
    let rows = hits
        .iter()
        .map(|(lib, f)| vec![json!(format!("{lib}:{}", f.name)), json!(f.description)])
        .collect();
    let mut out = table(&["footprint", "description"], rows, limit);
    out["total"] = json!(total);
    if libs.list.is_empty() {
        out["problem"] = json!("No KiCad footprint libraries were found on this computer.");
    }
    out
}

/// The file of `Library:Footprint`.
pub fn locate(libs: &Libraries, id: &str) -> Result<PathBuf, String> {
    let (lib_name, name) = id.split_once(':').ok_or_else(|| {
        format!("{id:?} is not a footprint id. Use Library:Footprint, such as Resistor_SMD:R_0603_1608Metric.")
    })?;
    let lib = libs
        .list
        .iter()
        .find(|l| l.name == lib_name)
        .ok_or_else(|| {
            if libs.list.is_empty() {
                "No KiCad footprint libraries were found on this computer.".to_string()
            } else if libs.missing.iter().any(|m| m == lib_name) {
                format!("The files of footprint library {lib_name} were not found.")
            } else {
                format!(
                    "There is no footprint library {lib_name}. Use search_footprints to find one."
                )
            }
        })?;
    let all = files(lib);
    // Compared by name, not by asking for the file: Windows ignores case there and KiCad does not.
    if let Some(p) = all.iter().find(|p| stem(p) == name) {
        return Ok(p.clone());
    }
    let low = name.to_lowercase();
    let mut near: Vec<String> = all
        .iter()
        .map(|p| stem(p))
        .filter(|n| {
            let n = n.to_lowercase();
            n.contains(&low) || low.contains(&n)
        })
        .collect();
    near.sort_by_key(|n| (n.len().abs_diff(name.len()), n.clone()));
    near.truncate(5);
    Err(format!(
        "Library {lib_name} has no footprint {name}. {}",
        if near.is_empty() {
            "Use search_footprints to find one.".to_string()
        } else {
            format!("Close names: {}.", near.join(", "))
        }
    ))
}

fn load(path: &Path) -> Result<(String, Node), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let node =
        sexpr::parse(&text).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if !node.is("footprint") && !node.is("module") {
        return Err(format!("{} is not a footprint file.", path.display()));
    }
    Ok((text, node))
}

#[derive(Debug, Clone, Default)]
struct Pad {
    name: String,
    kind: String,
    shape: String,
    at: (f64, f64, f64),
    size: (f64, f64),
    /// Width and height of the hole; the same for a round one.
    hole: Option<(f64, f64)>,
    /// How far the copper is moved off the hole.
    offset: (f64, f64),
    layers: Vec<String>,
    /// Copper that differs per layer or is drawn as a free shape.
    special: bool,
}

impl Pad {
    fn read(n: &Node) -> Pad {
        let pair = |c: Option<&Node>| {
            c.and_then(|c| Some((c.arg_f64(0)?, c.arg_f64(1)?)))
                .unwrap_or_default()
        };
        let shape = n.arg(2).unwrap_or("").to_string();
        Pad {
            name: n.arg(0).unwrap_or("").to_string(),
            kind: n.arg(1).unwrap_or("").to_string(),
            special: shape == "custom" || n.child("padstack").is_some(),
            shape,
            at: n.at().unwrap_or_default(),
            size: pair(n.child("size")),
            offset: pair(n.child("drill").and_then(|d| d.child("offset"))),
            hole: n.child("drill").and_then(|d| {
                if d.arg(0) == Some("oval") {
                    let w = d.arg_f64(1)?;
                    Some((w, d.arg_f64(2).unwrap_or(w)))
                } else {
                    d.arg_f64(0).map(|v| (v, v))
                }
            }),
            layers: n
                .child("layers")
                .map(|l| {
                    let atoms = l.as_list().iter().skip(1).filter_map(Node::as_atom);
                    atoms.map(String::from).collect()
                })
                .unwrap_or_default(),
        }
    }

    /// The narrowest copper beside the hole, below zero where the hole cuts the edge.
    fn ring(&self) -> Option<f64> {
        let h = self.hole?;
        let x = (self.size.0 - h.0) / 2.0 - self.offset.0.abs();
        let y = (self.size.1 - h.1) / 2.0 - self.offset.1.abs();
        Some(x.min(y))
    }

    fn row(&self) -> Vec<Value> {
        vec![
            json!(self.name),
            json!(self.kind),
            json!(self.shape),
            num(self.at.0),
            num(self.at.1),
            num(self.at.2),
            num(self.size.0),
            num(self.size.1),
            match self.hole {
                Some((a, b)) if a == b => num(a),
                Some((a, b)) => json!([num(a), num(b)]),
                None => Value::Null,
            },
            json!(self.layers.join(" ")),
        ]
    }
}

const PAD_COLUMNS: [&str; 10] = [
    "pad",
    "type",
    "shape",
    "x_mm",
    "y_mm",
    "rotation_deg",
    "width_mm",
    "height_mm",
    "hole_mm",
    "layers",
];

/// Whether another pad with the same number surrounds a pad's hole with copper,
/// as the exposed pad of a chip does with its thermal vias.
fn covered(pad: &Pad, all: &[Pad]) -> bool {
    all.iter().any(|b| {
        let (sin, cos) = b.at.2.to_radians().sin_cos();
        let (dx, dy) = (pad.at.0 - b.at.0, pad.at.1 - b.at.1);
        let (x, y) = (cos * dx - sin * dy, sin * dx + cos * dy);
        b.hole.is_none()
            && b.name == pad.name
            && b.layers.iter().any(|l| l.ends_with(".Cu"))
            && x.abs() + pad.size.0 / 2.0 <= b.size.0 / 2.0 + SAME_MM
            && y.abs() + pad.size.1 / 2.0 <= b.size.1 / 2.0 + SAME_MM
    })
}

fn pads(node: &Node) -> Vec<Pad> {
    node.children("pad").map(Pad::read).collect()
}

/// What the project's rules say about a footprint's holes.
fn hole_notes(pads: &[Pad], rules: &Rules) -> Vec<String> {
    let mut notes = rules.problems.clone();
    if pads.iter().all(|p| p.hole.is_none()) {
        return Vec::new();
    }
    if rules.has_custom(&["hole_size", "hole_to_hole", "annular_width"]) {
        notes.push("The project has custom rules for holes, which are not checked here.".into());
    }
    if let Some(min) = rules.minimum("min_via_annular_width") {
        let thin = |p: &&Pad| {
            p.kind == "thru_hole"
                && !p.special
                && p.ring().is_some_and(|r| r < min - SAME_MM)
                && !covered(p, pads)
        };
        let thin = pads.iter().filter(thin).count();
        if thin > 0 {
            notes.push(format!(
                "{thin} holes have a copper ring narrower than the project's {} mm minimum.",
                num(min)
            ));
        }
    }
    if let Some(min) = rules.minimum("min_through_hole_diameter") {
        let small = pads.iter().filter_map(|p| p.hole);
        let small = small.filter(|h| h.0.min(h.1) < min - SAME_MM).count();
        if small > 0 {
            notes.push(format!(
                "{small} holes are smaller than the project's {} mm minimum.",
                num(min)
            ));
        }
    }
    if let Some(min) = rules.minimum("min_hole_to_hole") {
        // Round holes only: a slot's distance depends on how it is turned.
        let round: Vec<&Pad> = pads
            .iter()
            .filter(|p| p.hole.is_some_and(|h| h.0 == h.1))
            .collect();
        let r = |p: &Pad| p.hole.map_or(0.0, |h| h.0 / 2.0);
        let close = (0..round.len()).any(|i| {
            round[i + 1..].iter().any(|b| {
                let a = round[i];
                let d = (a.at.0 - b.at.0).hypot(a.at.1 - b.at.1);
                d > SAME_MM && d - r(a) - r(b) < min - SAME_MM
            })
        });
        if close {
            notes.push(format!(
                "Some holes are closer together than the project's {} mm minimum.",
                num(min)
            ));
        }
    }
    notes
}

pub fn describe(libs: &Libraries, rules: &Rules, id: &str, limit: usize) -> Result<Value, String> {
    let path = locate(libs, id)?;
    let (_, node) = load(&path)?;
    let pads = pads(&node);
    let mut holes: BTreeMap<String, usize> = BTreeMap::new();
    for (a, b) in pads.iter().filter_map(|p| p.hole) {
        let size = if a == b {
            num(a).to_string()
        } else {
            format!("{} x {}", num(a), num(b))
        };
        *holes.entry(size).or_default() += 1;
    }
    let size = courtyard(&node).map(|c| json!([num(c.width()), num(c.height())]));
    Ok(json!({
        "footprint": id,
        "description": node.value("descr").unwrap_or(""),
        "courtyard_mm": size,
        "holes_mm": holes,
        "pads": table(&PAD_COLUMNS, pads.iter().map(Pad::row).collect(), limit),
        "notes": hole_notes(&pads, rules),
        "file": path.display().to_string(),
    }))
}

/// Whether a change is meant for a pad.
fn picks(change: &Value, pad: &Pad) -> bool {
    let named = change["pads"].as_array().is_none_or(|names| {
        names.is_empty() || names.iter().any(|n| n.as_str() == Some(pad.name.as_str()))
    });
    let hole = f(change, "hole_mm").is_none_or(|h| {
        pad.hole
            .is_some_and(|p| p.0 == p.1 && (p.0 - h).abs() < SAME_MM)
    });
    named && hole
}

/// Where the value of a pad's `(head value ...)` stands in the text.
fn value_span(text: &str, items: &[Range<usize>], head: &str, i: usize) -> Option<Range<usize>> {
    items
        .iter()
        .filter(|r| text[(*r).clone()].starts_with('('))
        .find_map(|r| {
            let inner = item_spans(text, r.start).ok()?;
            (&text[inner.first()?.clone()] == head).then(|| inner.get(i).cloned())?
        })
}

/// The footprint's text under a new name and with the changes made.
/// The part of a line inside a box, or None when all of it is outside.
fn cut(a: (f64, f64), b: (f64, f64), area: &BBox) -> Option<((f64, f64), (f64, f64))> {
    let d = (b.0 - a.0, b.1 - a.1);
    let (mut from, mut to) = (0.0f64, 1.0f64);
    for (start, step, low, high) in [
        (a.0, d.0, area.min_x, area.max_x),
        (a.1, d.1, area.min_y, area.max_y),
    ] {
        if step == 0.0 {
            if start < low || start > high {
                return None;
            }
            continue;
        }
        let (t, u) = ((low - start) / step, (high - start) / step);
        from = from.max(t.min(u));
        to = to.min(t.max(u));
    }
    let at = |t: f64| match t {
        0.0 => a,
        1.0 => b,
        t => (a.0 + t * d.0, a.1 + t * d.1),
    };
    (from < to).then(|| (at(from), at(to)))
}

/// Edits that keep the silkscreen drawings inside a box, and how many they change.
fn trim(text: &str, items: &[Range<usize>], area: &BBox) -> Result<(Edits, usize), String> {
    let mut edits = Vec::new();
    let mut count = 0;
    for span in items {
        let node = sexpr::parse(&text[span.clone()]).ok();
        let Some(node) = node.filter(|n| {
            n.head()
                .is_some_and(|h| h.starts_with("fp_") && h != "fp_text")
                && n.value("layer").is_some_and(|l| l.ends_with(".SilkS"))
        }) else {
            continue;
        };
        let Some(shape) = drawn(&node, (0.0, 0.0), 0.0) else {
            return Err(
                "A silkscreen drawing could not be read. Use KiCad's footprint editor.".into(),
            );
        };
        // The ink reaches past the drawn line.
        let whole = area;
        let within = |slack: f64| BBox {
            min_x: area.min_x + shape.grow - slack,
            min_y: area.min_y + shape.grow - slack,
            max_x: area.max_x - shape.grow + slack,
            max_y: area.max_y - shape.grow + slack,
        };
        let (exact, area) = (within(0.0), within(SAME_MM));
        if shape.points.iter().all(|p| area.contains(p.0, p.1)) {
            continue;
        }
        count += 1;
        let p = &shape.points;
        let sides = p.windows(2).map(|w| (w[0], w[1]));
        let closing = shape.closed.then(|| (p[p.len() - 1], p[0]));
        let mut sides = sides.chain(closing);
        // A filled circle is a point that has grown.
        let dot = p.len() == 1 && shape.distance_to_box(whole) < 0.0;
        let kept = match node.is("fp_line") {
            true => cut(p[0], p[1], &exact).or_else(|| cut(p[0], p[1], &area)),
            false if dot || sides.any(|(a, b)| cut(a, b, &area).is_some()) => {
                return Err("A silkscreen arc, circle or area crosses silk_inside_mm, and only lines can be cut. Use KiCad's footprint editor.".into())
            }
            false => None,
        };
        let Some((a, b)) = kept else {
            let start = text[..span.start].trim_end().len();
            edits.push((start..span.end, String::new()));
            continue;
        };
        let parts = item_spans(text, span.start).map_err(|e| e.to_string())?;
        for (head, i, v) in [
            ("start", 1, a.0),
            ("start", 2, a.1),
            ("end", 1, b.0),
            ("end", 2, b.1),
        ] {
            let at =
                value_span(text, &parts, head, i).ok_or("A silkscreen line could not be read.")?;
            let v = (v * 1e6).round() / 1e6;
            edits.push((at, format!("{v}")));
        }
    }
    Ok((edits, count))
}

type Edits = Vec<(Range<usize>, String)>;

fn change(
    text: &str,
    name: &str,
    changes: &[Value],
    silk: Option<&BBox>,
) -> Result<(String, Vec<String>), String> {
    let bad = |e: sexpr::ParseError| e.to_string();
    let open = text.find('(').ok_or("The footprint file is empty.")?;
    let items = item_spans(text, open).map_err(bad)?;
    let mut edits = vec![(
        items
            .get(1)
            .cloned()
            .ok_or("The footprint file is broken.")?,
        quote(name),
    )];
    let mut counts = vec![0usize; changes.len()];
    for span in items
        .iter()
        .filter(|r| text[(*r).clone()].starts_with("(pad"))
    {
        let node = sexpr::parse(&text[span.clone()]).map_err(bad)?;
        if !node.is("pad") {
            continue;
        }
        let old = Pad::read(&node);
        let mut pad = old.clone();
        let parts = item_spans(text, span.start).map_err(bad)?;
        for (c, count) in changes.iter().zip(&mut counts) {
            // A new hole is for pads that have one: the size given with it must not
            // reach a surface pad with the same number.
            if !picks(c, &old) || (f(c, "new_hole_mm").is_some() && old.hole.is_none()) {
                continue;
            }
            let mut hit = false;
            if let (Some(d), Some(h)) = (f(c, "new_hole_mm"), old.hole) {
                if h.0 != h.1 {
                    return Err(format!(
                        "Pad {} has a slot, which cannot be changed here. Name the other pads, or change it in KiCad's footprint editor.",
                        old.name
                    ));
                }
                if old.special && old.kind == "thru_hole" && d > h.0 + SAME_MM {
                    return Err(format!(
                        "Pad {} has a free shape or a different shape per layer, so a larger hole cannot be checked against its copper. Use KiCad's footprint editor.",
                        old.name
                    ));
                }
                pad.hole = Some((d, d));
                // The size of a bare hole is the hole itself.
                if old.kind == "np_thru_hole" && !old.special && old.size == h {
                    pad.size = (d, d);
                }
                hit = true;
            }
            if let Some(size) = c["new_size_mm"].as_array() {
                if old.special {
                    return Err(format!(
                        "Pad {} has a free shape or a different shape per layer, so its size cannot be changed here. Use KiCad's footprint editor.",
                        old.name
                    ));
                }
                let side = |i: usize| size.get(i).and_then(Value::as_f64);
                let (w, h) = side(0)
                    .zip(side(1))
                    .ok_or("new_size_mm needs a width and a height.")?;
                if old.shape == "circle" && (w - h).abs() > SAME_MM {
                    return Err(format!("Pad {} is round, so give it one width.", old.name));
                }
                pad.size = (w, h);
                hit = true;
            }
            *count += usize::from(hit);
        }
        if let (Some(h), true) = (pad.hole, pad.kind == "thru_hole" && !pad.special) {
            let changed = pad.hole != old.hole || pad.size != old.size;
            if changed && pad.ring().is_some_and(|r| r <= 0.0) {
                return Err(format!(
                    "A {} mm hole leaves no copper on a side of pad {}, which is {} x {} mm. Give a larger new_size_mm too.",
                    num(h.0), pad.name, num(pad.size.0), num(pad.size.1)
                ));
            }
        }
        let mut put = |head: &str, i: usize, v: f64| -> Result<(), String> {
            let at = value_span(text, &parts, head, i)
                .ok_or_else(|| format!("Pad {} could not be read.", old.name))?;
            edits.push((at, num(v).to_string()));
            Ok(())
        };
        if let (Some(h), true) = (pad.hole, pad.hole != old.hole) {
            put("drill", 1, h.0)?;
        }
        if pad.size != old.size {
            put("size", 1, pad.size.0)?;
            put("size", 2, pad.size.1)?;
        }
    }
    let mut done = Vec::new();
    for (c, n) in changes.iter().zip(counts) {
        if n == 0 {
            return Err(format!(
                "No pad fits the change {c}. Use get_footprint to see the pads and holes."
            ));
        }
        done.push(format!("{n} pads: {}", label(c)));
    }
    if let Some(area) = silk {
        let (more, n) = trim(text, &items, area)?;
        if n == 0 {
            return Err("All silkscreen drawings are inside silk_inside_mm already.".into());
        }
        edits.extend(more);
        done.push(format!("{n} silkscreen drawings cut or removed"));
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len() + 64);
    let mut from = 0;
    for (r, new) in edits {
        out.push_str(&text[from..r.start]);
        out.push_str(&new);
        from = r.end;
    }
    out.push_str(&text[from..]);
    Ok((out, done))
}

fn label(c: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(d) = f(c, "new_hole_mm") {
        parts.push(format!("hole {} mm", num(d)));
    }
    if let Some(s) = c["new_size_mm"].as_array() {
        let s: Vec<String> = s.iter().map(Value::to_string).collect();
        parts.push(format!("size {} mm", s.join(" x ")));
    }
    parts.join(", ")
}

/// The project's own library: where it is, and the new library table when it is not listed yet.
struct Own {
    dir: PathBuf,
    table: Option<(PathBuf, String)>,
}

fn own_library(libs: &Libraries, project: &Path, name: &str) -> Result<Own, String> {
    let table = project.join("fp-lib-table");
    let text = if table.is_file() {
        std::fs::read_to_string(&table)
            .map_err(|e| format!("Could not read {}: {e}", table.display()))?
    } else {
        "(fp_lib_table\n\t(version 7)\n)\n".to_string()
    };
    let node =
        sexpr::parse(&text).map_err(|e| format!("Could not read {}: {e}", table.display()))?;
    let row = node.children("lib").find(|l| l.value("name") == Some(name));
    if let Some(row) = row {
        if row.child("disabled").is_some() {
            return Err(format!(
                "Library {name} is switched off in the project's library table. Give another library name."
            ));
        }
        let uri = row.value("uri").unwrap_or("");
        let path = match uri.strip_prefix("${KIPRJMOD}") {
            Some(rest) => project.join(rest.trim_start_matches(['/', '\\'])),
            None => PathBuf::from(uri),
        };
        let inside = path.starts_with(project)
            && !path.components().any(|c| c == Component::ParentDir)
            && path.extension().is_some_and(|e| e == "pretty");
        if !inside {
            return Err(format!(
                "Library {name} is not a folder of this project ({}). Give another library name.",
                path.display()
            ));
        }
        return Ok(Own {
            dir: path,
            table: None,
        });
    }
    // The project's table comes first, so the new library would hide the other one.
    if libs.list.iter().any(|l| l.name == name) || libs.missing.iter().any(|m| m == name) {
        return Err(format!(
            "KiCad already has a library {name} outside this project. Give another library name."
        ));
    }
    let dir = project.join(format!("{name}.pretty"));
    let open = text.find('(').ok_or("The library table is empty.")?;
    let last = item_spans(&text, open)
        .map_err(|e| e.to_string())?
        .last()
        .map(|r| r.end)
        .ok_or("The library table is empty.")?;
    let row = format!(
        "\n\t(lib (name {})(type \"KiCad\")(uri {})(options \"\")(descr \"Project footprints\"))",
        quote(name),
        quote(&format!("${{KIPRJMOD}}/{name}.pretty"))
    );
    let mut new = text;
    new.insert_str(last, &row);
    Ok(Own {
        dir,
        table: Some((table, new)),
    })
}

fn check_name(what: &str, name: &str) -> Result<(), String> {
    let ends = |c: char| c == ' ' || c == '.';
    if name.is_empty()
        || name.contains(|c: char| BAD_IN_NAME.contains(c) || c.is_control())
        || name.starts_with(ends)
        || name.ends_with(ends)
    {
        return Err(format!("{name:?} cannot be used as a {what} name."));
    }
    Ok(())
}

/// Copies a footprint into the project's library. `library` is its default name.
pub fn copy(
    libs: &Libraries,
    rules: &Rules,
    project: &Path,
    library: &str,
    request: &Value,
    dry_run: bool,
) -> Result<Value, String> {
    let source = s(request, "source").ok_or("Name the footprint to copy.")?;
    let library = s(request, "library").unwrap_or(library);
    let changes = request["changes"].as_array().cloned().unwrap_or_default();
    for c in &changes {
        if f(c, "new_hole_mm").is_none() && c["new_size_mm"].is_null() {
            return Err("Every change needs a new_hole_mm or a new_size_mm.".into());
        }
        let sizes = c["new_size_mm"].as_array().into_iter().flatten();
        let mut given = sizes.filter_map(Value::as_f64).chain(f(c, "new_hole_mm"));
        if given.any(|v| !(0.01..=100.0).contains(&v)) {
            return Err("Holes and pads must be between 0.01 and 100 mm.".into());
        }
    }
    let from = locate(libs, source)?;
    let name = match s(request, "name") {
        Some(n) => n.to_string(),
        None => stem(&from),
    };
    check_name("footprint", &name)?;
    check_name("library", library)?;
    let own = own_library(libs, project, library)?;
    let to = own.dir.join(format!("{name}.kicad_mod"));
    if to.exists() {
        return Err(format!(
            "{library} already has a footprint {name}. Give the copy another name."
        ));
    }
    let (text, _) = load(&from)?;
    let silk = match request["silk_inside_mm"].as_array() {
        None => None,
        Some(v) => match v.iter().filter_map(Value::as_f64).collect::<Vec<_>>()[..] {
            [x1, y1, x2, y2] if x1 != x2 && y1 != y2 => Some(BBox {
                min_x: x1.min(x2),
                min_y: y1.min(y2),
                max_x: x1.max(x2),
                max_y: y1.max(y2),
            }),
            _ => return Err("silk_inside_mm needs two different corners: x1, y1, x2, y2.".into()),
        },
    };
    let (new, done) = change(&text, &name, &changes, silk.as_ref())?;
    let node = sexpr::parse(&new).map_err(|e| e.to_string())?;
    let id = format!("{library}:{name}");
    if !dry_run {
        std::fs::create_dir_all(&own.dir)
            .map_err(|e| format!("Could not create {}: {e}", own.dir.display()))?;
        // The table first: if it cannot be written, the same call works later.
        if let Some((path, text)) = &own.table {
            write(path, text)?;
        }
        write(&to, &new)?;
    }
    let mut next = Vec::new();
    if own.table.is_some() {
        next.push(format!("If the project is open in KiCad, the user has to close and reopen it: KiCad does not see the new library {library} before that."));
    }
    next.push(format!("To use it, set the part's footprint to {id} with edit_schematic, then update_board_from_schematic."));
    Ok(json!({
        "footprint": id,
        "applied": !dry_run,
        "changed": done,
        "notes": hole_notes(&pads(&node), rules),
        "file": to.display().to_string(),
        "next": next.join(" "),
    }))
}

/// Footprints a schematic edit names that the libraries do not have.
pub fn unknown(libs: &Libraries, request: &Value) -> Vec<String> {
    let mut seen: Vec<&str> = ["add", "update"]
        .iter()
        .filter_map(|k| request[*k].as_array())
        .flatten()
        .filter_map(|p| s(p, "footprint"))
        .filter(|id| !id.is_empty())
        .collect();
    seen.sort_unstable();
    seen.dedup();
    if libs.list.is_empty() {
        return Vec::new();
    }
    seen.into_iter()
        .filter_map(|id| locate(libs, id).err())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODULE: &str = r#"(footprint "MOD"
	(version 20260206)
	(layer "F.Cu")
	(descr "A \"test\" module")
	(tags "esp radio")
	(property "Reference" "REF**")
	(fp_rect (start -3 -2) (end 3 2) (layer "F.CrtYd"))
	(pad "1" smd rect (at -2 0) (size 1 0.5) (layers "F.Cu" "F.Mask"))
	(pad "9" thru_hole circle (at 0 0) (size 0.6 0.6) (drill 0.2) (layers "*.Cu"))
	(pad "9" thru_hole circle (at 0.5 0) (size 0.6 0.6)
		(drill 0.2 (offset 0.1 0)) (layers "*.Cu"))
	(pad "S" thru_hole oval (at 2 0) (size 1 2) (drill oval 0.6 1.5) (layers "*.Cu"))
	(pad "C" smd custom (at 1 0) (size 0.1 0.1) (layers "F.Cu"))
)
"#;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup(name: &str) -> (Temp, Libraries, PathBuf) {
        let d = std::env::temp_dir().join(format!("kicad-footlib-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (stock, project) = (d.join("RF.pretty"), d.join("board"));
        std::fs::create_dir_all(&stock).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(stock.join("MOD.kicad_mod"), MODULE).unwrap();
        let libs = Libraries {
            list: vec![Library {
                name: "RF".into(),
                path: stock,
            }],
            missing: vec![],
        };
        (Temp(d), libs, project)
    }

    #[test]
    fn finds_and_describes() {
        let (_t, libs, _) = setup("find");
        let v = search(&libs, "radio mod", 5);
        assert_eq!(v["rows"], json!([["RF:MOD", "A \"test\" module"]]));
        assert_eq!(search(&libs, "usb", 5)["total"], 0);
        let d = describe(&libs, &Rules::default(), "RF:MOD", 50).unwrap();
        assert_eq!(d["holes_mm"], json!({"0.2": 2, "0.6 x 1.5": 1}));
        assert_eq!(d["courtyard_mm"], json!([6, 4]));
        assert_eq!(d["pads"]["total"], 5);
        let near = describe(&libs, &Rules::default(), "RF:mod", 5).unwrap_err();
        assert!(near.contains("Close names: MOD"), "{near}");
    }

    #[test]
    fn cuts_silkscreen_to_a_box() {
        let text = MODULE.replace(
            "\t(pad \"1\"",
            "\t(fp_line (start -2 -3) (end -2 1) (stroke (width 0.2)) (layer \"F.SilkS\") (uuid \"a\"))\n\t(fp_line (start -2 -3) (end 2 -3) (stroke (width 0.2)) (layer \"F.SilkS\") (uuid \"b\"))\n\t(fp_line (start -2 -3) (end 2 -3) (stroke (width 0.2)) (layer \"F.Fab\") (uuid \"c\"))\n\t(pad \"1\"",
        );
        let area = |y: f64| BBox {
            min_x: -5.0,
            min_y: y,
            max_x: 5.0,
            max_y: 5.0,
        };
        let (new, done) = change(&text, "N", &[], Some(&area(-1.0))).unwrap();
        assert_eq!(done, ["2 silkscreen drawings cut or removed"]);
        assert!(new.contains("(start -2 -0.9) (end -2 1)"), "{new}");
        assert!(!new.contains("\"b\"") && new.contains("\"c\""));
        assert!(change(&text, "N", &[], Some(&area(-4.0))).is_err());
        let round = text.replace(
            "\t(pad \"1\"",
            "\t(fp_circle (center 0 -1) (end 0.5 -1) (stroke (width 0.1)) (layer \"F.SilkS\"))\n\t(pad \"1\"",
        );
        // A filled dot at the edge, a line that just fits, an arc around the box and a curve.
        let with = |item: &str| {
            text.replace(
                "\t(pad \"1\"",
                &format!("\t({item} (layer \"F.SilkS\"))\n\t(pad \"1\""),
            )
        };
        let dot = with("fp_circle (center 0 -0.9) (end 0.3 -0.9) (width 0) (fill solid)");
        assert!(change(&dot, "N", &[], Some(&area(-1.0))).is_err());
        let fits = with("fp_line (start 0 -1.6) (end 1 -1.6) (width 0.12)");
        assert!(change(&fits, "N", &[], Some(&area(-1.66)))
            .unwrap()
            .0
            .contains("(start 0 -1.6) (end 1 -1.6)"));
        let around = with("fp_arc (start -5.5 4) (mid 0 -9) (end 5.5 4) (width 0.1)");
        assert!(!change(&around, "N", &[], Some(&area(-1.0)))
            .unwrap()
            .0
            .contains("fp_arc"));
        let old = with("fp_arc (start 0 0) (end 2 0) (angle -90) (width 0.12)");
        assert!(change(&old, "N", &[], Some(&area(-1.0))).is_err());
        let curve = with("fp_curve (pts (xy 0 0) (xy 1 -9) (xy 2 -9) (xy 3 0)) (width 0.1)");
        assert!(change(&curve, "N", &[], Some(&area(-1.0))).is_err());
        assert!(change(&round, "N", &[], Some(&area(-1.0)))
            .unwrap_err()
            .contains("only lines"));
    }

    #[test]
    fn copies_with_new_holes_and_lists_the_library() {
        let (_t, libs, project) = setup("copy");
        let r = json!({"source": "RF:MOD", "name": "MOD_0.3", "changes": [{"hole_mm": 0.2, "new_hole_mm": 0.3}]});
        let rules = Rules::default();
        let dry = copy(&libs, &rules, &project, "board", &r, true).unwrap();
        assert_eq!(dry["applied"], false);
        assert!(!project.join("board.pretty").exists() && !project.join("fp-lib-table").exists());
        let v = copy(&libs, &rules, &project, "board", &r, false).unwrap();
        assert_eq!(v["footprint"], "board:MOD_0.3");
        assert!(v["next"].as_str().unwrap().contains("reopen"));
        let file = project.join("board.pretty/MOD_0.3.kicad_mod");
        let new = std::fs::read_to_string(&file).unwrap();
        // Only the name and the two holes differ.
        let want = MODULE
            .replace("\"MOD\"", "\"MOD_0.3\"")
            .replace("(drill 0.2", "(drill 0.3");
        assert_eq!(new, want);
        let table = std::fs::read_to_string(project.join("fp-lib-table")).unwrap();
        let node = sexpr::parse(&table).unwrap();
        assert_eq!(
            node.child("lib").unwrap().value("uri"),
            Some("${KIPRJMOD}/board.pretty")
        );
        // A second one goes into the same library and leaves the table alone.
        assert!(copy(&libs, &rules, &project, "board", &r, false)
            .unwrap_err()
            .contains("already has"));
        let r = json!({"source": "RF:MOD"});
        let v = copy(&libs, &rules, &project, "board", &r, false).unwrap();
        assert!(!v["next"].as_str().unwrap().contains("reopen"));
        assert_eq!(
            std::fs::read_to_string(project.join("fp-lib-table")).unwrap(),
            table
        );
    }

    #[test]
    fn changes_pad_sizes_by_name() {
        let changes = [json!({"pads": ["9"], "new_hole_mm": 0.6, "new_size_mm": [1, 1]})];
        let (new, done) = change(MODULE, "X", &changes, None).unwrap();
        assert_eq!(done, ["2 pads: hole 0.6 mm, size 1 x 1 mm"]);
        let p = pads(&sexpr::parse(&new).unwrap());
        assert_eq!((p[1].size, p[1].hole), ((1.0, 1.0), Some((0.6, 0.6))));
        assert_eq!((p[0].size, p[3].size), ((1.0, 0.5), (1.0, 2.0)));
    }

    #[test]
    fn refuses_what_would_not_work() {
        for (c, why) in [
            (json!({"pads": ["9"], "new_hole_mm": 0.6}), "no copper"),
            (json!({"pads": ["S"], "new_hole_mm": 0.6}), "slot"),
            (json!({"pads": ["C"], "new_size_mm": [1, 1]}), "free shape"),
            (json!({"pads": ["9"], "new_size_mm": [1, 2]}), "round"),
            (json!({"pads": ["1"], "new_hole_mm": 0.3}), "No pad fits"),
            (json!({"hole_mm": 0.9, "new_hole_mm": 1}), "No pad fits"),
        ] {
            let e = change(MODULE, "X", std::slice::from_ref(&c), None).unwrap_err();
            assert!(e.contains(why), "{c}: {e}");
        }
        let (_t, libs, project) = setup("bad");
        for r in [
            json!({"source": "RF:MOD", "name": "../x"}),
            json!({"source": "RF:MOD", "name": ""}),
            json!({"source": "RF:NO"}),
            json!({"source": "RF:MOD", "library": "a/b"}),
            json!({"source": "RF:MOD", "changes": [{"pads": ["9"]}]}),
            json!({"source": "RF:MOD", "changes": [{"new_hole_mm": 0}]}),
        ] {
            assert!(
                copy(&libs, &Rules::default(), &project, "board", &r, false).is_err(),
                "{r}"
            );
        }
        assert_eq!(std::fs::read_dir(&project).unwrap().count(), 0);
    }

    #[test]
    fn a_listed_library_outside_the_project_is_left_alone() {
        let (t, mut libs, project) = setup("outside");
        let shared = t.0.join("shared.pretty");
        std::fs::create_dir_all(&shared).unwrap();
        let table = format!(
            "(fp_lib_table (lib (name \"shared\")(type \"KiCad\")(uri {})))",
            quote(&shared.display().to_string())
        );
        std::fs::write(project.join("fp-lib-table"), table).unwrap();
        libs.list.push(Library {
            name: "shared".into(),
            path: shared,
        });
        let r = json!({"source": "RF:MOD", "library": "shared"});
        let e = copy(&libs, &Rules::default(), &project, "board", &r, false).unwrap_err();
        assert!(e.contains("not a folder of this project"), "{e}");
    }

    #[test]
    fn names_footprints_that_do_not_exist() {
        let (_t, libs, _) = setup("unknown");
        let r = json!({"add": [{"footprint": "RF:MOD"}, {"footprint": "RF:NOPE"}],
                       "update": [{"footprint": ""}, {"footprint": "X:Y"}, {"value": "1"}]});
        assert_eq!(unknown(&libs, &r).len(), 2);
        assert!(unknown(&Libraries::default(), &r).is_empty());
    }
    fn rules_from(name: &str, pro: &str, dru: &str) -> (Temp, Rules) {
        let d = std::env::temp_dir().join(format!("kicad-footrules-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.kicad_pro"), pro).unwrap();
        std::fs::write(d.join("a.kicad_dru"), dru).unwrap();
        let r = Rules::load(Some(&d.join("a.kicad_pro")));
        (Temp(d), r)
    }

    #[test]
    fn notes_say_which_hole_rules_are_broken() {
        let p = |text: &str| pads(&sexpr::parse(text).unwrap());
        let via = |hole: f64| {
            p(&format!(
                r#"(footprint "X" (pad "9" thru_hole circle (at 0 0) (size 0.6 0.6) (drill {hole}) (layers "*.Cu")))"#
            ))
        };
        // KiCad's own minimums count when the project sets none.
        let (_t, none) = rules_from("none", "{}", "");
        assert!(hole_notes(&via(0.2), &none)[0].contains("0.3 mm minimum"));
        assert!(hole_notes(&via(0.3), &none).is_empty());
        assert!(hole_notes(&via(0.5), &none)[0].contains("ring narrower"));
        let mut off = via(0.3);
        assert!(hole_notes(&off, &none).is_empty());
        off[0].offset = (0.1, 0.0);
        assert!(hole_notes(&off, &none)[0].contains("ring narrower"));
        // An exposed pad around the hole is copper too.
        let mut covered = via(0.5);
        covered.extend(p(
            r#"(footprint "X" (pad "9" smd rect (at 0 0) (size 3 3) (layers "F.Cu")))"#,
        ));
        assert!(hole_notes(&covered, &none).is_empty());
        let dru = "(rule \"jlc\" (constraint hole_size (min 0.3mm)))";
        let (_t, custom) = rules_from("custom", "{}", dru);
        assert!(hole_notes(&via(0.3), &custom)[0].contains("custom rules"));
        let (_t, broken) = rules_from("broken", "{", "");
        assert!(hole_notes(&via(0.3), &broken)[0].contains("Could not read"));
    }

    #[test]
    fn a_new_hole_leaves_surface_pads_alone_and_bare_holes_bare() {
        let text = r#"(footprint "X"
            (pad "9" thru_hole circle (at 0 0) (size 0.5 0.5) (drill 0.2) (layers "*.Cu"))
            (pad "9" smd rect (at 0 0) (size 3 3) (layers "F.Cu"))
            (pad "" np_thru_hole circle (at 9 0) (size 3.2 3.2) (drill 3.2) (layers "*.Cu" "*.Mask"))
            (pad "P" thru_hole custom (at 5 0) (size 0.6 0.6) (drill 0.3) (layers "*.Cu")))"#;
        let both = json!({"pads": ["9"], "new_hole_mm": 0.3, "new_size_mm": [0.6, 0.6]});
        let (new, done) = change(text, "X", &[both], None).unwrap();
        let p = pads(&sexpr::parse(&new).unwrap());
        assert_eq!((p[0].size, p[1].size), ((0.6, 0.6), (3.0, 3.0)));
        assert!(done[0].starts_with("1 pads"));
        let (new, _) = change(
            text,
            "X",
            &[json!({"hole_mm": 3.2, "new_hole_mm": 2.7})],
            None,
        )
        .unwrap();
        let p = pads(&sexpr::parse(&new).unwrap());
        assert_eq!((p[2].size, p[2].hole), ((2.7, 2.7), Some((2.7, 2.7))));
        let e = change(text, "X", &[json!({"pads": ["P"], "new_hole_mm": 1})], None).unwrap_err();
        assert!(e.contains("free shape"), "{e}");
    }

    #[test]
    fn follows_the_project_table_and_never_hides_a_library() {
        let (_t, libs, project) = setup("table");
        let ask = |library: &str| {
            let r = json!({"source": "RF:MOD", "library": library});
            copy(&libs, &Rules::default(), &project, "board", &r, false)
        };
        assert!(ask("RF").unwrap_err().contains("already has a library RF"));
        let table = r#"(fp_lib_table
            (lib (name "deep")(type "KiCad")(uri "${KIPRJMOD}/lib/deep.pretty"))
            (lib (name "off")(type "KiCad")(uri "${KIPRJMOD}/off.pretty")(disabled))
            (lib (name "up")(type "KiCad")(uri "${KIPRJMOD}/../up.pretty")))"#;
        std::fs::write(project.join("fp-lib-table"), table).unwrap();
        ask("deep").unwrap();
        assert!(project.join("lib/deep.pretty/MOD.kicad_mod").is_file());
        assert!(ask("off").unwrap_err().contains("switched off"));
        assert!(ask("up")
            .unwrap_err()
            .contains("not a folder of this project"));
    }

    #[test]
    fn a_table_that_cannot_be_written_leaves_no_footprint() {
        let (_t, libs, project) = setup("locked");
        // A folder in the way of the temporary file makes the write fail.
        let block = project.join("fp-lib-table.mcp-tmp");
        std::fs::create_dir_all(&block).unwrap();
        let r = json!({"source": "RF:MOD"});
        let ask = || copy(&libs, &Rules::default(), &project, "board", &r, false);
        assert!(ask().is_err());
        std::fs::remove_dir(&block).unwrap();
        assert!(ask().is_ok());
    }
}
