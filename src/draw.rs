//! Changes one sheet of a schematic: adds, updates and removes symbols and
//! draws their connections. Works on the file's text and touches only what
//! the request names. Every result is read back through the netlist builder
//! and refused if any other pin ends up connected differently.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::blocks::{self, Kind};
use crate::netlist::{self, Netlist};
use crate::place::{captions, Net as PlaceNet, Placer, Spot, Want};
use crate::route::{Field, Port};
use crate::scene::{
    bounds, dir_angle, field_dir, note_rect, on_segment, power_name, shape_at, text_rect, Dir,
    Groups, Part, Pin, Rect, Scene, Tag, Turn, DOWN, GRID, LEFT, RIGHT, UP,
};
use crate::schematic::{self, iu_to_mm, to_iu, LabelKind, Pt, SheetFile};
use crate::sexpr::{self, item_spans, quote, Node};
use crate::source::{Files, SheetSource, SourceKind};
use crate::symlib::{self, Libraries, Loaded};

/// Longest wire, in grid steps and turns, drawn when the request leaves the style open.
/// A wire that would cross several others becomes labels, which read better.
const AUTO_REACH: u32 = 48;
const WIRE_REACH: u32 = 500;
/// How far a label or power symbol may sit from its pin.
const STUB_REACH: u32 = 60;
/// The longest such wire, in grid steps.
const STUB_LONG: i64 = 24;

pub struct Outcome {
    pub file: PathBuf,
    pub before: String,
    pub text: String,
    pub report: Value,
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn mm(iu: i64) -> String {
    let v = iu_to_mm(iu);
    format!("{v}")
}

fn at_text(p: Pt, angle: i32) -> String {
    format!("(at {} {} {})", mm(p.0), mm(p.1), angle)
}

fn st<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], |a| a)
}

/// Reads one sheet from memory and the others from disk.
struct Overlay<'a> {
    name: &'a str,
    text: &'a str,
}

impl SheetSource for Overlay<'_> {
    fn read(&self, dir: &Path, name: &str) -> Result<String, String> {
        if name == self.name {
            Ok(self.text.to_string())
        } else {
            Files.read(dir, name)
        }
    }
    fn used(&self) -> SourceKind {
        SourceKind::Files
    }
}

enum Do {
    Keep,
    Drop,
    Replace(String),
}

/// Goes through the top level items of a sheet, leaving the rest of the text alone.
fn rewrite(text: &str, mut f: impl FnMut(&str, &Node) -> Do) -> Result<String, String> {
    let open = text.find('(').ok_or("The schematic file is empty.")?;
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for span in item_spans(text, open).map_err(|e| e.to_string())? {
        let raw = &text[span.clone()];
        let done = match sexpr::parse(raw).map_err(|e| e.to_string())? {
            n @ Node::List(_) => f(raw, &n),
            Node::Atom(_) => Do::Keep,
        };
        match done {
            Do::Keep => {}
            Do::Drop => {
                out.push_str(text[from..span.start].trim_end());
                from = span.end;
            }
            Do::Replace(new) => {
                out.push_str(&text[from..span.start]);
                out.push_str(&new);
                from = span.end;
            }
        }
    }
    out.push_str(&text[from..]);
    Ok(out)
}

/// Adds items to the sheet and symbols to its library cache.
fn insert(text: &str, items: &[String], libs: &[String]) -> Result<String, String> {
    let open = text.find('(').ok_or("The schematic file is empty.")?;
    let spans = item_spans(text, open).map_err(|e| e.to_string())?;
    let head = |s: &std::ops::Range<usize>, name: &str| {
        text[s.clone()]
            .strip_prefix('(')
            .is_some_and(|t| t.trim_start().starts_with(name))
    };
    let mut out = text.to_string();
    // Work from the end so earlier positions stay valid.
    let tail = spans
        .iter()
        .find(|s| head(s, "sheet_instances") || head(s, "embedded_fonts"))
        .map_or_else(|| text.rfind(')').unwrap_or(text.len()), |s| s.start);
    if !items.is_empty() {
        out.insert_str(tail, &format!("{}\n\t", items.join("\n\t")));
    }
    if !libs.is_empty() {
        let block = libs.join("\n\t\t");
        match spans.iter().find(|s| head(s, "lib_symbols")) {
            Some(s) => out.insert_str(s.end - 1, &format!("\n\t\t{block}\n\t")),
            None => {
                let after = spans
                    .iter()
                    .rfind(|s| ["title_block", "paper", "uuid"].iter().any(|n| head(s, n)))
                    .map_or(tail, |s| s.end);
                out.insert_str(after, &format!("\n\t(lib_symbols\n\t\t{block}\n\t)"));
            }
        }
    }
    Ok(out)
}

/// Sets `(property "key" "value")` in a symbol's text, adding it when missing.
fn set_property(raw: &str, key: &str, value: &str, at: Pt) -> Result<String, String> {
    let mut last = None;
    for span in item_spans(raw, 0).map_err(|e| e.to_string())? {
        let item = &raw[span.clone()];
        let Ok(node) = sexpr::parse(item) else {
            continue;
        };
        if !node.is("property") {
            continue;
        }
        if node.arg(0) == Some(key) {
            let v = item_spans(item, 0).map_err(|e| e.to_string())?[2].clone();
            let mut out = raw.to_string();
            out.replace_range(span.start + v.start..span.start + v.end, &quote(value));
            return Ok(out);
        }
        last = Some(span.end);
    }
    let end = last.ok_or("The symbol has no fields.")?;
    let mut out = raw.to_string();
    out.insert_str(
        end,
        &format!("\n\t\t{}", property(key, value, at, 0, 0, true)),
    );
    Ok(out)
}

/// Replaces the first `(name ...)` child of a symbol's text, or adds it after `after`.
fn set_child(raw: &str, name: &str, new: Option<&str>, after: &str) -> Result<String, String> {
    let mut out = raw.to_string();
    let spans = item_spans(raw, 0).map_err(|e| e.to_string())?;
    let is =
        |s: &std::ops::Range<usize>, n: &str| sexpr::parse(&raw[s.clone()]).is_ok_and(|x| x.is(n));
    if let Some(s) = spans.iter().find(|s| is(s, name)) {
        out.replace_range(s.clone(), new.unwrap_or(""));
    } else if let (Some(new), Some(s)) = (new, spans.iter().find(|s| is(s, after))) {
        out.insert_str(s.end, &format!("\n\t\t{new}"));
    }
    Ok(out)
}

/// Sets the reference a symbol has on one placement of its sheet.
fn set_instance_reference(raw: &str, path: &str, reference: &str) -> Result<String, String> {
    fn walk(
        raw: &str,
        open: usize,
        path: &str,
        reference: &str,
    ) -> Option<(std::ops::Range<usize>, String)> {
        for s in item_spans(raw, open).ok()? {
            let item = &raw[s.clone()];
            if !item.starts_with('(') {
                continue;
            }
            let node = sexpr::parse(item).ok()?;
            if node.is("path") && node.arg(0) == Some(path) {
                for r in item_spans(raw, s.start).ok()? {
                    let inner = &raw[r.clone()];
                    if sexpr::parse(inner).is_ok_and(|n| n.is("reference")) {
                        return Some((r, format!("(reference {})", quote(reference))));
                    }
                }
            } else if node.is("instances") || node.is("project") {
                if let Some(found) = walk(raw, s.start, path, reference) {
                    return Some(found);
                }
            }
        }
        None
    }
    let mut out = raw.to_string();
    if let Some((span, new)) = walk(raw, 0, path, reference) {
        out.replace_range(span, &new);
    }
    Ok(out)
}

fn property(key: &str, value: &str, at: Pt, angle: i32, justify: i32, hide: bool) -> String {
    let justify = match justify {
        0 => "",
        1 => " (justify left)",
        _ => " (justify right)",
    };
    format!(
        "(property {} {} {} (effects (font (size 1.27 1.27)){justify}{}))",
        quote(key),
        quote(value),
        at_text(at, angle),
        if hide { " (hide yes)" } else { "" }
    )
}

/// Everything needed to write one symbol.
struct NewSymbol<'a> {
    lib: &'a Loaded,
    unit: u32,
    at: Pt,
    turn: Turn,
    value: String,
    footprint: Option<String>,
    fields: Vec<(String, String)>,
    dnp: bool,
    /// (sheet path, reference), the drawn instance first.
    references: Vec<(String, String)>,
}

fn power_captions(body: Rect, pin: Pt, value: &str) -> crate::place::Caption {
    let c = body.center();
    let gap = GRID * 3 / 4;
    let (at, justify) = match away(pin, c) {
        UP => ((c.0, body.t - gap), 0),
        DOWN => ((c.0, body.b + gap), 0),
        LEFT => ((body.l - gap / 2, c.1), -1),
        _ => ((body.r + gap / 2, c.1), 1),
    };
    let rect = match justify {
        0 => text_rect(at, value, RIGHT, true),
        1 => text_rect(at, value, RIGHT, false),
        _ => text_rect(at, value, LEFT, false),
    };
    crate::place::Caption { at, justify, rect }
}

/// The main direction from one point to another.
fn away(from: Pt, to: Pt) -> Dir {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    if dx.abs() > dy.abs() {
        if dx > 0 {
            RIGHT
        } else {
            LEFT
        }
    } else if dy > 0 {
        DOWN
    } else {
        UP
    }
}

impl NewSymbol<'_> {
    /// The symbol's text and the part it becomes in the scene.
    fn write(&self, project: &str) -> (String, Part) {
        let id = uuid();
        let lib = &self.lib.symbol;
        let (pins, body) = shape_at(lib, self.unit, 1, self.at, self.turn);
        let reference = self.references[0].1.clone();
        // Text is stored turned back so that it reads left to right on the sheet.
        let angle = if self.turn.sideways() { 90 } else { 0 };
        let flipped = field_dir(self.turn, angle).1;
        let stored = |j: i32| if flipped { -j } else { j };
        let (caps, show_reference) = if lib.power {
            let pin = pins.first().map_or(self.at, |p| p.at);
            let c = power_captions(body, pin, &self.value);
            ([c, c], false)
        } else {
            (captions(body, &pins, &reference, &self.value), true)
        };
        let mut s = format!(
            "(symbol\n\t\t(lib_id {})\n\t\t{}",
            quote(&self.lib.lib_id),
            at_text(self.at, self.turn.angle)
        );
        if self.turn.mirror_x || self.turn.mirror_y {
            let axis = if self.turn.mirror_x { "x" } else { "y" };
            s += &format!("\n\t\t(mirror {axis})");
        }
        let yes = |b: bool| if b { "yes" } else { "no" };
        let flag = |k: &str, default: bool| self.lib.node.value(k).map_or(default, |v| v == "yes");
        s += &format!(
            "\n\t\t(unit {})\n\t\t(exclude_from_sim {})\n\t\t(in_bom {})\n\t\t(on_board {})\n\t\t(dnp {})\n\t\t(uuid {})",
            self.unit,
            yes(flag("exclude_from_sim", false)),
            yes(flag("in_bom", true)),
            yes(flag("on_board", true)),
            yes(self.dnp),
            quote(&id)
        );
        let mut texts = Vec::new();
        if show_reference {
            texts.push(caps[0].rect);
        }
        texts.push(caps[1].rect);
        let mut put = |line: String| {
            s += "\n\t\t";
            s += &line;
        };
        put(property(
            "Reference",
            &reference,
            caps[0].at,
            angle,
            stored(caps[0].justify),
            !show_reference,
        ));
        put(property(
            "Value",
            &self.value,
            caps[1].at,
            angle,
            stored(caps[1].justify),
            false,
        ));
        let own = |k: &str| self.fields.iter().find(|f| f.0 == k).map(|f| f.1.as_str());
        put(property(
            "Footprint",
            self.footprint
                .as_deref()
                .unwrap_or(self.lib.property("Footprint")),
            self.at,
            0,
            0,
            true,
        ));
        let mut done: Vec<&str> = vec!["Reference", "Value", "Footprint"];
        for p in self.lib.node.children("property") {
            let (Some(k), Some(v)) = (p.arg(0), p.arg(1)) else {
                continue;
            };
            if done.contains(&k) || k.starts_with("ki_") {
                continue;
            }
            done.push(k);
            put(property(k, own(k).unwrap_or(v), self.at, 0, 0, true));
        }
        for (k, v) in &self.fields {
            if !done.contains(&k.as_str()) {
                put(property(k, v, self.at, 0, 0, true));
            }
        }
        for p in &pins {
            put(format!(
                "(pin {} (uuid {}))",
                quote(&p.number),
                quote(&uuid())
            ));
        }
        let paths: String = self
            .references
            .iter()
            .map(|(path, r)| {
                format!(
                    "\n\t\t\t\t(path {} (reference {}) (unit {}))",
                    quote(path),
                    quote(r),
                    self.unit
                )
            })
            .collect();
        put(format!(
            "(instances\n\t\t\t(project {}{paths}\n\t\t\t)\n\t\t)\n\t)",
            quote(project)
        ));
        let part = Part {
            uuid: id,
            reference,
            value: self.value.clone(),
            lib_id: self.lib.lib_id.clone(),
            cache_key: self.lib.lib_id.clone(),
            unit: self.unit,
            at: self.at,
            turn: self.turn,
            power: lib.power,
            names: power_name(lib, &self.value),
            pins,
            body,
            texts,
        };
        (s, part)
    }
}

/// How a net is drawn.
#[derive(Clone)]
enum Look {
    /// Wires where they are short, labels elsewhere.
    Auto,
    Wire,
    Label(LabelKind),
    Power(Box<Loaded>, Dir),
}

struct Connect {
    net: Option<String>,
    pins: Vec<String>,
    look: Look,
    flag: bool,
}

type PinId = (usize, usize);

struct Sheet<'a> {
    libs: &'a Libraries,
    root: &'a Path,
    name: String,
    text: String,
    file: SheetFile,
    /// uuid path of every placement of this sheet; the first one is drawn.
    paths: Vec<String>,
    project: String,
    /// References in use anywhere in the project.
    used: HashSet<String>,
    scene: Scene,
    items: Vec<String>,
    new_libs: BTreeMap<String, Loaded>,
    /// Pins of moved parts and everything they were connected to.
    keep: Vec<Vec<(String, String)>>,
    warnings: Vec<String>,
    /// The block each part was placed in by this edit, by reference and unit.
    blocks: HashMap<(String, u32), usize>,
    /// Room kept for power flags.
    flags: Option<Pt>,
    /// The request names the paper, so it stays.
    paper_asked: bool,
}

fn split_reference(r: &str) -> (&str, Option<u32>) {
    let digits = r.trim_end_matches(|c: char| c.is_ascii_digit());
    (digits, r[digits.len()..].parse().ok())
}

fn split_pin(spec: &str) -> Result<(&str, &str), String> {
    spec.split_once('.')
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .ok_or_else(|| {
            format!("{spec:?} is not a pin. Write it as part.pin, such as U1.3 or U1.VOUT.")
        })
}

/// The pins a number or a name means. A name may cover several pins.
fn match_pins(pins: &[Pin], want: &str) -> Vec<usize> {
    let by = |f: &dyn Fn(&Pin) -> bool| -> Vec<usize> {
        (0..pins.len()).filter(|&i| f(&pins[i])).collect()
    };
    let found = by(&|p| p.number == want);
    if !found.is_empty() {
        return found;
    }
    // KiCad writes an overbar as ~{RST}; accept the plain name too.
    let plain = |s: &str| s.replace("~{", "").replace('}', "").to_lowercase();
    let exact = by(&|p| p.name == want);
    if exact.is_empty() {
        by(&|p| !p.name.is_empty() && plain(&p.name) == plain(want))
    } else {
        exact
    }
}

impl<'a> Sheet<'a> {
    fn reread(&mut self) -> Result<(), String> {
        self.file = schematic::parse_sheet(&self.text).map_err(|e| e.to_string())?;
        self.scene = Scene::read(&self.file, &self.paths[0]);
        Ok(())
    }

    /// Writes the pending items into the text.
    fn flush(&mut self) -> Result<(), String> {
        let have = &self.file.lib_symbols;
        let libs: Vec<String> = self
            .new_libs
            .iter()
            .filter(|(k, _)| !have.contains_key(*k))
            .map(|(_, l)| l.text.clone())
            .collect();
        self.text = insert(&self.text, &std::mem::take(&mut self.items), &libs)?;
        self.reread()
    }

    /// A symbol from the sheet's own cache, or else from the libraries.
    fn symbol(&mut self, lib_id: &str) -> Result<Loaded, String> {
        if let Some(l) = self.new_libs.get(lib_id) {
            return Ok(l.clone());
        }
        let loaded = if self.file.lib_symbols.contains_key(lib_id) {
            let mut found = None;
            let open = self.text.find('(').unwrap_or(0);
            for s in item_spans(&self.text, open).map_err(|e| e.to_string())? {
                if !self.text[s.clone()].starts_with("(lib_symbols") {
                    continue;
                }
                for l in item_spans(&self.text, s.start).map_err(|e| e.to_string())? {
                    let raw = &self.text[l];
                    let wanted = raw.starts_with("(symbol")
                        && sexpr::parse(raw).is_ok_and(|n| n.arg(0) == Some(lib_id));
                    if wanted {
                        found = Some(Loaded::from_cache(lib_id, raw)?);
                    }
                }
            }
            found.ok_or_else(|| format!("Could not read {lib_id} from the sheet."))?
        } else {
            symlib::load(self.libs, lib_id)?
        };
        self.new_libs.insert(lib_id.into(), loaded.clone());
        Ok(loaded)
    }

    fn next_reference(&mut self, prefix: &str) -> String {
        let hidden = prefix.starts_with('#');
        let mut n = self
            .used
            .iter()
            .filter_map(|r| {
                let (p, n) = split_reference(r);
                (p == prefix).then_some(n?)
            })
            .max()
            .unwrap_or(0)
            + 1;
        loop {
            let r = if hidden {
                format!("{prefix}{n:02}")
            } else {
                format!("{prefix}{n}")
            };
            if self.used.insert(r.clone()) {
                return r;
            }
            n += 1;
        }
    }

    /// One reference per placement of the sheet, `first` for the drawn one.
    fn references(&mut self, first: String) -> Vec<(String, String)> {
        let prefix = split_reference(&first).0.to_string();
        let mut out = vec![(self.paths[0].clone(), first)];
        for p in self.paths.clone().into_iter().skip(1) {
            let r = self.next_reference(&prefix);
            out.push((p, r));
        }
        out
    }

    fn put_symbol(&mut self, s: &NewSymbol) -> usize {
        let (text, part) = s.write(&self.project);
        self.items.push(text);
        self.scene.parts.push(part);
        self.scene.parts.len() - 1
    }

    fn put_wire(&mut self, path: &[Pt]) {
        for w in path.windows(2) {
            self.items.push(wire_text(w[0], w[1]));
            self.scene.wires.push((w[0], w[1]));
        }
    }

    /// Finds the pins a request names on this sheet.
    fn pins(&self, spec: &str) -> Result<Vec<PinId>, String> {
        let (reference, want) = split_pin(spec)?;
        let parts: Vec<usize> = (0..self.scene.parts.len())
            .filter(|&i| {
                self.scene.parts[i]
                    .reference
                    .eq_ignore_ascii_case(reference)
            })
            .collect();
        if parts.is_empty() {
            return Err(
                if self.used.iter().any(|r| r.eq_ignore_ascii_case(reference)) {
                    format!("{reference} is on another sheet. Edit each sheet by itself and join them with a net of style \"global\".")
                } else {
                    format!("There is no part {reference} on this sheet.")
                },
            );
        }
        let mut out = Vec::new();
        for i in parts.iter().copied() {
            out.extend(
                match_pins(&self.scene.parts[i].pins, want)
                    .into_iter()
                    .map(|k| (i, k)),
            );
        }
        if out.is_empty() {
            let names: Vec<String> = parts
                .iter()
                .flat_map(|&i| &self.scene.parts[i].pins)
                .take(40)
                .map(|p| {
                    if p.name.is_empty() || p.name == "~" {
                        p.number.clone()
                    } else {
                        format!("{} ({})", p.number, p.name)
                    }
                })
                .collect();
            return Err(format!(
                "{reference} has no pin {want}. Its pins: {}.",
                names.join(", ")
            ));
        }
        Ok(out)
    }

    fn all_pins(&self, specs: &[String]) -> Result<Vec<PinId>, Vec<String>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for s in specs {
            match self.pins(s) {
                Ok(p) => out.extend(
                    p.into_iter()
                        .filter(|x| !out.contains(x))
                        .collect::<Vec<_>>(),
                ),
                Err(e) => errors.push(e),
            }
        }
        if errors.is_empty() {
            Ok(out)
        } else {
            Err(errors)
        }
    }

    fn pin(&self, (i, k): PinId) -> &Pin {
        &self.scene.parts[i].pins[k]
    }

    fn pin_text(&self, id: PinId) -> String {
        format!(
            "{}.{}",
            self.scene.parts[id.0].reference,
            self.pin(id).number
        )
    }

    /// Names that labels and power symbols give to a group.
    fn names(&self, by_name: &Groups, group: usize) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        // Labels added since the groups were made are not in them.
        let known = self.scene.labels.iter().take(by_name.label_count());
        for (i, l) in known.enumerate() {
            if by_name.label(i) == group {
                out.insert(l.text.clone());
            }
        }
        for (i, p) in self.scene.parts.iter().enumerate() {
            if let Some(n) = &p.names {
                if (0..p.pins.len()).any(|k| by_name.pin((i, k)) == group) {
                    out.insert(n.clone());
                }
            }
        }
        out
    }

    /// Where a wire for these groups may start or end.
    fn ports(&self, wires: &Groups, mine: &dyn Fn(usize) -> bool) -> Vec<Port> {
        let mut out = Vec::new();
        for (i, p) in self.scene.parts.iter().enumerate() {
            for (k, pin) in p.pins.iter().enumerate() {
                if mine(wires.pin((i, k))) {
                    let wired = self
                        .scene
                        .wires
                        .iter()
                        .any(|w| w.0 == pin.at || w.1 == pin.at);
                    out.push(Port {
                        at: pin.at,
                        out: (!wired).then_some(pin.out),
                    });
                }
            }
        }
        for (i, w) in self.scene.wires.iter().enumerate() {
            if !mine(wires.wire(i)) {
                continue;
            }
            let r = Rect::of(w.0, w.1);
            let steps = (r.width() + r.height()) / GRID;
            let d = ((w.1 .0 - w.0 .0).signum(), (w.1 .1 - w.0 .1).signum());
            if d.0 != 0 && d.1 != 0 {
                continue;
            }
            for s in 0..=steps {
                let at = (w.0 .0 + d.0 * s * GRID, w.0 .1 + d.1 * s * GRID);
                if !out.iter().any(|p| p.at == at) {
                    out.push(Port { at, out: None });
                }
            }
        }
        out
    }

    fn is_clear(&self, r: Rect) -> bool {
        let s = &self.scene;
        !(s.parts
            .iter()
            .any(|p| p.extent().hits(r) || p.texts.iter().any(|t| t.hits(r)))
            || s.wires
                .iter()
                .chain(&s.buses)
                .any(|w| Rect::of(w.0, w.1).grow(1_000).hits(r))
            || s.labels.iter().any(|l| l.rect().hits(r))
            || s.sheets.iter().any(|x| x.0.hits(r))
            || s.notes.iter().any(|n| n.hits(r)))
    }

    /// Boxes in front of pins that nothing is attached to yet.
    fn open_lanes(&self, skip: &[Pt]) -> Vec<Rect> {
        let s = &self.scene;
        let mut taken: HashSet<Pt> = s.wires.iter().flat_map(|w| [w.0, w.1]).collect();
        taken.extend(s.labels.iter().map(|l| l.at));
        taken.extend(s.no_connects.iter().copied());
        taken.extend(skip);
        let mut seen: HashMap<Pt, usize> = HashMap::new();
        for p in s.parts.iter().flat_map(|p| &p.pins) {
            *seen.entry(p.at).or_default() += 1;
        }
        s.parts
            .iter()
            .filter(|p| !p.power)
            .flat_map(|p| &p.pins)
            .filter(|p| !p.hidden && seen[&p.at] == 1 && !taken.contains(&p.at))
            .map(|p| {
                let far = (p.at.0 + p.out.0 * 3 * GRID, p.at.1 + p.out.1 * 3 * GRID);
                Rect::of(p.at, far).grow(GRID / 3)
            })
            .collect()
    }

    /// Finds a clear spot for something that hangs on a net, and the wire to it.
    /// `shapes` gives, per orientation, its direction, a penalty and its boxes
    /// for an anchor at the origin.
    fn hang(
        &self,
        from: &[Port],
        shapes: &[(Dir, u32, Vec<Rect>)],
        own: &dyn Fn(usize) -> bool,
        wires: &Groups,
        on_wire: bool,
    ) -> Option<(Vec<Pt>, usize)> {
        let field = Field::new(&self.scene, wires, own);
        let walk = field.walk(from, &[], STUB_REACH);
        let starts: HashMap<Pt, Option<Dir>> = from.iter().map(|p| (p.at, p.out)).collect();
        let lanes = self.open_lanes(&from.iter().map(|p| p.at).collect::<Vec<_>>());
        let along = |p: Pt, d: Dir, r: Rect| {
            let len = if d.0 != 0 { r.width() } else { r.height() };
            let end = (p.0 + d.0 * len, p.1 + d.1 * len);
            self.scene
                .wires
                .iter()
                .any(|w| on_segment(p, *w) && on_segment(end, *w))
        };
        let mut options = Vec::new();
        for (cost, p, arrives, state) in walk.reached() {
            let start = starts.get(&p);
            if !(field.is_free(p) || start.is_some() && field.may_end(p)) {
                continue;
            }
            for (i, (dir, penalty, boxes)) in shapes.iter().enumerate() {
                let mut c = cost + penalty;
                match (arrives, start) {
                    // The wire would run through the thing it leads to.
                    (Some(a), _) if (a.0 + dir.0, a.1 + dir.1) == (0, 0) => continue,
                    (None, Some(Some(out))) if out != dir => c += 6,
                    (None, Some(Some(_))) if on_wire => c += 4,
                    (None, Some(None)) if on_wire && !along(p, *dir, boxes[0]) => c += 4,
                    _ => {}
                }
                options.push((c, p, state, i));
            }
        }
        options.sort_unstable();
        let mut best: Option<(u32, usize, usize)> = None;
        for (c, p, state, i) in options {
            if best.is_some_and(|b| b.0 <= c) {
                break;
            }
            let boxes: Vec<Rect> = shapes[i].2.iter().map(|b| b.shift(p)).collect();
            // Leave a little air beside the text.
            let airy = |b: &Rect| Rect {
                l: b.l + (b.width() / 2).min(100) - GRID / 3,
                r: b.r - (b.width() / 2).min(100) + GRID / 3,
                ..*b
            };
            if !boxes.iter().all(|b| self.is_clear(*b)) {
                continue;
            }
            if shapes[i].0 .1 != 0 && !boxes.iter().skip(1).all(|b| self.is_clear(airy(b))) {
                continue;
            }
            let blocks = lanes
                .iter()
                .filter(|l| boxes.iter().any(|b| b.hits(**l)))
                .count() as u32;
            let path = walk.path_to(state);
            let steps = |w: &[Pt]| ((w[0].0 - w[1].0).abs() + (w[0].1 - w[1].1).abs()) / GRID;
            if path.windows(2).map(steps).sum::<i64>() > STUB_LONG {
                continue;
            }
            let c = c + blocks * 10;
            if best.is_none_or(|b| c < b.0) {
                best = Some((c, state, i));
            }
        }
        best.map(|(_, state, i)| (walk.path_to(state), i))
    }

    /// Attaches a label to the group of a pin.
    fn put_label(&mut self, pin: PinId, text: &str, kind: LabelKind) {
        let wires = Groups::new(&self.scene, false);
        let group = wires.pin(pin);
        let own = |g: usize| g == group;
        let from = self.ports(&wires, &own);
        let shapes: Vec<(Dir, u32, Vec<Rect>)> = [(RIGHT, 0), (LEFT, 0), (UP, 4), (DOWN, 4)]
            .into_iter()
            .map(|(dir, c)| {
                let tag = Tag {
                    kind,
                    text: text.into(),
                    at: (0, 0),
                    dir,
                };
                (dir, c, vec![tag.rect()])
            })
            .collect();
        let (path, dir) = match self.hang(&from, &shapes, &own, &wires, true) {
            Some((path, i)) => (path, shapes[i].0),
            None => {
                let p = self.pin(pin).clone();
                self.crowded(pin);
                (vec![p.at], p.out)
            }
        };
        self.put_wire(&path);
        let at = path[path.len() - 1];
        self.items.push(label_text(text, kind, at, dir));
        self.scene.labels.push(Tag {
            kind,
            text: text.into(),
            at,
            dir,
        });
    }

    fn put_note(&mut self, at: Pt, text: &str) {
        self.items.push(format!(
            "(text {} (exclude_from_sim no) {} (effects (font (size 1.27 1.27)) (justify left)) (uuid {}))",
            quote(text),
            at_text(at, 0),
            quote(&uuid())
        ));
        self.scene.notes.push(text_rect(at, text, RIGHT, false));
    }

    fn set_paper(&mut self, (name, _, upright): &Paper) -> Result<(), String> {
        let upright = if *upright { " portrait" } else { "" };
        let line = format!("(paper {}{upright})", quote(name));
        let mut done = false;
        let named = self.file.paper_named;
        self.text = rewrite(&self.text, |text, n| {
            if !done && n.is(if named { "paper" } else { "lib_symbols" }) {
                done = true;
                Do::Replace(if named {
                    line.clone()
                } else {
                    format!("{line}\n\t{text}")
                })
            } else {
                Do::Keep
            }
        })?;
        if done {
            Ok(())
        } else {
            Err("The paper size could not be set, because the file has no place for it.".into())
        }
    }

    /// The titles of blocks that are drawn anew go away once no part is left near below them.
    fn drop_titles(&mut self, names: &[Option<&str>]) {
        let near = |t: &schematic::Text| {
            let (x, y) = t.at;
            let area = Rect::of((x - 5 * GRID, y), (x + 40 * GRID, y + 30 * GRID));
            let mut parts = self.scene.parts.iter().filter(|p| !p.power);
            parts.any(|p| p.extent().hits(area))
        };
        let texts = self.file.texts.iter();
        let kept: HashSet<String> = texts.filter(|t| near(t)).map(|t| t.text.clone()).collect();
        let old = |text: &str| names.contains(&Some(text)) && !kept.contains(text);
        if !self.file.texts.iter().any(|t| old(&t.text)) {
            return;
        }
        let done = rewrite(&self.text, |_, n| {
            if n.is("text") && n.arg(0).is_some_and(old) {
                Do::Drop
            } else {
                Do::Keep
            }
        });
        if let Ok(text) = done {
            self.text = text;
            self.file.texts.retain(|t| !old(&t.text));
            self.scene.notes = self.file.texts.iter().map(note_rect).collect();
        }
    }

    /// The block a pin's part was placed in by this edit.
    fn block_of(&self, (i, _): PinId) -> Option<usize> {
        let p = &self.scene.parts[i];
        self.blocks.get(&(p.reference.clone(), p.unit)).copied()
    }

    fn crowded(&mut self, pin: PinId) {
        let w = format!(
            "There was little room at {}, so its label or symbol may overlap something.",
            self.pin_text(pin)
        );
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    /// Attaches a power symbol or flag to the group of a pin.
    fn put_power(&mut self, pin: PinId, lib: &Loaded, value: &str) {
        let wires = Groups::new(&self.scene, false);
        let group = wires.pin(pin);
        let own = |g: usize| g == group;
        let from = self.ports(&wires, &own);
        let shapes: Vec<(Dir, u32, Vec<Rect>)> = [(0, 0), (90, 5), (270, 5), (180, 12)]
            .into_iter()
            .map(|(angle, c)| {
                let (dir, boxes) = power_shape(lib, value, angle);
                (dir, c, boxes)
            })
            .collect();
        let (path, i) = match self.hang(&from, &shapes, &own, &wires, false) {
            Some(x) => x,
            None => {
                let p = self.pin(pin).clone();
                self.crowded(pin);
                let i = shapes.iter().position(|s| s.0 == p.out).unwrap_or(0);
                (vec![p.at], i)
            }
        };
        self.put_wire(&path);
        self.place_power(lib, value, path[path.len() - 1], [0, 90, 270, 180][i]);
    }

    fn place_power(&mut self, lib: &Loaded, value: &str, at: Pt, angle: i32) {
        let r = self.next_reference(lib.property("Reference"));
        let references = self.references(r);
        self.put_symbol(&NewSymbol {
            lib,
            unit: 1,
            at,
            turn: Turn {
                angle,
                ..Default::default()
            },
            value: value.into(),
            footprint: None,
            fields: Vec::new(),
            dnp: false,
            references,
        });
    }

    /// Draws one requested net.
    fn connect(&mut self, c: &Connect, labels_only: bool) -> Result<&'static str, String> {
        let pins = self.all_pins(&c.pins).map_err(|e| e.join(" "))?;
        let shown = |s: &Self| c.net.clone().unwrap_or_else(|| s.pin_text(pins[0]));
        // Joining two nets that both have names is a short, not a connection.
        let named = Groups::new(&self.scene, true);
        let mut names: BTreeSet<String> = c.net.iter().cloned().collect();
        for &p in &pins {
            let own = self.names(&named, named.pin(p));
            if own.is_empty() {
                continue;
            }
            if names.is_empty() || !names.is_disjoint(&own) {
                names.extend(own);
                continue;
            }
            let list = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(", ");
            return Err(format!(
                "{} is already on {}, so joining it to {} would short two nets. Disconnect it first if that is what you want.",
                self.pin_text(p),
                list(&own),
                list(&names)
            ));
        }
        if let Look::Power(lib, _) = &c.look {
            let value = c
                .net
                .clone()
                .unwrap_or_else(|| lib.property("Value").into());
            for &p in &pins {
                let g = Groups::new(&self.scene, true);
                if !self.names(&g, g.pin(p)).contains(&value) {
                    self.put_power(p, lib, &value);
                }
            }
            if c.flag {
                self.flag_power(lib, &value)?;
            }
            return Ok("power symbols");
        }
        let reach = match c.look {
            Look::Label(_) => 0,
            _ if labels_only => 0,
            Look::Wire => WIRE_REACH,
            _ => AUTO_REACH,
        };
        loop {
            let named = Groups::new(&self.scene, true);
            let mut groups: Vec<usize> = pins.iter().map(|&p| named.pin(p)).collect();
            groups.sort_unstable();
            groups.dedup();
            if reach == 0 || groups.len() < 2 {
                break;
            }
            let wires = Groups::new(&self.scene, false);
            let of = |g: usize| -> HashSet<usize> {
                pins.iter()
                    .filter(|&&p| named.pin(p) == g)
                    .map(|&p| wires.pin(p))
                    .collect()
            };
            let all: HashSet<usize> = pins.iter().map(|&p| wires.pin(p)).collect();
            let field = Field::new(&self.scene, &wires, &|g| all.contains(&g));
            let path = groups.iter().find_map(|&g| {
                let mine = of(g);
                let from = self.ports(&wires, &|x| mine.contains(&x));
                // Wires stay inside a block, unless they are asked for. Labels join blocks.
                let own = pins.iter().filter(|&&p| named.pin(p) == g);
                let here: HashSet<usize> = own.filter_map(|&p| self.block_of(p)).collect();
                let near: HashSet<usize> = pins
                    .iter()
                    .filter(|&&p| {
                        let there = self.block_of(p);
                        matches!(c.look, Look::Wire)
                            || here.is_empty()
                            || there.is_none_or(|b| here.contains(&b))
                    })
                    .map(|&p| wires.pin(p))
                    .collect();
                let to = self.ports(&wires, &|x| near.contains(&x) && !mine.contains(&x));
                field.walk(&from, &to, reach).path()
            });
            match path {
                Some(p) => self.put_wire(&p),
                None => break,
            }
        }
        let named = Groups::new(&self.scene, true);
        let mut firsts: Vec<(usize, PinId)> = Vec::new();
        for &p in &pins {
            let g = if matches!(c.look, Look::Label(_)) || labels_only {
                // A label at every pin that has nothing on it.
                Groups::new(&self.scene, false).pin(p)
            } else {
                named.pin(p)
            };
            if !firsts.iter().any(|f| f.0 == g) {
                firsts.push((g, p));
            }
        }
        let mut drawn = if reach == 0 { "labels" } else { "wires" };
        let name = match &c.net {
            Some(n) => Some(n.clone()),
            None if firsts.len() > 1 => Some(match names.first() {
                Some(n) => n.clone(),
                None => self.new_net_name(pins[0]),
            }),
            None => None,
        };
        if let Some(name) = name {
            if firsts.len() > 1 && reach > 0 {
                drawn = "labels where a wire would be long";
                if matches!(c.look, Look::Wire) {
                    self.warnings.push(format!(
                        "No clear path was found for every wire of {}, so labels join the rest.",
                        shown(self)
                    ));
                }
            }
            let kind = match c.look {
                Look::Label(k) => k,
                _ => self.label_kind(&name),
            };
            for (_, p) in firsts {
                let g = Groups::new(&self.scene, true);
                if !self.names(&g, g.pin(p)).contains(&name) {
                    self.put_label(p, &name, kind);
                }
            }
        }
        if c.flag {
            let g = Groups::new(&self.scene, true);
            let group = g.pin(pins[0]);
            if !self.has_flag(&g, group) {
                let flag = self.symbol("power:PWR_FLAG")?;
                self.put_power(pins[0], &flag, "PWR_FLAG");
            }
        }
        Ok(drawn)
    }

    /// The kind of label that joins what already has this name on the sheet.
    fn label_kind(&self, name: &str) -> LabelKind {
        let global = self
            .scene
            .labels
            .iter()
            .any(|l| l.kind == LabelKind::Global && l.text == name)
            || self
                .scene
                .parts
                .iter()
                .any(|p| p.names.as_deref() == Some(name));
        if global {
            LabelKind::Global
        } else {
            LabelKind::Local
        }
    }

    fn new_net_name(&self, pin: PinId) -> String {
        let p = self.pin(pin);
        let part = &self.scene.parts[pin.0].reference;
        let end = if p.name.is_empty() || p.name == "~" {
            &p.number
        } else {
            &p.name
        };
        let end: String = end
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '+' | '-'))
            .collect();
        let base = format!("{part}_{end}");
        let taken = |n: &str| self.scene.labels.iter().any(|l| l.text == n);
        (1..)
            .map(|i| {
                if i == 1 {
                    base.clone()
                } else {
                    format!("{base}_{i}")
                }
            })
            .find(|n| !taken(n))
            .unwrap_or(base)
    }

    fn has_flag(&self, g: &Groups, group: usize) -> bool {
        self.scene.parts.iter().enumerate().any(|(i, p)| {
            p.power && p.names.is_none() && (0..p.pins.len()).any(|k| g.pin((i, k)) == group)
        })
    }

    /// Marks a power net as supplied, with a flag and power symbol of its own.
    fn flag_power(&mut self, lib: &Loaded, value: &str) -> Result<(), String> {
        let g = Groups::new(&self.scene, true);
        let group = self.scene.parts.iter().enumerate().find_map(|(i, p)| {
            (p.names.as_deref() == Some(value) && !p.pins.is_empty()).then(|| g.pin((i, 0)))
        });
        if group.is_some_and(|x| self.has_flag(&g, x)) {
            return Ok(());
        }
        let flag = self.symbol("power:PWR_FLAG")?;
        let (dir, mut boxes) = power_shape(lib, value, 0);
        let angle = if dir == UP { 180 } else { 0 };
        boxes.extend(power_shape(&flag, "PWR_FLAG", angle).1);
        let area = self.scene.extent().unwrap_or(Rect::at((0, 0)));
        let step = 2 * GRID;
        let start = (
            area.l.div_euclid(step) * step + 4 * step,
            (area.b.div_euclid(step) + 5) * step,
        );
        // Flags line up in a row under the drawing.
        let row = self
            .scene
            .parts
            .iter()
            .filter(|p| p.power && p.names.is_none())
            .filter(|p| {
                let mut names = self.scene.parts.iter().filter(|q| q.names.is_some());
                names.any(|q| q.pins.first().map(|x| x.at) == p.pins.first().map(|x| x.at))
            })
            .map(|p| p.at.1)
            .max();
        let mut at = self.flags.unwrap_or((start.0, row.unwrap_or(start.1)));
        while !boxes.iter().all(|b| self.is_clear(b.shift(at).grow(GRID))) {
            at.0 += step;
        }
        self.place_power(lib, value, at, 0);
        self.place_power(&flag, "PWR_FLAG", at, angle);
        Ok(())
    }

    /// Adds dots where three or more wire ends or pins meet.
    fn add_junctions(&mut self, since: usize) {
        let new: Vec<(Pt, Pt)> = self.scene.wires[since..].to_vec();
        let mut points: BTreeSet<Pt> = new.iter().flat_map(|w| [w.0, w.1]).collect();
        for p in self.scene.wires.iter().flat_map(|w| [w.0, w.1]) {
            if new.iter().any(|w| on_segment(p, *w)) {
                points.insert(p);
            }
        }
        for p in points {
            if self.meets(p) >= 3 && !self.scene.junctions.contains(&p) {
                self.scene.junctions.push(p);
                self.items.push(format!(
                    "(junction (at {} {}) (diameter 0) (color 0 0 0 0) (uuid {}))",
                    mm(p.0),
                    mm(p.1),
                    quote(&uuid())
                ));
            }
        }
    }

    /// How many wire ends and pins meet at a point. A wire passing through counts twice.
    fn meets(&self, p: Pt) -> usize {
        let wires: usize = self
            .scene
            .wires
            .iter()
            .map(|w| {
                if w.0 == p || w.1 == p {
                    1
                } else if on_segment(p, *w) {
                    2
                } else {
                    0
                }
            })
            .sum();
        let pins: HashSet<usize> = self
            .scene
            .parts
            .iter()
            .enumerate()
            .filter(|(_, x)| x.pins.iter().any(|q| q.at == p))
            .map(|(i, _)| i)
            .collect();
        if wires == 0 {
            0
        } else {
            wires + pins.len()
        }
    }

    /// Takes away the wire, label or power symbol that serves only this pin.
    fn trim(&mut self, start: Pt) {
        let mut p = start;
        for _ in 0..1_000 {
            let s = &mut self.scene;
            s.no_connects.retain(|n| *n != p);
            let busy = s
                .parts
                .iter()
                .any(|x| !x.power && x.pins.iter().any(|q| q.at == p))
                || s.sheets.iter().any(|x| x.1.iter().any(|q| q.1 == p));
            if busy {
                return;
            }
            let through = s
                .wires
                .iter()
                .any(|w| w.0 != p && w.1 != p && on_segment(p, *w));
            let ends: Vec<usize> = (0..s.wires.len())
                .filter(|&i| s.wires[i].0 == p || s.wires[i].1 == p)
                .collect();
            let named = s.labels.iter().any(|l| l.at == p)
                || s.parts
                    .iter()
                    .any(|x| x.power && x.pins.iter().any(|q| q.at == p));
            if through || ends.len() > 1 || (ends.len() == 1 && named) {
                return;
            }
            let Some(&i) = ends.first() else {
                s.labels
                    .retain(|l| l.at != p || l.kind == LabelKind::Hierarchical);
                s.parts
                    .retain(|x| !(x.power && x.pins.iter().any(|q| q.at == p)));
                return;
            };
            let w = s.wires.swap_remove(i);
            let q = if w.0 == p { w.1 } else { w.0 };
            // Keep the wire from the first thing that taps it.
            let tap = s
                .wires
                .iter()
                .flat_map(|x| [x.0, x.1])
                .chain(s.labels.iter().map(|l| l.at))
                .filter(|t| *t != p && *t != q && on_segment(*t, w))
                .min_by_key(|t| (t.0 - p.0).abs() + (t.1 - p.1).abs());
            if let Some(t) = tap {
                s.wires.push((t, q));
                return;
            }
            p = q;
        }
    }

    /// Writes what `trim` and other scene changes removed or shortened into the text.
    fn apply_cuts(&mut self, gone: &HashSet<String>) -> Result<(), String> {
        let key = |a: Pt, b: Pt| if a <= b { (a, b) } else { (b, a) };
        let mut keep: HashMap<(Pt, Pt), usize> = HashMap::new();
        for w in &self.scene.wires {
            *keep.entry(key(w.0, w.1)).or_default() += 1;
        }
        let uuids: HashSet<&str> = self.scene.parts.iter().map(|p| p.uuid.as_str()).collect();
        let had: HashSet<&str> = self
            .file
            .symbols
            .iter()
            .filter(|s| self.file.lib_symbols.contains_key(s.cache_key()))
            .map(|s| s.uuid.as_str())
            .collect();
        let point = |n: &Node| n.at().map(|(x, y, _)| (to_iu(x), to_iu(y)));
        let mut new_text = rewrite(&self.text, |_, n| {
            let drop = match n.head() {
                Some("wire") => {
                    let pts: Vec<Pt> = n
                        .child("pts")
                        .into_iter()
                        .flat_map(|p| p.as_list().iter().skip(1))
                        .filter_map(|x| Some((to_iu(x.arg_f64(0)?), to_iu(x.arg_f64(1)?))))
                        .collect();
                    match pts[..] {
                        [a, b] => match keep.get_mut(&key(a, b)) {
                            Some(c) if *c > 0 => {
                                *c -= 1;
                                false
                            }
                            _ => true,
                        },
                        _ => false,
                    }
                }
                Some("symbol") => n
                    .value("uuid")
                    .is_some_and(|u| gone.contains(u) || had.contains(u) && !uuids.contains(u)),
                Some("label" | "global_label") => point(n).is_some_and(|p| {
                    !self
                        .scene
                        .labels
                        .iter()
                        .any(|l| l.at == p && Some(l.text.as_str()) == n.arg(0))
                }),
                Some("no_connect") => {
                    point(n).is_some_and(|p| !self.scene.no_connects.contains(&p))
                }
                Some("junction") => point(n).is_some_and(|p| self.meets(p) < 3),
                _ => false,
            };
            if drop {
                Do::Drop
            } else {
                Do::Keep
            }
        })?;
        let shortened: Vec<String> = keep
            .into_iter()
            .flat_map(|(w, n)| std::iter::repeat_n(w, n))
            .map(|(a, b)| wire_text(a, b))
            .collect();
        new_text = insert(&new_text, &shortened, &[])?;
        self.text = new_text;
        self.reread()
    }

    fn netlist(&self) -> Result<Netlist, String> {
        let src = Overlay {
            name: &self.name,
            text: &self.text,
        };
        netlist::load_with(self.root, &src).map(|p| netlist::build(&p))
    }

    /// The reference a symbol has on each placement of this sheet.
    fn references_of(&self, part: usize) -> Vec<String> {
        let uuid = &self.scene.parts[part].uuid;
        let sym = self.file.symbols.iter().find(|s| &s.uuid == uuid);
        self.paths
            .iter()
            .map(|path| {
                sym.and_then(|s| s.instances.iter().find(|i| &i.path == path))
                    .map_or_else(
                        || self.scene.parts[part].reference.clone(),
                        |i| i.reference.clone(),
                    )
            })
            .collect()
    }
}

/// The way a power symbol points and its boxes, for an anchor at the origin.
fn power_shape(lib: &Loaded, value: &str, angle: i32) -> (Dir, Vec<Rect>) {
    let turn = Turn {
        angle,
        ..Default::default()
    };
    let (pins, body) = shape_at(&lib.symbol, 1, 1, (0, 0), turn);
    let pin = pins.first().map_or((0, 0), |p| p.at);
    (
        away(pin, body.center()),
        vec![body, power_captions(body, pin, value).rect],
    )
}

fn wire_text(a: Pt, b: Pt) -> String {
    format!(
        "(wire (pts (xy {} {}) (xy {} {})) (stroke (width 0) (type default)) (uuid {}))",
        mm(a.0),
        mm(a.1),
        mm(b.0),
        mm(b.1),
        quote(&uuid())
    )
}

fn label_text(text: &str, kind: LabelKind, at: Pt, dir: Dir) -> String {
    let side = if dir == RIGHT || dir == UP {
        "left"
    } else {
        "right"
    };
    let angle = dir_angle(dir);
    let id = quote(&uuid());
    match kind {
        LabelKind::Local => format!(
            "(label {} {} (effects (font (size 1.27 1.27)) (justify {side} bottom)) (uuid {id}))",
            quote(text),
            at_text(at, angle)
        ),
        _ => format!(
            "(global_label {} (shape bidirectional) {} (fields_autoplaced yes) (effects (font (size 1.27 1.27)) (justify {side})) (uuid {id}) {})",
            quote(text),
            at_text(at, angle),
            property("Intersheetrefs", "${INTERSHEET_REFS}", at, 0, 0, true)
        ),
    }
}

fn is_ground(name: &str) -> bool {
    let n = name.to_uppercase();
    n.contains("GND")
        || n.contains("VSS")
        || n.contains("VEE")
        || n.starts_with('-')
        || n == "EARTH"
}

fn turn_of(v: &Value) -> Result<Option<Turn>, String> {
    let angle = v.get("rotation_deg").and_then(Value::as_f64);
    let mirror = st(v, "mirror");
    if angle.is_none() && mirror.is_none() {
        return Ok(None);
    }
    let angle = angle.unwrap_or(0.0).round() as i32;
    if angle % 90 != 0 {
        return Err("Symbols turn in steps of 90 degrees.".into());
    }
    Ok(Some(Turn {
        angle: angle.rem_euclid(360),
        mirror_x: mirror == Some("x"),
        mirror_y: mirror == Some("y"),
    }))
}

fn position(v: &Value) -> Result<Option<Pt>, String> {
    let f = |k: &str| v.get(k).and_then(Value::as_f64);
    match (f("x_mm"), f("y_mm")) {
        (Some(x), Some(y)) if x.abs() < 5_000.0 && y.abs() < 5_000.0 => {
            let snap = |v: f64| (to_iu(v) + GRID / 2).div_euclid(GRID) * GRID;
            Ok(Some((snap(x), snap(y))))
        }
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err("That position is far outside any sheet.".into()),
        _ => Err("Give both x_mm and y_mm, or neither.".into()),
    }
}

/// Finds the sheet a request means: by file, by name or by path such as `/power/`.
pub fn find_sheet(
    project: &netlist::Project,
    want: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let all: Vec<(&str, &str, &str)> = project.sheets().collect();
    let mut asked = "";
    let file = match want.filter(|w| !w.is_empty() && *w != "/") {
        None => project.root_file().to_string(),
        Some(w) => {
            let trimmed = w.trim_matches('/');
            all.iter()
                .find(|(file, _, name)| {
                    *file == w || name.trim_matches('/') == trimmed && !trimmed.is_empty()
                })
                .or_else(|| {
                    all.iter()
                        .find(|(_, _, name)| name.trim_matches('/').rsplit('/').next() == Some(w))
                })
                .map(|x| {
                    asked = if x.0 == w { "" } else { x.1 };
                    x.0.to_string()
                })
                .ok_or_else(|| {
                    let names: Vec<String> =
                        all.iter().map(|x| format!("{} ({})", x.2, x.0)).collect();
                    format!(
                        "There is no sheet {w:?}. The sheets are: {}.",
                        names.join(", ")
                    )
                })?
        }
    };
    let mut paths: Vec<String> = all
        .iter()
        .filter(|x| x.0 == file)
        .map(|x| x.1.to_string())
        .collect();
    // A sheet used several times shows the references of the use that was asked for.
    paths.sort_by_key(|p| p != asked);
    Ok((file, paths))
}

/// The usable part of a sheet of paper, clear of the border and title block.
fn page((w, h): (f64, f64)) -> Rect {
    Rect::of(
        (to_iu(20.0), to_iu(20.0)),
        (to_iu(w - 20.0), to_iu(h - 45.0)),
    )
}

/// All of the page inside the border, and the part of it with the title block.
fn whole_page(size: (f64, f64)) -> (Rect, Rect) {
    let p = page(size);
    let b = p.b + to_iu(30.0);
    let corner = Rect::of((p.r - to_iu(105.0), p.b), (p.r + to_iu(20.0), b));
    (Rect { b, ..p }, corner)
}

/// A size of paper: its name, its size in mm and whether it is turned upright.
type Paper = (String, (f64, f64), bool);

/// The paper as people write it: its name, and whether it stands upright.
pub fn paper_name(name: &str, (w, h): (f64, f64)) -> String {
    let upright = if w < h { " portrait" } else { "" };
    format!("{name}{upright}")
}

/// Reads a paper size such as "A3" or "A3 portrait".
fn read_paper(asked: &str) -> Result<Paper, String> {
    let mut words = asked.split_whitespace();
    let name = words.next().unwrap_or("");
    let upright = match words.next().map(str::to_ascii_lowercase).as_deref() {
        None | Some("landscape") => Some(false),
        Some("portrait") => Some(true),
        _ => None,
    };
    let known = schematic::PAPERS.iter().copied().flatten();
    let found = known.clone().find(|p| p.0.eq_ignore_ascii_case(name));
    match (found, upright, words.next()) {
        (Some(p), Some(true), None) => Ok((p.0.into(), (p.2, p.1), true)),
        (Some(p), Some(false), None) => Ok((p.0.into(), (p.1, p.2), false)),
        _ => Err(format!(
            "Unknown paper {asked:?}. Use one of {}, with \" portrait\" after it for an upright page.",
            known.map(|p| p.0).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The sheet's paper and the larger ones of the same series, smallest first.
fn papers(file: &SheetFile) -> Vec<Paper> {
    let upright = file.size.0 < file.size.1;
    let turned = |(w, h): (f64, f64)| if upright { (h, w) } else { (w, h) };
    let mut out = vec![(file.paper.clone(), file.size, upright)];
    for series in schematic::PAPERS {
        if let Some(i) = series.iter().position(|p| p.0 == file.paper) {
            let larger = series[i + 1..].iter();
            out.extend(larger.map(|p| (p.0.to_string(), turned((p.1, p.2)), upright)));
        }
    }
    out
}

/// The title each part stands under: the closest text above it. This is a guess, good
/// enough to choose where more parts of a block go.
fn titled_parts(file: &SheetFile, parts: &[Part], names: &[Option<&str>]) -> Vec<Option<String>> {
    // A note right under a title belongs to that title, unless it is known as a title.
    let under = |t: &schematic::Text, u: &schematic::Text| {
        let (x, y) = (t.at.0 - u.at.0, t.at.1 - u.at.1);
        y > 0 && y <= 10 * GRID && x.abs() <= 20 * GRID
    };
    let texts = file.texts.iter();
    let heads: Vec<&schematic::Text> = texts
        .filter(|t| {
            names.contains(&Some(t.text.as_str())) || !file.texts.iter().any(|u| under(t, u))
        })
        .collect();
    let owner = |p: &Part| {
        let e = p.extent();
        let above = heads.iter().filter(|t| t.at.1 < e.b && t.at.0 < e.r);
        above
            .filter(|_| !p.power)
            .min_by_key(|t| (e.l - t.at.0).max(0) + (e.t - t.at.1).max(0))
            .map(|t| t.text.clone())
    };
    parts.iter().map(owner).collect()
}

/// Net id of every pin: (reference, number) -> index into the netlist's nets.
pub fn nets_by_pin(n: &Netlist) -> HashMap<(String, String), usize> {
    n.nets
        .iter()
        .enumerate()
        .flat_map(|(i, net)| {
            net.nodes
                .iter()
                .map(move |x| ((x.reference.clone(), x.pin.clone()), i))
        })
        .collect()
}

struct Sets(Vec<usize>);

impl Sets {
    fn new(n: usize) -> Sets {
        Sets((0..n).collect())
    }
    fn find(&self, mut x: usize) -> usize {
        while self.0[x] != x {
            x = self.0[x];
        }
        x
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.0[a.max(b)] = a.min(b);
    }
}

/// Checks that drawing joined exactly the nets it should have.
fn check(sheet: &Sheet, before: &Netlist, connects: &[Connect]) -> Result<Netlist, String> {
    let after = sheet.netlist()?;
    let old = nets_by_pin(before);
    let new = nets_by_pin(&after);
    let mut must = Sets::new(before.nets.len());
    let mut may = Sets::new(before.nets.len());
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for c in connects {
        let pins = sheet.all_pins(&c.pins).map_err(|e| e.join(" "))?;
        for i in 0..sheet.paths.len() {
            let ids: Vec<usize> = pins
                .iter()
                .filter_map(|&p| {
                    let r = sheet.references_of(p.0).swap_remove(i);
                    old.get(&(r, sheet.pin(p).number.clone())).copied()
                })
                .collect();
            for w in ids.windows(2) {
                must.join(w[0], w[1]);
                may.join(w[0], w[1]);
            }
            let (Some(name), Some(&first)) = (c.net.as_deref(), ids.first()) else {
                continue;
            };
            let known = *by_name.entry(name).or_insert(first);
            may.join(known, first);
            for (k, net) in before.nets.iter().enumerate() {
                if net.name == name || net.labels.iter().any(|l| l == name) {
                    may.join(known, k);
                }
            }
        }
    }
    let show = |k: usize| before.nets[k].name.clone();
    // Nets that must be together are.
    let mut seen: HashMap<usize, (usize, usize)> = HashMap::new();
    for (pin, &k) in &old {
        let Some(&now) = new.get(pin) else {
            return Err(format!("{}.{} disappeared.", pin.0, pin.1));
        };
        let (first, at) = *seen.entry(must.find(k)).or_insert((k, now));
        if at != now {
            return Err(format!("{} and {} were not joined.", show(first), show(k)));
        }
    }
    // Nets that are together may be.
    let mut seen: HashMap<usize, usize> = HashMap::new();
    for (pin, &now) in &new {
        let Some(&k) = old.get(pin) else { continue };
        let first = *seen.entry(now).or_insert(k);
        if may.find(first) != may.find(k) {
            return Err(format!("{} and {} would be shorted.", show(first), show(k)));
        }
    }
    Ok(after)
}

fn read_connects(sheet: &mut Sheet, request: &Value, errors: &mut Vec<String>) -> Vec<Connect> {
    let mut out = Vec::new();
    for c in list(request, "connect") {
        let net = st(c, "net").filter(|n| !n.is_empty()).map(String::from);
        let pins = strings(c, "pins");
        if pins.is_empty() {
            errors.push(format!(
                "The net {} has no pins.",
                net.as_deref().unwrap_or("without a name")
            ));
            continue;
        }
        if net.is_none() && pins.len() < 2 {
            errors.push(format!("Give {} a second pin or a net name.", pins[0]));
            continue;
        }
        let style = st(c, "style").unwrap_or("auto");
        let name = net.as_deref().unwrap_or("");
        // A power symbol already drawn for this net wins over the library's.
        let drawn = sheet
            .scene
            .parts
            .iter()
            .find(|p| p.names.as_deref() == Some(name) && !name.is_empty())
            .map(|p| p.cache_key.clone());
        let power = |sheet: &mut Sheet, id: &str| -> Result<Look, String> {
            let l = sheet.symbol(id)?;
            let dir = power_shape(&l, name, 0).0;
            Ok(Look::Power(Box::new(l), dir))
        };
        let look = match style {
            "wire" => Ok(Look::Wire),
            "label" => Ok(Look::Label(LabelKind::Local)),
            "global" => Ok(Look::Label(LabelKind::Global)),
            "power" | "auto" if !name.is_empty() => {
                let id = drawn.unwrap_or_else(|| format!("power:{name}"));
                match (power(sheet, &id), style) {
                    (Ok(l), _) => Ok(l),
                    (Err(_), "auto") => Ok(Look::Auto),
                    // The value names the net, so any symbol of the right kind will do.
                    (Err(_), _) => power(
                        sheet,
                        if is_ground(name) {
                            "power:GND"
                        } else {
                            "power:VCC"
                        },
                    ),
                }
            }
            "auto" => Ok(Look::Auto),
            "power" => Err("A net drawn with power symbols needs a name.".to_string()),
            other => Err(format!("Unknown style {other:?}.")),
        };
        if name.is_empty() && matches!(style, "label" | "global") {
            errors.push(format!(
                "Give the net of {} a name for its labels.",
                pins[0]
            ));
            continue;
        }
        match look {
            Ok(look) => out.push(Connect {
                net,
                pins,
                look,
                flag: c.get("power_flag").and_then(Value::as_bool) == Some(true),
            }),
            Err(e) => errors.push(e),
        }
    }
    merge(out)
}

/// Joins entries that share a pin or a name, unless they have different names.
fn merge(connects: Vec<Connect>) -> Vec<Connect> {
    let mut out: Vec<Connect> = Vec::new();
    // Named nets first, so that nameless ones can join them.
    let (named, nameless): (Vec<_>, Vec<_>) = connects.into_iter().partition(|c| c.net.is_some());
    for mut c in named.into_iter().chain(nameless) {
        while let Some(i) = out.iter().position(|o| {
            let shares = c
                .pins
                .iter()
                .any(|p| o.pins.iter().any(|q| q.eq_ignore_ascii_case(p)));
            match (&c.net, &o.net) {
                (Some(a), Some(b)) => a == b,
                _ => shares,
            }
        }) {
            let o = out.swap_remove(i);
            let (mut main, other) = if c.net.is_none() { (o, c) } else { (c, o) };
            for p in other.pins {
                if !main.pins.contains(&p) {
                    main.pins.push(p);
                }
            }
            main.flag |= other.flag;
            c = main;
        }
        out.push(c);
    }
    out
}

struct Add {
    lib: Loaded,
    unit: u32,
    reference: String,
    value: String,
    footprint: Option<String>,
    fields: Vec<(String, String)>,
    dnp: bool,
    at: Option<Pt>,
    turn: Option<Turn>,
    block: Option<String>,
}

fn fields_of(v: &Value) -> Vec<(String, String)> {
    v.get("fields")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

fn read_adds(sheet: &mut Sheet, request: &Value, errors: &mut Vec<String>) -> Vec<Add> {
    let mut out: Vec<Add> = Vec::new();
    // Take the references the request spells out before numbering the others.
    let mut asked: HashSet<(String, u64)> = HashSet::new();
    for a in list(request, "add") {
        let Some(r) = st(a, "reference").filter(|r| !r.is_empty()) else {
            continue;
        };
        let unit = a.get("unit").and_then(Value::as_u64).unwrap_or(0);
        if split_reference(r).1.is_none() || r.contains('.') {
            errors.push(format!(
                "{r:?} is not a full reference. Use one like R1, or leave it out."
            ));
        } else if !asked.insert((r.into(), unit)) || unit == 0 && !sheet.used.insert(r.into()) {
            errors.push(format!("{r} already exists in this project."));
        } else {
            sheet.used.insert(r.into());
        }
    }
    for a in list(request, "add") {
        let lib_id = st(a, "lib_id").unwrap_or("");
        let lib = match sheet.symbol(lib_id) {
            Ok(l) => l,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let (at, turn) = match (position(a), turn_of(a)) {
            (Ok(p), Ok(t)) => (p, t),
            (Err(e), _) | (_, Err(e)) => {
                errors.push(format!("{lib_id}: {e}"));
                continue;
            }
        };
        let reference = match st(a, "reference").filter(|r| !r.is_empty()) {
            Some(r) => r.to_string(),
            None => {
                let prefix = split_reference(lib.property("Reference")).0.to_string();
                sheet.next_reference(if prefix.is_empty() { "U" } else { &prefix })
            }
        };
        let units: Vec<u32> = match a.get("unit").and_then(Value::as_u64) {
            Some(u) if u >= 1 && u <= u64::from(lib.symbol.unit_count) => vec![u as u32],
            Some(u) => {
                errors.push(format!(
                    "{lib_id} has {} units, so there is no unit {u}.",
                    lib.symbol.unit_count
                ));
                continue;
            }
            None => (1..=lib.symbol.unit_count).collect(),
        };
        for (i, unit) in units.into_iter().enumerate() {
            out.push(Add {
                unit,
                reference: reference.clone(),
                value: st(a, "value").unwrap_or(lib.property("Value")).to_string(),
                footprint: st(a, "footprint").map(String::from),
                fields: fields_of(a),
                dnp: a.get("dnp").and_then(Value::as_bool) == Some(true),
                // A position is for the first unit; the rest find their own.
                at: at.filter(|_| i == 0),
                turn,
                block: st(a, "block")
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .map(String::from),
                lib: lib.clone(),
            });
        }
    }
    out
}

/// Places the new symbols and writes them.
fn add_parts(sheet: &mut Sheet, adds: &[Add], connects: &[Connect]) {
    if adds.is_empty() {
        return;
    }
    let look_net = |reference: &str, pins: &[Pin]| -> Vec<Option<usize>> {
        let mut nets = vec![None; pins.len()];
        for (n, c) in connects.iter().enumerate() {
            for spec in &c.pins {
                if let Some((r, want)) = spec.split_once('.') {
                    if r.eq_ignore_ascii_case(reference) {
                        for k in match_pins(pins, want) {
                            nets[k] = Some(n);
                        }
                    }
                }
            }
        }
        nets
    };
    let mut wants: Vec<Want> = adds
        .iter()
        .map(|a| {
            let pins = shape_at(&a.lib.symbol, a.unit, 1, (0, 0), Turn::default()).0;
            Want {
                lib: &a.lib.symbol,
                unit: a.unit,
                reference: a.reference.clone(),
                value: a.value.clone(),
                nets: look_net(&a.reference, &pins),
                at: a.at,
                turn: a.turn,
                below: None,
                row: false,
            }
        })
        .collect();
    let names: Vec<Option<&str>> = adds.iter().map(|a| a.block.as_deref()).collect();
    sheet.drop_titles(&names);
    let s = &sheet.scene;
    let mut existing: Vec<Spot> = s
        .parts
        .iter()
        .map(|p| {
            let mut boxes = vec![p.extent()];
            boxes.extend(&p.texts);
            let nets = look_net(&p.reference, &p.pins);
            let pins = p
                .pins
                .iter()
                .zip(nets)
                .map(|(pin, n)| (n, pin.at, pin.out))
                .collect();
            Spot {
                bodies: boxes,
                pins,
            }
        })
        .collect();
    let others = s
        .wires
        .iter()
        .chain(&s.buses)
        .map(|w| Rect::of(w.0, w.1).grow(100))
        .chain(s.labels.iter().map(Tag::rect))
        .chain(s.sheets.iter().map(|x| x.0))
        .chain(s.notes.iter().copied());
    existing.extend(others.map(|r| Spot {
        bodies: vec![r],
        pins: Vec::new(),
    }));
    let empty = existing.is_empty();
    let place_nets: Vec<PlaceNet> = connects
        .iter()
        .map(|c| PlaceNet {
            power: match &c.look {
                Look::Power(_, d) => Some(*d),
                _ => None,
            },
            letters: c.net.as_ref().map_or(8, |n| n.chars().count() as i64),
        })
        .collect();
    let mut papers = papers(&sheet.file);
    if sheet.paper_asked {
        papers.truncate(1);
    }
    let mut paper = 0;
    let free = adds.iter().all(|a| a.at.is_none());
    let bare = s.parts.is_empty() && s.wires.is_empty() && s.sheets.is_empty();

    // Parts join the parts of their block that have a place, on the sheet or by request.
    let given: Vec<bool> = wants.iter().map(|w| w.at.is_some()).collect();
    let extent = |w: &Want, at: Pt, turn: Turn| {
        let (pins, body) = shape_at(w.lib, w.unit, 1, at, turn);
        pins.iter().fold(body, |r, p| r.with(p.at))
    };
    let mut homes: BTreeMap<&str, Rect> = BTreeMap::new();
    let owners = titled_parts(&sheet.file, &s.parts, &names);
    for name in names.iter().copied().flatten() {
        let titles = sheet.file.texts.iter().filter(|t| t.text == name);
        let titles: Vec<Rect> = titles.map(note_rect).collect();
        let old = s.parts.iter().zip(&owners);
        let old = old.filter(|(_, o)| !titles.is_empty() && o.as_deref() == Some(name));
        let new = wants.iter().zip(&names).filter(|(_, n)| **n == Some(name));
        let new = new.filter_map(|(w, _)| Some(extent(w, w.at?, w.turn.unwrap_or_default())));
        let all = titles.iter().copied().chain(old.map(|(p, _)| p.full()));
        if let Some(area) = bounds(all.chain(new)) {
            homes.insert(name, area);
        }
    }
    let signals = |nets: &[Option<usize>]| -> HashSet<usize> {
        let own = nets.iter().flatten().copied();
        own.filter(|n| place_nets[*n].power.is_none()).collect()
    };
    for (i, name) in names.iter().enumerate() {
        let Some((name, area)) = name.and_then(|n| Some((n, *homes.get(n)?))) else {
            continue;
        };
        // Next to what it connects to, if that is in its block.
        let old = s.parts.iter().zip(&owners);
        let old = old.filter(|(_, o)| o.as_deref() == Some(name));
        let new = (0..wants.len()).filter(|&j| j != i && names[j] == Some(name));
        let own: HashSet<usize> = old
            .flat_map(|(p, _)| signals(&look_net(&p.reference, &p.pins)))
            .chain(new.flat_map(|j| signals(&wants[j].nets)))
            .collect();
        wants[i].row = signals(&wants[i].nets).is_disjoint(&own);
        wants[i].below = Some(area);
        // Counted from the end, away from the numbers of new blocks.
        let number = usize::MAX - homes.keys().position(|k| *k == name).unwrap_or(0);
        let part = (adds[i].reference.clone(), adds[i].unit);
        sheet.blocks.insert(part, number);
    }
    let placed: Vec<usize> = (0..adds.len())
        .filter(|&i| given[i] || wants[i].below.is_some())
        .collect();
    let mut first = Placer::new(existing.clone(), place_nets.clone(), page(papers[0].1));
    let own: Vec<&Want> = placed.iter().map(|&i| &wants[i]).collect();
    let at = first.arrange(&own);
    for (&i, (at, turn)) in placed.iter().zip(at) {
        (wants[i].at, wants[i].turn) = (Some(at), Some(turn));
    }

    // Parts without a block that connect to those, also by way of each other, go beside them.
    let old = s.parts.iter();
    let mut seen: HashSet<usize> = old
        .flat_map(|p| signals(&look_net(&p.reference, &p.pins)))
        .chain(placed.iter().flat_map(|&i| signals(&wants[i].nets)))
        .collect();
    let unnamed: Vec<HashSet<usize>> = (0..adds.len())
        .filter(|&i| names[i].is_none() && wants[i].at.is_none())
        .map(|i| signals(&wants[i].nets))
        .collect();
    loop {
        let before = seen.len();
        for nets in &unnamed {
            if !nets.is_disjoint(&seen) {
                seen.extend(nets);
            }
        }
        if seen.len() == before {
            break;
        }
    }
    let kinds: Vec<Kind> = (0..adds.len())
        .map(|i| match names[i] {
            _ if wants[i].at.is_some() => Kind::Placed,
            None if !signals(&wants[i].nets).is_disjoint(&seen) => Kind::Tied,
            _ => Kind::New,
        })
        .collect();
    let blocks = (free && bare || names.iter().any(Option::is_some))
        .then(|| blocks::sort(&wants, &names, &kinds, &place_nets))
        .flatten()
        .filter(|b| !b.is_empty());
    let mut titles: Vec<(Pt, String)> = Vec::new();
    let whole = blocks.is_none();
    if let Some(blocks) = blocks {
        let pages = papers.iter().map(|p| whole_page(p.1));
        let pages: Vec<(Rect, Rect)> = pages.take(if bare { papers.len() } else { 1 }).collect();
        // Power flags get a row of their own.
        let supplies = |c: &&Connect| c.flag && matches!(c.look, Look::Power(..));
        let flags = connects.iter().filter(supplies).count() as i64;
        let row = (flags > 0).then_some((flags * 10 * GRID, 8 * GRID));
        let centred = empty && free;
        let (k, layout) = blocks::lay_out(
            &blocks,
            &wants,
            &place_nets,
            &first.room(),
            &pages,
            row,
            centred,
        );
        paper = k;
        if let (Some(p), Some(size)) = (layout.extra, row) {
            sheet.flags = Some((p.0 + 4 * GRID, p.1 + 4 * GRID));
            existing.push(Spot::of(Rect::of(p, (p.0 + size.0, p.1 + size.1))));
        }
        if !layout.fits {
            sheet
                .warnings
                .push("The blocks need more space than the page has.".into());
        }
        titles = layout.titles;
        for (n, b) in blocks.iter().enumerate() {
            for &i in &b.parts {
                let part = (adds[i].reference.clone(), adds[i].unit);
                sheet.blocks.insert(part, n);
                if let Some((at, turn)) = layout.spots[i] {
                    (wants[i].at, wants[i].turn) = (Some(at), Some(turn));
                }
            }
        }
    }
    let title_rect = |(at, title): &(Pt, String)| text_rect(*at, title, RIGHT, false);
    existing.extend(titles.iter().map(|t| Spot::of(title_rect(t))));
    // Any other parts go next to what they connect to.
    let all: Vec<&Want> = wants.iter().collect();
    let mut placer = Placer::new(existing, place_nets, page(papers[paper].1));
    let mut spots = placer.arrange(&all);
    let area = |only: &dyn Fn(usize) -> bool, spots: &[(Pt, Turn)]| {
        let own = wants
            .iter()
            .zip(spots)
            .enumerate()
            .filter(|(i, _)| only(*i));
        bounds(own.map(|(_, (w, (at, turn)))| extent(w, *at, *turn)))
    };
    // Parts that were given a position have no title yet.
    for name in homes.keys() {
        let known = sheet.file.texts.iter().any(|t| t.text == *name);
        if let (false, Some(a)) = (known, area(&|i| names[i] == Some(name), &spots)) {
            let taken = placer.room();
            let up = |k: i64| ((a.l, a.t - (8 + k) * GRID), name.to_string());
            let free = |t: &(Pt, String)| {
                let r = title_rect(t);
                let titles = titles.iter().map(title_rect);
                r.t > to_iu(12.0) && taken.iter().copied().chain(titles).all(|b| !b.hits(r))
            };
            let title = (0..20).map(up).find(free).unwrap_or(up(0));
            titles.push(title);
        }
    }
    if let (true, true, Some(b)) = (bare, whole, area(&|i| !given[i], &spots)) {
        // A fresh drawing: pick paper that holds it. Centre it there if nothing has a place.
        let b = b.grow(8 * GRID);
        let empty = empty && free;
        let own = wants.iter().zip(&spots).zip(&given).filter(|(_, g)| !**g);
        let own: Vec<Rect> = own
            .map(|((w, (at, turn)), _)| extent(w, *at, *turn))
            .collect();
        let fits = |p: &Paper| {
            let (whole, corner) = whole_page(p.1);
            let page = page(p.1);
            if empty {
                page.width() >= b.width() && page.height() >= b.height()
            } else {
                let inside = |r: &Rect| r.r <= whole.r && r.b <= whole.b && !r.hits(corner);
                own.iter().all(inside)
            }
        };
        paper = papers.iter().position(fits).unwrap_or(papers.len() - 1);
        let (c, m) = (page(papers[paper].1).center(), b.center());
        let step = 2 * GRID;
        let by = (
            (c.0 - m.0).div_euclid(step) * step,
            (c.1 - m.1).div_euclid(step) * step,
        );
        for (at, _) in spots.iter_mut().filter(|_| empty) {
            *at = (at.0 + by.0, at.1 + by.1);
        }
    }
    if paper > 0 {
        if let Err(e) = sheet.set_paper(&papers[paper]) {
            sheet.warnings.push(e);
        }
    }
    for (at, title) in titles {
        sheet.put_note(at, &title);
    }
    let mut multi: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut out = Vec::new();
    for (a, (at, turn)) in adds.iter().zip(spots) {
        let references = match multi.get(&a.reference) {
            Some(r) => r.clone(),
            None => {
                let r = sheet.references(a.reference.clone());
                multi.insert(a.reference.clone(), r.clone());
                r
            }
        };
        out.push(sheet.put_symbol(&NewSymbol {
            lib: &a.lib,
            unit: a.unit,
            at,
            turn,
            value: a.value.clone(),
            footprint: a.footprint.clone(),
            fields: a.fields.clone(),
            dnp: a.dnp,
            references,
        }));
    }
    let (whole, corner) = whole_page(papers[paper].1);
    let off = |at: Pt| !whole.grow(to_iu(10.0)).contains(at) || corner.contains(at);
    if out.iter().any(|&i| off(sheet.scene.parts[i].at)) {
        sheet.warnings.push(format!(
            "Some parts are outside the {} page. Move them or choose larger paper with the paper option.",
            papers[paper].0
        ));
    }
}

/// Applies updates and removals. Returns the connections that moved parts need back.
fn change_parts(
    sheet: &mut Sheet,
    request: &Value,
    errors: &mut Vec<String>,
) -> Result<Vec<Connect>, String> {
    let find = |sheet: &Sheet, r: &str| -> Vec<usize> {
        (0..sheet.scene.parts.len())
            .filter(|&i| sheet.scene.parts[i].reference.eq_ignore_ascii_case(r))
            .collect()
    };
    let missing = |r: &str| format!("There is no part {r} on this sheet.");
    let start = sheet.netlist()?;
    let mut gone: HashSet<String> = HashSet::new();
    let mut loose: Vec<Pt> = Vec::new();
    let mut detached: HashSet<(String, String)> = HashSet::new();
    let mut again: Vec<Connect> = Vec::new();

    let removed = strings(request, "remove");
    let mut take: Vec<usize> = Vec::new();
    for r in &removed {
        let parts = find(sheet, r);
        if parts.is_empty() {
            errors.push(missing(r));
        }
        for i in parts {
            gone.insert(sheet.scene.parts[i].uuid.clone());
            take.push(i);
        }
    }
    let mut moves: HashMap<String, (Pt, Turn)> = HashMap::new();
    for u in list(request, "update") {
        let r = st(u, "reference").unwrap_or("");
        let parts = find(sheet, r);
        if parts.is_empty() {
            errors.push(missing(r));
            continue;
        }
        let (at, turn) = match (position(u), turn_of(u)) {
            (Ok(a), Ok(t)) => (a, t),
            (Err(e), _) | (_, Err(e)) => {
                errors.push(format!("{r}: {e}"));
                continue;
            }
        };
        if at.is_none() && turn.is_none() {
            continue;
        }
        let unit = u.get("unit").and_then(Value::as_u64).unwrap_or(1) as u32;
        let Some(&i) = parts.iter().find(|&&i| sheet.scene.parts[i].unit == unit) else {
            errors.push(format!("{r} has no unit {unit} on this sheet."));
            continue;
        };
        let p = &sheet.scene.parts[i];
        moves.insert(p.uuid.clone(), (at.unwrap_or(p.at), turn.unwrap_or(p.turn)));
        take.push(i);
    }
    let mut cut_pins: Vec<PinId> = Vec::new();
    match sheet.all_pins(&strings(request, "disconnect")) {
        Ok(p) => cut_pins = p,
        Err(e) => errors.extend(e),
    }
    // Where a cut pin holds several wires together, the rest is drawn again without it.
    let hubs: Vec<Pt> = cut_pins
        .iter()
        .map(|&p| sheet.pin(p).at)
        .filter(|&at| {
            let s = &sheet.scene;
            let ends = s.wires.iter().filter(|w| w.0 == at || w.1 == at).count();
            let tagged = s.labels.iter().any(|l| l.at == at)
                || s.parts
                    .iter()
                    .any(|p| p.power && p.pins.iter().any(|q| q.at == at));
            ends > 1 || ends == 1 && tagged
        })
        .collect();
    // Remember what the moved parts were connected to.
    let groups = Groups::new(&sheet.scene, true);
    let redrawn: HashSet<usize> = cut_pins
        .iter()
        .filter(|&&p| hubs.contains(&sheet.pin(p).at))
        .map(|&p| groups.pin(p))
        .collect();
    let mut nets: BTreeMap<usize, Vec<PinId>> = BTreeMap::new();
    for (i, p) in sheet.scene.parts.iter().enumerate() {
        for k in 0..p.pins.len() {
            if !p.power && !gone.contains(&p.uuid) && !cut_pins.contains(&(i, k)) {
                nets.entry(groups.pin((i, k))).or_default().push((i, k));
            }
        }
    }
    let mut ncs: Vec<String> = Vec::new();
    let on_move: HashSet<usize> = (0..sheet.scene.parts.len())
        .filter(|&i| moves.contains_key(&sheet.scene.parts[i].uuid))
        .collect();
    let moved = |p: &PinId| on_move.contains(&p.0);
    for (g, pins) in &nets {
        let whole = redrawn.contains(g);
        if !whole && !pins.iter().any(moved) {
            continue;
        }
        let mut names = sheet.names(&groups, *g);
        if names.is_empty() {
            // A net that leaves through a sub-sheet needs a name to find it again.
            names.extend(sheet.name_sheet_pin(&groups, *g)?);
        }
        if names.is_empty() && pins.len() < 2 {
            let p = sheet.pin(pins[0]);
            if sheet.scene.no_connects.contains(&p.at) {
                ncs.push(sheet.pin_text(pins[0]));
            }
            continue;
        }
        let name = names.first().cloned();
        let drawn = name.as_ref().and_then(|n| {
            sheet
                .scene
                .parts
                .iter()
                .find(|p| p.names.as_ref() == Some(n))
                .map(|p| p.cache_key.clone())
        });
        let global = name
            .as_ref()
            .is_some_and(|n| sheet.label_kind(n) == LabelKind::Global);
        // Named nets come back together by name, so only the moved pins need drawing.
        let specs = pins
            .iter()
            .filter(|p| whole || name.is_none() || moved(p))
            .map(|p| sheet.pin_text(*p))
            .collect();
        let look = match drawn {
            Some(id) => {
                let l = sheet.symbol(&id)?;
                let dir = power_shape(&l, "", 0).0;
                Look::Power(Box::new(l), dir)
            }
            None if global => Look::Label(LabelKind::Global),
            None => Look::Auto,
        };
        again.push(Connect {
            net: name,
            pins: specs,
            look,
            flag: false,
        });
    }
    // Pull the parts out, then trim what only served them.
    for &i in &take {
        let p = &sheet.scene.parts[i];
        for pin in &p.pins {
            loose.push(pin.at);
            for r in sheet.references_of(i) {
                detached.insert((r, pin.number.clone()));
            }
        }
    }
    for &i in &take {
        sheet.scene.parts[i].pins.clear();
    }
    // Pins that get connected lose their no-connect mark.
    let mut wanted: Vec<Pt> = Vec::new();
    for c in list(request, "connect") {
        for spec in strings(c, "pins") {
            if let Ok(p) = sheet.pins(&spec) {
                wanted.extend(p.iter().map(|&x| sheet.pin(x).at));
            }
        }
    }
    sheet.scene.no_connects.retain(|p| !wanted.contains(p));
    if !errors.is_empty() {
        return Ok(Vec::new());
    }
    let cut_at: Vec<(PinId, Pt, String)> = cut_pins
        .iter()
        .map(|&p| (p, sheet.pin(p).at, sheet.pin_text(p)))
        .collect();
    let mut cut_keys: HashSet<(String, String)> = HashSet::new();
    for (p, _, _) in &cut_at {
        for r in sheet.references_of(p.0) {
            let key = (r, sheet.pin(*p).number.clone());
            cut_keys.insert(key.clone());
            detached.insert(key);
        }
    }
    // Move cut pins out of the way while trimming, then put them back.
    for (p, _, _) in &cut_at {
        sheet.scene.parts[p.0].pins[p.1].at = (i64::MIN / 4, i64::MIN / 4);
    }
    for &p in &hubs {
        let s = &mut sheet.scene;
        let at = |w: &(Pt, Pt)| w.0 == p || w.1 == p;
        loose.extend(
            s.wires
                .iter()
                .filter(|w| at(w))
                .map(|w| if w.0 == p { w.1 } else { w.0 }),
        );
        s.wires.retain(|w| !at(w));
        s.labels
            .retain(|l| l.at != p || l.kind == LabelKind::Hierarchical);
        s.parts
            .retain(|x| !(x.power && x.pins.iter().any(|q| q.at == p)));
    }
    loose.extend(cut_at.iter().map(|c| c.1));
    for p in loose {
        sheet.trim(p);
    }
    sheet.scene.parts.retain(|p| !gone.contains(&p.uuid));
    sheet.apply_cuts(&gone)?;

    // Fields, references and positions.
    let mut edits: HashMap<String, Vec<&Value>> = HashMap::new();
    for u in list(request, "update") {
        for i in find(sheet, st(u, "reference").unwrap_or("")) {
            edits
                .entry(sheet.scene.parts[i].uuid.clone())
                .or_default()
                .push(u);
        }
        if let Some(new) = st(u, "new_reference") {
            let old = st(u, "reference").unwrap_or("");
            if split_reference(new).1.is_none() || !sheet.used.insert(new.into()) {
                errors.push(format!("{old} cannot be renamed to {new:?}."));
            }
        }
    }
    let path = sheet.paths[0].clone();
    let mut failed = None;
    let scene = &sheet.scene;
    let new_text = rewrite(&sheet.text, |raw, n| {
        let Some(id) = n.value("uuid").filter(|_| n.is("symbol")) else {
            return Do::Keep;
        };
        let Some(part) = scene.parts.iter().find(|p| p.uuid == id) else {
            return Do::Keep;
        };
        let mut out = raw.to_string();
        let mut go = |r: Result<String, String>| match r {
            Ok(t) => t,
            Err(e) => {
                failed = Some(e);
                raw.to_string()
            }
        };
        for u in edits.get(id).into_iter().flatten() {
            for (key, name) in [("value", "Value"), ("footprint", "Footprint")] {
                if let Some(v) = st(u, key) {
                    out = go(set_property(&out, name, v, part.at));
                }
            }
            for (k, v) in fields_of(u) {
                out = go(set_property(&out, &k, &v, part.at));
            }
            if let Some(d) = u.get("dnp").and_then(Value::as_bool) {
                let line = format!("(dnp {})", if d { "yes" } else { "no" });
                out = go(set_child(&out, "dnp", Some(&line), "unit"));
            }
            if let Some(r) = st(u, "new_reference") {
                out = go(set_property(&out, "Reference", r, part.at));
                out = go(set_instance_reference(&out, &path, r));
            }
        }
        if let Some((at, turn)) = moves.get(id) {
            out = go(move_symbol(&out, part, *at, *turn));
        }
        if out == raw {
            Do::Keep
        } else {
            Do::Replace(out)
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    sheet.text = new_text;
    sheet.reread()?;

    // Nothing else may have come apart, and cut pins must be free.
    let now = sheet.netlist()?;
    let new = nets_by_pin(&now);
    let returning: HashSet<&str> = again
        .iter()
        .flat_map(|c| c.pins.iter().map(String::as_str))
        .collect();
    for net in &start.nets {
        let back = |x: &netlist::NetNode| {
            returning.contains(format!("{}.{}", x.reference, x.pin).as_str())
        };
        if net.nodes.iter().any(back) {
            continue;
        }
        let mut left: Vec<(&str, usize)> = net
            .nodes
            .iter()
            .filter(|x| !detached.contains(&(x.reference.clone(), x.pin.clone())))
            .filter_map(|x| {
                Some((
                    x.reference.as_str(),
                    *new.get(&(x.reference.clone(), x.pin.clone()))?,
                ))
            })
            .collect();
        left.dedup_by_key(|x| x.1);
        if left.iter().any(|x| x.1 != left[0].1) {
            sheet.warnings.push(format!(
                "Parts of {} are no longer connected to each other.",
                net.name
            ));
        }
    }
    for (_, _, name) in &cut_at {
        let (r, p) = split_pin(name)?;
        let alone = new
            .get(&(r.to_string(), p.to_string()))
            .is_none_or(|&k| now.nets[k].nodes.len() == 1 && now.nets[k].labels.is_empty());
        if !alone {
            errors.push(format!(
                "{name} could not be taken off its net without breaking other connections. Move it in KiCad instead."
            ));
        }
    }
    // The moved parts' marks and connections use any new reference.
    let renamed: HashMap<String, String> = list(request, "update")
        .iter()
        .filter_map(|u| {
            Some((
                st(u, "reference")?.to_uppercase(),
                st(u, "new_reference")?.to_string(),
            ))
        })
        .collect();
    let moving: HashSet<String> = sheet
        .scene
        .parts
        .iter()
        .enumerate()
        .filter(|(_, p)| moves.contains_key(&p.uuid))
        .flat_map(|(i, _)| sheet.references_of(i))
        .collect();
    let gone_keys = |x: &netlist::NetNode| {
        removed.iter().any(|r| r.eq_ignore_ascii_case(&x.reference))
            || cut_keys.contains(&(x.reference.clone(), x.pin.clone()))
    };
    let new_name = |r: &String| renamed.get(&r.to_uppercase()).unwrap_or(r).clone();
    for net in &start.nets {
        if net
            .nodes
            .iter()
            .any(|x| moving.contains(&new_name(&x.reference)))
        {
            let left = net.nodes.iter().filter(|x| !gone_keys(x));
            sheet.keep.push(
                left.map(|x| (new_name(&x.reference), x.pin.clone()))
                    .collect(),
            );
        }
    }
    let fix = |spec: &String| -> String {
        match spec.split_once('.') {
            Some((r, p)) => match renamed.get(&r.to_uppercase()) {
                Some(n) => format!("{n}.{p}"),
                None => spec.clone(),
            },
            None => spec.clone(),
        }
    };
    for c in &mut again {
        c.pins = c.pins.iter().map(&fix).collect();
    }
    for spec in ncs.iter().map(fix) {
        for id in sheet.pins(&spec)? {
            let at = sheet.pin(id).at;
            sheet.put_no_connect(at);
        }
    }
    Ok(again)
}

impl Sheet<'_> {
    /// Labels the sub-sheet pin on a net, with the pin's own name if that is free.
    fn name_sheet_pin(&mut self, groups: &Groups, group: usize) -> Result<Option<String>, String> {
        let s = &self.scene;
        let on_net = |p: Pt| {
            s.wires
                .iter()
                .enumerate()
                .any(|(i, w)| (w.0 == p || w.1 == p) && groups.wire(i) == group)
                || s.parts.iter().enumerate().any(|(i, x)| {
                    (0..x.pins.len()).any(|k| x.pins[k].at == p && groups.pin((i, k)) == group)
                })
        };
        let found = s.sheets.iter().find_map(|(r, pins)| {
            let (name, at) = pins.iter().find(|p| on_net(p.1))?;
            Some((*r, name.clone(), *at))
        });
        let Some((r, pin, at)) = found else {
            return Ok(None);
        };
        let taken = |n: &str| {
            s.labels.iter().any(|l| l.text == n)
                || s.parts.iter().any(|p| p.names.as_deref() == Some(n))
        };
        let mut name = pin.clone();
        let mut i = 2;
        while taken(&name) {
            name = format!("{pin}_{i}");
            i += 1;
        }
        let dir = if at.0 <= r.l {
            LEFT
        } else if at.0 >= r.r {
            RIGHT
        } else if at.1 <= r.t {
            UP
        } else {
            DOWN
        };
        let item = label_text(&name, LabelKind::Local, at, dir);
        self.text = insert(&self.text, &[item], &[])?;
        self.scene.labels.push(Tag {
            kind: LabelKind::Local,
            text: name.clone(),
            at,
            dir,
        });
        Ok(Some(name))
    }

    fn put_no_connect(&mut self, at: Pt) {
        if !self.scene.no_connects.contains(&at) {
            self.scene.no_connects.push(at);
            self.items.push(format!(
                "(no_connect (at {} {}) (uuid {}))",
                mm(at.0),
                mm(at.1),
                quote(&uuid())
            ));
        }
    }
}

/// Moves a symbol's text, taking its fields along and setting its captions again when it turns.
fn move_symbol(raw: &str, part: &Part, at: Pt, turn: Turn) -> Result<String, String> {
    let node = sexpr::parse(raw).map_err(|e| e.to_string())?;
    let by = (at.0 - part.at.0, at.1 - part.at.1);
    let mut out = String::new();
    let mut from = 0;
    let turned = turn != part.turn;
    let caps = {
        // Undo the old turn (its axes are the images of the library's), then apply the new one.
        let (ex, ey) = (part.turn.apply((1, 0)), part.turn.apply((0, 1)));
        let turn_dir = |d: Dir| turn.apply((d.0 * ex.0 + d.1 * ex.1, d.0 * ey.0 + d.1 * ey.1));
        let put = |p: Pt| {
            let (dx, dy) = turn_dir((p.0 - part.at.0, p.1 - part.at.1));
            (at.0 + dx, at.1 + dy)
        };
        let body = Rect::of(
            put((part.body.l, part.body.t)),
            put((part.body.r, part.body.b)),
        );
        let pins: Vec<Pin> = part
            .pins
            .iter()
            .map(|p| Pin {
                at: put(p.at),
                out: turn_dir(p.out),
                ..p.clone()
            })
            .collect();
        captions(
            body,
            &pins,
            &part.reference,
            node.property("Value").unwrap_or(""),
        )
    };
    for span in item_spans(raw, 0).map_err(|e| e.to_string())? {
        let item = &raw[span.clone()];
        let Ok(n) = sexpr::parse(item) else { continue };
        let new = if n.is("at") {
            let mirror = if turn.mirror_x {
                "\n\t\t(mirror x)"
            } else if turn.mirror_y {
                "\n\t\t(mirror y)"
            } else {
                ""
            };
            format!("{}{mirror}", at_text(at, turn.angle))
        } else if n.is("mirror") {
            String::new()
        } else if n.is("property") {
            let Some((x, y, a)) = n.at() else { continue };
            let key = n.arg(0).unwrap_or("");
            let caption = match key {
                "Reference" => Some(caps[0]),
                "Value" => Some(caps[1]),
                _ => None,
            };
            match caption {
                Some(c) if turned && !part.power => {
                    let angle = if turn.sideways() { 90 } else { 0 };
                    let flip = field_dir(turn, angle).1;
                    let j = if flip { -c.justify } else { c.justify };
                    let hide = n.flag("hide") || n.child("effects").is_some_and(|e| e.flag("hide"));
                    property(key, n.arg(1).unwrap_or(""), c.at, angle, j, hide)
                }
                _ => {
                    let mut moved = item.to_string();
                    for s in item_spans(item, 0).map_err(|e| e.to_string())? {
                        if sexpr::parse(&item[s.clone()]).is_ok_and(|x| x.is("at")) {
                            let p = (to_iu(x) + by.0, to_iu(y) + by.1);
                            moved.replace_range(s, &at_text(p, a.round() as i32));
                            break;
                        }
                    }
                    moved
                }
            }
        } else {
            continue;
        };
        out.push_str(&raw[from..span.start]);
        out.push_str(&new);
        from = span.end;
    }
    out.push_str(&raw[from..]);
    Ok(out)
}

/// Works out the new text of a sheet. Nothing is written here.
pub fn plan(libs: &Libraries, root: &Path, request: &Value) -> Result<Outcome, String> {
    let project = netlist::load(root)?;
    let (name, paths) = find_sheet(&project, st(request, "sheet"))?;
    let dir = root.parent().map(Path::to_path_buf).unwrap_or_default();
    let before = Files.read(&dir, &name)?;
    let file = schematic::parse_sheet(&before).map_err(|e| format!("{name}: {e}"))?;
    if file.uuid.is_empty() {
        return Err(format!(
            "{name} is from an old KiCad version. Open and save it in KiCad first."
        ));
    }
    let used = project
        .files()
        .flat_map(|(_, f)| &f.symbols)
        .flat_map(|s| {
            s.instances
                .iter()
                .map(|i| i.reference.clone())
                .chain([s.reference.clone()])
        })
        .collect();
    let scene = Scene::read(&file, &paths[0]);
    let make = || Sheet {
        libs,
        root,
        name: name.clone(),
        text: before.clone(),
        file: file.clone(),
        paths: paths.clone(),
        project: root
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        used: HashSet::clone(&used),
        scene: scene.clone(),
        items: Vec::new(),
        new_libs: BTreeMap::new(),
        keep: Vec::new(),
        warnings: Vec::new(),
        blocks: HashMap::new(),
        flags: None,
        paper_asked: false,
    };
    // Wires first. If they cannot be drawn safely, labels always can.
    match draw(make(), request, false) {
        Ok(o) => Ok(o),
        Err((e, false)) => Err(e),
        Err((first, true)) => draw(make(), request, true).map_err(|_| {
            format!("The schematic could not be drawn without changing other connections: {first}")
        }),
    }
    .map(|(text, report)| Outcome {
        file: dir.join(&name),
        before,
        text,
        report,
    })
}

type Failed = (String, bool);

/// Err carries whether drawing with labels only may still work.
fn draw(mut sheet: Sheet, request: &Value, labels_only: bool) -> Result<(String, Value), Failed> {
    let fail = |e: String| (e, false);
    let mut errors = Vec::new();
    for key in ["disconnect", "remove", "no_connect"] {
        if request.get(key).is_some_and(|v| !v.is_array()) {
            return Err(fail(format!("{key} must be a list.")));
        }
    }
    let changes = ["remove", "disconnect", "update"]
        .iter()
        .any(|k| !list(request, k).is_empty())
        || !sheet.scene.no_connects.is_empty() && !list(request, "connect").is_empty();
    let mut connects = if changes {
        change_parts(&mut sheet, request, &mut errors).map_err(fail)?
    } else {
        Vec::new()
    };
    let paper = st(request, "paper").map(str::trim);
    let paper = match paper.filter(|p| !p.is_empty()).map(read_paper) {
        Some(Err(e)) => {
            errors.push(e);
            None
        }
        p => p.and_then(Result::ok),
    };
    let adds = read_adds(&mut sheet, request, &mut errors);
    let asked = read_connects(&mut sheet, request, &mut errors);
    let own = connects.len();
    connects.extend(asked);
    if !errors.is_empty() {
        errors.dedup();
        return Err(fail(errors.join(" ")));
    }
    if let Some(p) = &paper {
        sheet.set_paper(p).map_err(fail)?;
        sheet.paper_asked = true;
        (sheet.file.paper, sheet.file.size) = (p.0.clone(), p.1);
    }
    add_parts(&mut sheet, &adds, &connects);
    for n in list(request, "notes") {
        let text = st(n, "text").unwrap_or("");
        let at = match position(n) {
            Ok(Some(p)) => p,
            Ok(None) => {
                let e = sheet
                    .scene
                    .extent()
                    .unwrap_or(Rect::at((to_iu(30.0), to_iu(40.0))));
                (
                    e.l.div_euclid(GRID) * GRID,
                    (e.t.div_euclid(GRID) - 6) * GRID,
                )
            }
            Err(e) => return Err(fail(e)),
        };
        if text.is_empty() {
            return Err(fail("A note has no text.".into()));
        }
        sheet.put_note(at, text);
    }
    sheet.flush().map_err(fail)?;
    // Every named pin has to exist before anything is drawn.
    for c in &connects {
        if let Err(e) = sheet.all_pins(&c.pins) {
            errors.extend(e);
        }
    }
    // A part without a pin means every pin of it that is still free.
    let (parts, single): (Vec<String>, Vec<String>) = strings(request, "no_connect")
        .into_iter()
        .partition(|s| !s.contains('.'));
    let mut spare: Vec<PinId> = Vec::new();
    for r in &parts {
        let found: Vec<usize> = (0..sheet.scene.parts.len())
            .filter(|&i| sheet.scene.parts[i].reference.eq_ignore_ascii_case(r))
            .collect();
        if found.is_empty() {
            errors.push(format!("There is no part {r} on this sheet."));
        }
        for i in found {
            let pins = &sheet.scene.parts[i].pins;
            spare.extend((0..pins.len()).filter(|&k| !pins[k].hidden).map(|k| (i, k)));
        }
    }
    let free = match sheet.all_pins(&single) {
        Ok(p) => p,
        Err(e) => {
            errors.extend(e);
            Vec::new()
        }
    };
    if !errors.is_empty() {
        errors.dedup();
        return Err(fail(errors.join(" ")));
    }
    let base = sheet.netlist().map_err(fail)?;
    let wires = sheet.scene.wires.len();
    // Short nets first: they have the fewest ways to go. Power symbols last.
    let mut order: Vec<usize> = (0..connects.len()).collect();
    order.sort_by_key(|&i| {
        let c = &connects[i];
        let span = sheet
            .all_pins(&c.pins)
            .ok()
            .and_then(|p| bounds(p.iter().map(|&x| Rect::at(sheet.pin(x).at))))
            .map_or(0, |r| r.width() + r.height());
        (matches!(c.look, Look::Power(..)), span)
    });
    let mut drawn: Vec<&str> = vec![""; connects.len()];
    for i in order {
        drawn[i] = sheet.connect(&connects[i], labels_only).map_err(fail)?;
    }
    let g = Groups::new(&sheet.scene, false);
    for (p, asked) in free
        .into_iter()
        .map(|p| (p, true))
        .chain(spare.into_iter().map(|p| (p, false)))
    {
        let at = sheet.pin(p).at;
        let group = g.pin(p);
        let touching = sheet
            .scene
            .parts
            .iter()
            .enumerate()
            .flat_map(|(i, x)| (0..x.pins.len()).map(move |k| (i, k)))
            .filter(|&q| sheet.pin(q).at == at)
            .count();
        let alone = touching == 1
            && !sheet
                .scene
                .wires
                .iter()
                .enumerate()
                .any(|(i, _)| g.wire(i) == group)
            && !(0..sheet.scene.labels.len()).any(|i| g.label(i) == group);
        if !alone && !asked {
            continue;
        }
        if !alone {
            return Err(fail(format!(
                "{} is connected, so it cannot be marked as not connected.",
                sheet.pin_text(p)
            )));
        }
        sheet.put_no_connect(at);
    }
    sheet.add_junctions(wires);
    sheet.flush().map_err(fail)?;
    let after = check(&sheet, &base, &connects).map_err(|e| (e, !labels_only))?;
    if labels_only {
        sheet
            .warnings
            .push("Wires would have touched other nets, so labels were used instead.".into());
    }
    if paper.is_some() {
        let (w, h) = sheet.file.size;
        let inside = Rect::of(
            (to_iu(10.0), to_iu(10.0)),
            (to_iu(w - 10.0), to_iu(h - 10.0)),
        );
        let corner = Rect {
            b: inside.b,
            ..whole_page((w, h)).1
        };
        let off = |e: Rect| {
            let out = e.l < inside.l || e.t < inside.t || e.r > inside.r || e.b > inside.b;
            out || e.hits(corner)
        };
        let shapes = sheet.file.shapes.iter().map(|&p| Rect::at(p));
        let told = sheet.warnings.iter().any(|w| w.contains("outside the"));
        if !told && sheet.scene.boxes().chain(shapes).any(off) {
            sheet.warnings.push(
                "Part of the drawing is outside the border of the new paper or under its title block."
                    .into(),
            );
        }
    }
    let ids = nets_by_pin(&after);
    for net in &sheet.keep {
        let mut on = net.iter().filter_map(|p| ids.get(p));
        let first = on.next();
        if on.any(|x| Some(x) != first) {
            let names: Vec<String> = net
                .iter()
                .take(6)
                .map(|p| format!("{}.{}", p.0, p.1))
                .collect();
            return Err((
                format!("moving would separate {}", names.join(", ")),
                !labels_only,
            ));
        }
    }
    let nets: Vec<Value> = connects
        .iter()
        .zip(&drawn)
        .skip(own)
        .map(|(c, how)| {
            let id = sheet.all_pins(&c.pins).ok().and_then(|p| {
                let key = (
                    sheet.scene.parts[p[0].0].reference.clone(),
                    sheet.pin(p[0]).number.clone(),
                );
                ids.get(&key).copied()
            });
            json!({
                "net": id.map(|i| after.nets[i].name.clone()),
                "pins_on_net": id.map(|i| after.nets[i].nodes.len()),
                "drawn_with": how,
            })
        })
        .collect();
    let added: Vec<Value> = adds
        .iter()
        .filter_map(|a| {
            let p = sheet
                .scene
                .parts
                .iter()
                .find(|p| p.reference == a.reference && p.unit == a.unit)?;
            let mut v = json!({
                "reference": p.reference, "lib_id": p.lib_id, "value": p.value,
                "x_mm": iu_to_mm(p.at.0), "y_mm": iu_to_mm(p.at.1), "rotation_deg": p.turn.angle,
            });
            if a.lib.symbol.unit_count > 1 {
                v["unit"] = json!(p.unit);
            }
            Some(v)
        })
        .collect();
    let count = |k: &str| list(request, k).len();
    let mut said = Vec::new();
    for (n, what) in [
        (count("add"), "added {} part"),
        (count("remove"), "removed {} part"),
        (count("update"), "updated {} part"),
        (count("connect"), "connected {} net"),
        (count("disconnect"), "disconnected {} pin"),
        (count("no_connect"), "marked {} pin"),
        (count("notes"), "wrote {} note"),
    ] {
        if n > 0 {
            let s = if n == 1 { "" } else { "s" };
            said.push(format!("{}{s}", what.replace("{}", &n.to_string())));
        }
    }
    if let Some(p) = &paper {
        said.push(format!("set the paper to {}", paper_name(&p.0, p.1)));
    }
    if said.is_empty() {
        return Err(fail("Nothing was asked for.".into()));
    }
    let mut summary = said.join(", ") + ".";
    summary[..1].make_ascii_uppercase();
    let report = json!({
        "summary": summary,
        "sheet": sheet.name,
        "paper": paper_name(&sheet.file.paper, sheet.file.size),
        "added": added,
        "nets": nets,
        "warnings": sheet.warnings,
    });
    Ok((sheet.text, report))
}
