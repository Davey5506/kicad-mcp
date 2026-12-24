//! The geometry of one schematic sheet: where parts, pins, wires and texts
//! are and what is connected to what on that sheet.

use std::collections::HashMap;

use crate::schematic::{orient, LabelKind, LibSymbol, Pt, SheetFile, Symbol, Text};

/// KiCad's usual schematic grid, 1.27 mm, in 100 nm.
pub const GRID: i64 = 12_700;
/// Width of one character and height of a line of KiCad's standard 1.27 mm text.
const CHAR: i64 = 12_000;
const LINE: i64 = 17_000;

/// A direction on the sheet, Y down.
pub type Dir = (i64, i64);
pub const RIGHT: Dir = (1, 0);
pub const LEFT: Dir = (-1, 0);
pub const UP: Dir = (0, -1);
pub const DOWN: Dir = (0, 1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub l: i64,
    pub t: i64,
    pub r: i64,
    pub b: i64,
}

impl Rect {
    pub fn at(p: Pt) -> Rect {
        Rect {
            l: p.0,
            t: p.1,
            r: p.0,
            b: p.1,
        }
    }
    pub fn of(a: Pt, b: Pt) -> Rect {
        Rect::at(a).with(b)
    }
    pub fn with(self, p: Pt) -> Rect {
        self.union(Rect::at(p))
    }
    pub fn union(self, o: Rect) -> Rect {
        Rect {
            l: self.l.min(o.l),
            t: self.t.min(o.t),
            r: self.r.max(o.r),
            b: self.b.max(o.b),
        }
    }
    pub fn grow(self, by: i64) -> Rect {
        Rect {
            l: self.l - by,
            t: self.t - by,
            r: self.r + by,
            b: self.b + by,
        }
    }
    pub fn shift(self, (dx, dy): Pt) -> Rect {
        Rect {
            l: self.l + dx,
            t: self.t + dy,
            r: self.r + dx,
            b: self.b + dy,
        }
    }
    /// True when the insides overlap; touching edges do not count.
    pub fn hits(self, o: Rect) -> bool {
        self.l < o.r && o.l < self.r && self.t < o.b && o.t < self.b
    }
    pub fn contains(self, p: Pt) -> bool {
        p.0 >= self.l && p.0 <= self.r && p.1 >= self.t && p.1 <= self.b
    }
    pub fn center(self) -> Pt {
        ((self.l + self.r) / 2, (self.t + self.b) / 2)
    }
    pub fn width(self) -> i64 {
        self.r - self.l
    }
    pub fn height(self) -> i64 {
        self.b - self.t
    }
}

pub fn bounds(rects: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    rects.into_iter().reduce(Rect::union)
}

/// Rotation and mirroring of a symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Turn {
    pub angle: i32,
    pub mirror_x: bool,
    pub mirror_y: bool,
}

impl Turn {
    pub fn apply(self, p: Pt) -> Pt {
        orient(p, self.angle, self.mirror_x, self.mirror_y)
    }
    pub fn sideways(self) -> bool {
        self.angle.rem_euclid(180) == 90
    }
}

#[derive(Debug, Clone)]
pub struct Pin {
    pub number: String,
    pub name: String,
    pub kind: String,
    pub hidden: bool,
    pub at: Pt,
    /// Which way a wire leaves the pin.
    pub out: Dir,
    pub length: i64,
}

impl Pin {
    /// Where the pin meets the body.
    pub fn root(&self) -> Pt {
        (
            self.at.0 - self.out.0 * self.length,
            self.at.1 - self.out.1 * self.length,
        )
    }
}

/// Pins and drawn body of one unit of a symbol placed on a sheet.
pub fn shape_at(lib: &LibSymbol, unit: u32, style: u32, at: Pt, turn: Turn) -> (Vec<Pin>, Rect) {
    let place = |p: Pt| {
        let (dx, dy) = turn.apply(p);
        (at.0 + dx, at.1 + dy)
    };
    let pins: Vec<Pin> = lib
        .pins_for(unit, style)
        .map(|p| {
            // The library angle points at the body; wires leave the other way.
            let out = match p.angle.rem_euclid(360) {
                90 => (0, -1),
                180 => (1, 0),
                270 => (0, 1),
                _ => (-1, 0),
            };
            Pin {
                number: p.number.clone(),
                name: p.name.clone(),
                kind: p.kind.clone(),
                hidden: p.hidden,
                at: place(p.at),
                out: turn.apply(out),
                length: p.length,
            }
        })
        .collect();
    let shapes = lib
        .shapes
        .iter()
        .filter(|s| (s.unit == 0 || s.unit == unit) && (s.body_style == 0 || s.body_style == style))
        .map(|s| Rect::of(place(s.min), place(s.max)));
    let body = bounds(shapes)
        .or_else(|| bounds(pins.iter().map(|p| Rect::at(p.root()))))
        .unwrap_or(Rect::at(at));
    (pins, body)
}

/// The box of a line of text that starts at `at` and runs in `dir`, centred across it.
pub fn text_rect(at: Pt, text: &str, dir: Dir, centred: bool) -> Rect {
    let w = text
        .lines()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0)
        .max(1) as i64
        * CHAR;
    let h = text.lines().count().max(1) as i64 * LINE;
    let (from, to) = if centred { (-w / 2, w / 2) } else { (0, w) };
    let (a, b) = (
        (at.0 + dir.0 * from, at.1 + dir.1 * from),
        (at.0 + dir.0 * to, at.1 + dir.1 * to),
    );
    let mut r = Rect::of(a, b);
    if dir.0 != 0 {
        r.t -= h / 2;
        r.b += h / 2;
    } else {
        r.l -= h / 2;
        r.r += h / 2;
    }
    r
}

/// The box of free text on a sheet.
pub fn note_rect(t: &Text) -> Rect {
    let (dir, back) = match t.angle.rem_euclid(360) {
        90 | 270 => (UP, DOWN),
        _ => (RIGHT, LEFT),
    };
    let way = if t.justify < 0 { back } else { dir };
    let r = text_rect(t.at, &t.text, way, t.justify == 0);
    let far = |v: i64, from: i64| from + ((v - from) as f64 * t.scale) as i64;
    let r = Rect {
        l: far(r.l, t.at.0),
        t: far(r.t, t.at.1),
        r: far(r.r, t.at.0),
        b: far(r.b, t.at.1),
    };
    let side = i64::from(t.vertical);
    if dir == UP {
        r.shift((side * r.width() / 2, 0))
    } else {
        r.shift((0, side * r.height() / 2))
    }
}

/// Which way text stored with `angle` runs once its symbol is turned, and
/// whether KiCad swaps left and right justification to keep it readable.
pub fn field_dir(turn: Turn, angle: i32) -> (Dir, bool) {
    let local = if angle.rem_euclid(180) == 90 {
        (0, 1)
    } else {
        (1, 0)
    };
    match turn.apply(local) {
        (x, 0) => (RIGHT, x < 0),
        (_, y) => (UP, y > 0),
    }
}

#[derive(Debug, Clone)]
pub struct Part {
    pub uuid: String,
    pub reference: String,
    pub value: String,
    pub lib_id: String,
    pub cache_key: String,
    pub unit: u32,
    pub at: Pt,
    pub turn: Turn,
    pub power: bool,
    /// The net a power symbol names.
    pub names: Option<String>,
    pub pins: Vec<Pin>,
    pub body: Rect,
    pub texts: Vec<Rect>,
}

impl Part {
    /// Body and pins.
    pub fn extent(&self) -> Rect {
        self.pins.iter().fold(self.body, |r, p| r.with(p.at))
    }
    pub fn full(&self) -> Rect {
        self.texts.iter().fold(self.extent(), |r, t| r.union(*t))
    }
}

/// The net named by a power symbol: its value, when it has a power input pin.
pub fn power_name(lib: &LibSymbol, value: &str) -> Option<String> {
    (lib.power && lib.pins.iter().any(|p| p.kind == "power_in")).then(|| value.to_string())
}

fn part(s: &Symbol, lib: &LibSymbol, path: &str) -> Part {
    let instance = s.instances.iter().find(|i| i.path == path);
    let unit = instance.map_or(s.unit, |i| i.unit);
    let turn = Turn {
        angle: s.angle,
        mirror_x: s.mirror_x,
        mirror_y: s.mirror_y,
    };
    let (pins, body) = shape_at(lib, unit, s.body_style, s.at, turn);
    let texts = s
        .texts
        .iter()
        .map(|t| {
            let (dir, flipped) = field_dir(turn, t.angle);
            match if flipped { -t.justify } else { t.justify } {
                0 => text_rect(t.at, &t.text, dir, true),
                1 => text_rect(t.at, &t.text, dir, false),
                _ => text_rect(t.at, &t.text, (-dir.0, -dir.1), false),
            }
        })
        .collect();
    Part {
        uuid: s.uuid.clone(),
        reference: instance.map_or(&s.reference, |i| &i.reference).clone(),
        value: s.value.clone(),
        lib_id: s.lib_id.clone(),
        cache_key: s.cache_key().to_string(),
        unit,
        at: s.at,
        turn,
        power: lib.power,
        names: power_name(lib, &s.value),
        pins,
        body,
        texts,
    }
}

#[derive(Debug, Clone)]
pub struct Tag {
    pub kind: LabelKind,
    pub text: String,
    pub at: Pt,
    /// The way the text runs from its anchor.
    pub dir: Dir,
}

impl Tag {
    pub fn rect(&self) -> Rect {
        let mut r = text_rect(self.at, &self.text, self.dir, false);
        if self.kind == LabelKind::Local {
            // Local labels sit on top of their wire.
            let up = LINE / 2 + 2_000;
            return if self.dir.0 != 0 {
                r.shift((0, -up))
            } else {
                r.shift((-up, 0))
            };
        }
        // Global and hierarchical labels have an outline around the text.
        let extra = 2 * CHAR + CHAR / 2;
        r = r.with((r.l, r.t)).with((
            self.at.0 + self.dir.0 * extra + self.dir.0 * r.width(),
            self.at.1 + self.dir.1 * extra + self.dir.1 * r.height(),
        ));
        r
    }
}

pub fn label_dir(angle: i32) -> Dir {
    match angle.rem_euclid(360) {
        90 => UP,
        180 => LEFT,
        270 => DOWN,
        _ => RIGHT,
    }
}

pub fn dir_angle(d: Dir) -> i32 {
    match d {
        UP => 90,
        LEFT => 180,
        DOWN => 270,
        _ => 0,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Scene {
    pub parts: Vec<Part>,
    pub wires: Vec<(Pt, Pt)>,
    pub buses: Vec<(Pt, Pt)>,
    pub junctions: Vec<Pt>,
    pub no_connects: Vec<Pt>,
    pub labels: Vec<Tag>,
    /// Sub-sheet boxes with their pins.
    pub sheets: Vec<(Rect, Vec<(String, Pt)>)>,
    pub notes: Vec<Rect>,
}

impl Scene {
    /// Reads a sheet as the instance at `path` shows it.
    pub fn read(file: &SheetFile, path: &str) -> Scene {
        Scene {
            parts: file
                .symbols
                .iter()
                .filter_map(|s| Some(part(s, file.lib_symbols.get(s.cache_key())?, path)))
                .collect(),
            wires: file.wires.clone(),
            buses: file.buses.clone(),
            junctions: file.junctions.clone(),
            no_connects: file.no_connects.clone(),
            labels: file
                .labels
                .iter()
                .map(|l| Tag {
                    kind: l.kind,
                    text: l.text.clone(),
                    at: l.at,
                    dir: label_dir(l.angle),
                })
                .collect(),
            sheets: file
                .sheets
                .iter()
                .map(|s| {
                    (
                        Rect::of(s.at, (s.at.0 + s.size.0, s.at.1 + s.size.1)),
                        s.pins.iter().map(|p| (p.name.clone(), p.at)).collect(),
                    )
                })
                .collect(),
            notes: file.texts.iter().map(note_rect).collect(),
        }
    }

    /// The box around everything drawn.
    pub fn extent(&self) -> Option<Rect> {
        bounds(
            self.parts
                .iter()
                .map(Part::full)
                .chain(
                    self.wires
                        .iter()
                        .chain(&self.buses)
                        .map(|w| Rect::of(w.0, w.1)),
                )
                .chain(self.labels.iter().map(Tag::rect))
                .chain(self.sheets.iter().map(|s| s.0))
                .chain(self.notes.iter().copied()),
        )
    }
}

pub fn on_segment(p: Pt, (a, b): (Pt, Pt)) -> bool {
    let cross =
        (b.0 - a.0) as i128 * (p.1 - a.1) as i128 - (b.1 - a.1) as i128 * (p.0 - a.0) as i128;
    cross == 0 && Rect::of(a, b).contains(p)
}

/// Which items of a sheet are connected.
pub struct Groups {
    parent: Vec<usize>,
    pins: Vec<Vec<usize>>,
    wires: Vec<usize>,
    labels: Vec<usize>,
}

impl Groups {
    /// Follows wires only, or with `by_name` also equal labels and power symbols.
    pub fn new(s: &Scene, by_name: bool) -> Groups {
        let mut g = Groups {
            parent: Vec::new(),
            pins: Vec::new(),
            wires: Vec::new(),
            labels: Vec::new(),
        };
        let mut points: HashMap<Pt, usize> = HashMap::new();
        for w in &s.wires {
            let id = g.add();
            g.wires.push(id);
            for p in [w.0, w.1] {
                let e = *points.entry(p).or_insert_with(|| g.add());
                g.join(e, id);
            }
        }
        // Wire ends, labels and junctions join a wire anywhere along it.
        let mut taps: Vec<Pt> = points.keys().copied().collect();
        for l in &s.labels {
            let e = *points.entry(l.at).or_insert_with(|| g.add());
            g.labels.push(e);
            taps.push(l.at);
        }
        for &j in &s.junctions {
            points.entry(j).or_insert_with(|| g.add());
            taps.push(j);
        }
        for part in &s.parts {
            let ids = part
                .pins
                .iter()
                .map(|p| *points.entry(p.at).or_insert_with(|| g.add()))
                .collect();
            g.pins.push(ids);
        }
        for p in taps {
            for (i, w) in s.wires.iter().enumerate() {
                if on_segment(p, *w) {
                    let (a, b) = (points[&p], g.wires[i]);
                    g.join(a, b);
                }
            }
        }
        if by_name {
            let mut names: HashMap<(bool, &str), usize> = HashMap::new();
            for (i, l) in s.labels.iter().enumerate() {
                let id = g.labels[i];
                let first = *names
                    .entry((l.kind == LabelKind::Global, &l.text))
                    .or_insert(id);
                g.join(first, id);
            }
            for (i, part) in s.parts.iter().enumerate() {
                if let Some(n) = &part.names {
                    for (k, pin) in part.pins.iter().enumerate() {
                        if pin.kind == "power_in" {
                            let id = g.pins[i][k];
                            let first = *names.entry((true, n)).or_insert(id);
                            g.join(first, id);
                        }
                    }
                }
            }
        }
        g
    }

    fn add(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.parent.len() - 1
    }
    fn find(&self, mut x: usize) -> usize {
        while self.parent[x] != x {
            x = self.parent[x];
        }
        x
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.parent[a.max(b)] = a.min(b);
    }
    pub fn pin(&self, (part, pin): (usize, usize)) -> usize {
        self.find(self.pins[part][pin])
    }
    pub fn wire(&self, i: usize) -> usize {
        self.find(self.wires[i])
    }
    pub fn label_count(&self) -> usize {
        self.labels.len()
    }

    pub fn label(&self, i: usize) -> usize {
        self.find(self.labels[i])
    }
}
