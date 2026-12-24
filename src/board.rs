//! Reads a board in KiCad's `.kicad_pcb` format, as KiCad returns it over IPC
//! or as it is saved on disk.

use std::collections::{BTreeMap, HashMap};

use crate::courtyard::{self, Ring};
use crate::sexpr::{self, Node};
use crate::shape::{self, Shape};
use crate::zone::Zone;

#[derive(Debug, Clone)]
pub struct Pad {
    pub number: String,
    pub net: String,
    pub pin_type: String,
    /// Position relative to the footprint, before its rotation, in mm.
    pub local: (f64, f64),
    /// Position on the board, in mm.
    pub at: (f64, f64),
    pub size: (f64, f64),
    /// The real shape of the copper, on the board.
    pub copper: Vec<Shape>,
    /// How far the copper reaches from `at`, in mm.
    pub reach: f64,
    /// For cut corners or slanted sides, which `copper` leaves out: the part that is
    /// copper in any case.
    pub core: Option<Shape>,
    pub hole: Option<Shape>,
    /// Orientation on the board in degrees, footprint rotation included.
    pub angle: f64,
    pub layers: Vec<String>,
}

impl Pad {
    /// Distance from the pad's copper to a line segment, below zero inside it.
    pub fn distance(&self, a: (f64, f64), b: (f64, f64)) -> f64 {
        let each = self.copper.iter().map(|s| s.distance(a, b));
        each.fold(f64::MAX, f64::min)
    }

    /// Whether the pad has copper on a layer.
    pub fn on_layer(&self, layer: &str) -> bool {
        self.layers.iter().any(|l| {
            l == layer || l == "*.Cu" || (l == "F&B.Cu" && (layer == "F.Cu" || layer == "B.Cu"))
        })
    }
}

#[derive(Debug, Clone)]
pub struct Track {
    pub uuid: String,
    pub net: String,
    pub layer: String,
    pub start: (f64, f64),
    pub end: (f64, f64),
    /// A point along the curve, for an arc.
    pub mid: Option<(f64, f64)>,
    pub width: f64,
    pub locked: bool,
}

#[derive(Debug, Clone)]
pub struct Via {
    pub uuid: String,
    pub net: String,
    pub at: (f64, f64),
    pub size: f64,
    pub drill: f64,
    /// First and last layer. Empty when not given, for a via through the whole board.
    pub layers: Vec<String>,
    pub locked: bool,
}

/// Turns a footprint-local point into a board point. KiCad's Y axis points
/// down and a positive rotation turns counterclockwise on screen.
pub fn place(origin: (f64, f64), rotation_deg: f64, local: (f64, f64)) -> (f64, f64) {
    let (s, c) = rotation_deg.to_radians().sin_cos();
    let (x, y) = local;
    (origin.0 + x * c + y * s, origin.1 - x * s + y * c)
}

/// Turns a point in nanometres around a center, as KiCad does: quarter turns are exact
/// and everything else is rounded to the nearest nanometre.
pub fn turn_nm(p: (i64, i64), center: (i64, i64), degrees: f64) -> (i64, i64) {
    let (x, y) = (p.0 - center.0, p.1 - center.1);
    let angle = degrees.rem_euclid(360.0);
    let quarter = (angle / 90.0).round();
    let (x, y) = if (angle - quarter * 90.0).abs() < 1e-9 {
        match quarter as i64 % 4 {
            0 => (x, y),
            1 => (y, -x),
            2 => (-x, -y),
            _ => (-y, x),
        }
    } else {
        let (x, y) = place((0.0, 0.0), angle, (x as f64, y as f64));
        (x.round() as i64, y.round() as i64)
    };
    (center.0 + x, center.1 + y)
}

/// A text on the silkscreen.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub text: String,
    pub layer: String,
    pub at: (f64, f64),
    pub angle: f64,
    /// Letter width and height, in mm.
    pub size: (f64, f64),
    pub thickness: f64,
    /// Which way the text goes from `at`, as -1, 0 or 1 to the right and down.
    pub shift: (f64, f64),
}

impl Label {
    /// Half the width and height. Letters are at most as wide as their size.
    fn half(&self) -> (f64, f64) {
        let ink = self.thickness / 2.0;
        let lines = self.text.lines().count().max(1) as f64;
        let letters = self.text.lines().map(|l| l.chars().count()).max();
        let x = letters.unwrap_or(0) as f64 * self.size.0 / 2.0 + ink;
        (x, self.size.1 * (lines * 1.6 - 0.6) / 2.0 + ink)
    }

    /// From `at` to the middle of the text.
    fn to_middle(&self) -> (f64, f64) {
        let (x, y) = self.half();
        place((0.0, 0.0), self.angle, (self.shift.0 * x, self.shift.1 * y))
    }

    pub fn middle(&self) -> (f64, f64) {
        let d = self.to_middle();
        (self.at.0 + d.0, self.at.1 + d.1)
    }

    /// The same text, turned and with its middle at a point.
    pub fn moved(&self, middle: (f64, f64), angle: f64) -> Label {
        let mut l = Label {
            angle,
            ..self.clone()
        };
        let d = l.to_middle();
        l.at = (middle.0 - d.0, middle.1 - d.1);
        l
    }

    /// About the area the text covers.
    pub fn area(&self) -> Shape {
        let (x, y) = self.half();
        let corners = [(-x, -y), (x, -y), (x, y), (-x, y)];
        Shape {
            points: corners
                .map(|p| place(self.middle(), self.angle, p))
                .to_vec(),
            closed: true,
            filled: true,
            grow: 0.0,
        }
    }

    fn read(text: &str, node: &Node, origin: (f64, f64), rotation: f64) -> Option<Label> {
        let layer = node.value("layer").filter(|l| l.ends_with(".SilkS"))?;
        let effects = node.child("effects");
        let hidden = |n: &Node| n.flag("hide");
        if hidden(node) || effects.is_some_and(hidden) || text.trim().is_empty() {
            return None;
        }
        let (x, y, angle) = node.at()?;
        let font = effects.and_then(|e| e.child("font"));
        let (h, w) = xy(font.and_then(|f| f.child("size"))).unwrap_or((1.0, 1.0));
        let thickness = font
            .and_then(|f| f.value("thickness"))
            .and_then(|v| v.parse().ok());
        Some(Label {
            text: text.to_string(),
            layer: layer.to_string(),
            at: place(origin, rotation, (x, y)),
            angle,
            size: (w, h),
            thickness: thickness.unwrap_or(0.15),
            shift: {
                let justify = effects.and_then(|e| e.child("justify"));
                let has = |k: &str| {
                    justify.is_some_and(|j| j.as_list().iter().any(|a| a.as_atom() == Some(k)))
                };
                let way = |plus: &str, minus: &str| f64::from(has(plus)) - f64::from(has(minus));
                let across = way("left", "right");
                // `top` hangs the text below the point.
                (
                    if has("mirror") { -across } else { across },
                    way("top", "bottom"),
                )
            },
        })
    }
}

/// A silkscreen drawing or text.
#[derive(Debug, Clone)]
pub struct Silk {
    pub layer: String,
    pub shape: Shape,
}

impl Silk {
    fn read(
        item: &Node,
        origin: (f64, f64),
        rotation: f64,
        reference: &str,
        value: &str,
    ) -> Option<Silk> {
        let layer = item.value("layer").filter(|l| l.ends_with(".SilkS"))?;
        let text = match item.head()? {
            "gr_text" => item.arg(0),
            "fp_text" => item.arg(1),
            "property" => item.arg(1),
            _ => None,
        };
        let shape = match text {
            Some(t) => {
                let t = t
                    .replace("${REFERENCE}", reference)
                    .replace("${VALUE}", value);
                Label::read(&t, item, origin, rotation)?.area()
            }
            None => shape::drawn(item, origin, rotation)?,
        };
        Some(Silk {
            layer: layer.to_string(),
            shape,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Footprint {
    pub uuid: String,
    pub reference: String,
    pub value: String,
    pub footprint: String,
    pub path: String,
    pub layer: String,
    pub x: f64,
    pub y: f64,
    pub rotation: f64,
    pub smd: bool,
    pub dnp: bool,
    pub board_only: bool,
    pub exclude_from_bom: bool,
    pub locked: bool,
    pub pads: Vec<Pad>,
    /// Its reference text, if that is on the silkscreen and shown.
    pub label: Option<Label>,
    /// What it covers on the board: its pads and its outline on the fab layer. Unlike the
    /// courtyard, this leaves out room kept free, such as for an antenna.
    pub body: Option<BBox>,
    /// Its other silkscreen, on the board.
    pub silk: Vec<Silk>,
    /// Courtyard extent relative to the footprint, before rotation.
    pub courtyard: Option<BBox>,
    /// The courtyards' outlines, likewise.
    pub rings: Vec<Ring>,
}

impl Footprint {
    /// The courtyard's box on the board at a given position and rotation.
    pub fn courtyard_at(&self, at: (f64, f64), rotation: f64) -> Option<BBox> {
        let c = self.courtyard?;
        let mut out = None;
        for p in [
            (c.min_x, c.min_y),
            (c.max_x, c.min_y),
            (c.min_x, c.max_y),
            (c.max_x, c.max_y),
        ] {
            let (x, y) = place(at, rotation, p);
            BBox::add(&mut out, x, y);
        }
        out
    }

    pub fn side(&self) -> &'static str {
        if self.layer == "B.Cu" {
            "bottom"
        } else {
            "top"
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NetCopper {
    pub track_count: usize,
    pub track_length_mm: f64,
    pub via_count: usize,
    pub zone_layers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl BBox {
    pub fn add(this: &mut Option<BBox>, x: f64, y: f64) {
        let b = this.get_or_insert(BBox {
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
        });
        b.min_x = b.min_x.min(x);
        b.min_y = b.min_y.min(y);
        b.max_x = b.max_x.max(x);
        b.max_y = b.max_y.max(y);
    }
    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }
    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    /// Area shared with `other`, zero when they only touch.
    pub fn overlap(&self, other: &BBox) -> f64 {
        let w = self.max_x.min(other.max_x) - self.min_x.max(other.min_x);
        let h = self.max_y.min(other.max_y) - self.min_y.max(other.min_y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }
}

/// A drawing on Edge.Cuts that belongs to the board itself.
#[derive(Debug, Clone)]
pub struct EdgeItem {
    pub uuid: String,
    pub locked: bool,
    /// Where an open item, such as a line or arc, starts and ends.
    pub ends: Option<[(f64, f64); 2]>,
    pub extent: Option<BBox>,
}

#[derive(Debug, Clone, Default)]
pub struct Board {
    pub file_version: String,
    pub title: String,
    pub copper_layers: Vec<String>,
    pub footprints: Vec<Footprint>,
    /// The board's edge and cutouts, those of footprints included.
    pub edges: Vec<Shape>,
    /// Silkscreen that belongs to no footprint.
    pub silk: Vec<Silk>,
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub copper: BTreeMap<String, NetCopper>,
    pub track_count: usize,
    pub via_count: usize,
    pub zone_count: usize,
    pub zones: Vec<Zone>,
    pub outline: Option<BBox>,
    /// Every shape on Edge.Cuts, those of footprints included.
    pub outline_items: usize,
    pub edge_items: Vec<EdgeItem>,
}

impl Board {
    /// Whether a via reaches a layer. Blind, buried and micro vias do not reach all.
    pub fn via_on(&self, via: &Via, layer: &str) -> bool {
        let index = |l: &str| self.copper_layers.iter().position(|c| c == l);
        let ends = (via.layers.first(), via.layers.last());
        let (Some(from), Some(to)) = ends else {
            return true;
        };
        match (index(from), index(to), index(layer)) {
            (Some(a), Some(b), Some(l)) => l >= a.min(b) && l <= a.max(b),
            _ => true,
        }
    }

    /// Every net name that a pad, track, via or zone uses.
    pub fn net_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .footprints
            .iter()
            .flat_map(|f| f.pads.iter().map(|p| p.net.clone()))
            .chain(self.copper.keys().cloned())
            .filter(|n| !n.is_empty())
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

/// KiCad 9 writes `(net 3 "name")` with a table of numbers; KiCad 10 writes `(net "name")`.
fn net_name(node: &Node, table: &HashMap<String, String>) -> String {
    let Some(net) = node.child("net") else {
        return node.value("net_name").unwrap_or("").to_string();
    };
    match (net.arg(0), net.arg(1)) {
        (_, Some(name)) => name.to_string(),
        (Some(only), None) => table.get(only).cloned().unwrap_or_else(|| only.to_string()),
        _ => String::new(),
    }
}

fn start_end(node: &Node) -> Option<((f64, f64), (f64, f64))> {
    let s = node.child("start")?;
    let e = node.child("end")?;
    Some((
        (s.arg_f64(0)?, s.arg_f64(1)?),
        (e.arg_f64(0)?, e.arg_f64(1)?),
    ))
}

fn xy(node: Option<&Node>) -> Option<(f64, f64)> {
    let n = node?;
    Some((n.arg_f64(0)?, n.arg_f64(1)?))
}

pub(crate) fn courtyard(node: &Node) -> Option<BBox> {
    let mut out = None;
    for g in node
        .as_list()
        .iter()
        .filter(|n| n.head().is_some_and(|h| h.starts_with("fp_")))
    {
        if !g.value("layer").is_some_and(|l| l.ends_with(".CrtYd")) {
            continue;
        }
        if g.is("fp_circle") {
            if let (Some(c), Some(e)) = (xy(g.child("center")), xy(g.child("end"))) {
                let r = ((e.0 - c.0).powi(2) + (e.1 - c.1).powi(2)).sqrt();
                BBox::add(&mut out, c.0 - r, c.1 - r);
                BBox::add(&mut out, c.0 + r, c.1 + r);
            }
            continue;
        }
        for name in ["start", "mid", "end"] {
            if let Some((x, y)) = xy(g.child(name)) {
                BBox::add(&mut out, x, y);
            }
        }
        if let Some(pts) = g.child("pts") {
            for p in pts.children("xy") {
                if let (Some(x), Some(y)) = (p.arg_f64(0), p.arg_f64(1)) {
                    BBox::add(&mut out, x, y);
                }
            }
        }
    }
    out
}

fn footprint(node: &Node, table: &HashMap<String, String>) -> Footprint {
    let (x, y, rotation) = node.at().unwrap_or_default();
    let attr = node.child("attr");
    let has_attr =
        |name: &str| attr.is_some_and(|a| a.as_list().iter().any(|n| n.as_atom() == Some(name)));
    Footprint {
        uuid: node
            .value("uuid")
            .or_else(|| node.value("tstamp"))
            .unwrap_or("")
            .to_string(),
        reference: node
            .property("Reference")
            .or_else(|| {
                node.children("fp_text")
                    .find(|t| t.arg(0) == Some("reference"))
                    .and_then(|t| t.arg(1))
            })
            .unwrap_or("")
            .to_string(),
        value: node
            .property("Value")
            .or_else(|| {
                node.children("fp_text")
                    .find(|t| t.arg(0) == Some("value"))
                    .and_then(|t| t.arg(1))
            })
            .unwrap_or("")
            .to_string(),
        footprint: node.arg(0).unwrap_or("").to_string(),
        path: node.value("path").unwrap_or("").to_string(),
        layer: node.value("layer").unwrap_or("").to_string(),
        x,
        y,
        rotation,
        smd: has_attr("smd"),
        dnp: has_attr("dnp"),
        board_only: has_attr("board_only"),
        exclude_from_bom: has_attr("exclude_from_bom"),
        locked: node.flag("locked"),
        pads: node
            .children("pad")
            .map(|p| {
                let local = p.at().map(|(x, y, _)| (x, y)).unwrap_or_default();
                let size = xy(p.child("size")).unwrap_or_default();
                let at = place((x, y), rotation, local);
                let angle = p.at().map(|(_, _, a)| a).unwrap_or(0.0);
                let drill = p.child("drill");
                let offset = xy(drill.and_then(|d| d.child("offset"))).unwrap_or_default();
                let copper = shape::of_pad(p, place(at, angle, offset), angle, size);
                let far = |s: &Shape| {
                    let r = s.points.iter().map(|q| (q.0 - at.0).hypot(q.1 - at.1));
                    r.fold(0.0, f64::max) + s.grow
                };
                Pad {
                    number: p.arg(0).unwrap_or("").to_string(),
                    net: net_name(p, table),
                    pin_type: p.value("pintype").unwrap_or("").to_string(),
                    local,
                    at,
                    size,
                    reach: copper.iter().map(far).fold(0.0, f64::max),
                    copper,
                    core: (p.arg(2) == Some("trapezoid") || p.child("chamfer_ratio").is_some())
                        .then(|| shape::slot(place(at, angle, offset), angle, size, 0.7)),
                    hole: drill.and_then(|d| {
                        let mut sides = (0..3).filter_map(|i| d.arg_f64(i));
                        let w = sides.next()?;
                        Some(shape::slot(at, angle, (w, sides.next().unwrap_or(w)), 1.0))
                    }),
                    angle,
                    layers: atoms(p.child("layers")),
                }
            })
            .collect(),
        label: node
            .children("property")
            .find(|p| p.arg(0) == Some("Reference"))
            .and_then(|p| Label::read(p.arg(1)?, p, (x, y), rotation)),
        silk: node
            .as_list()
            .iter()
            .filter(|n| match n.head() {
                Some("property") => n.arg(0) != Some("Reference"),
                Some("fp_text") => n.arg(0) != Some("reference"),
                _ => true,
            })
            .filter_map(|n| {
                let reference = node.property("Reference").unwrap_or("");
                Silk::read(
                    n,
                    (x, y),
                    rotation,
                    reference,
                    node.property("Value").unwrap_or(""),
                )
            })
            .collect(),
        body: None,
        courtyard: courtyard(node),
        rings: courtyard::read(node),
    }
}

fn atoms(node: Option<&Node>) -> Vec<String> {
    let all = node.map_or(&[][..], |n| n.as_list()).iter().skip(1);
    all.filter_map(Node::as_atom).map(str::to_string).collect()
}

/// Centre and radius of the circle through three points. None when they lie on a line.
pub(crate) fn circle(s: (f64, f64), m: (f64, f64), e: (f64, f64)) -> Option<((f64, f64), f64)> {
    let (bx, by, cx, cy) = (m.0 - s.0, m.1 - s.1, e.0 - s.0, e.1 - s.1);
    let d = 2.0 * (bx * cy - by * cx);
    if d.abs() < 1e-9 {
        return None;
    }
    let (b, c) = (bx * bx + by * by, cx * cx + cy * cy);
    let (ux, uy) = ((cy * b - by * c) / d, (bx * c - cx * b) / d);
    Some(((s.0 + ux, s.1 + uy), ux.hypot(uy)))
}

/// The outermost points of an arc's circle that lie on the arc itself.
fn arc_extremes(s: (f64, f64), m: (f64, f64), e: (f64, f64)) -> Vec<(f64, f64)> {
    let Some(((x, y), r)) = circle(s, m, e) else {
        return Vec::new();
    };
    // The arc is the part of the circle on the middle point's side of the chord.
    let side = |p: (f64, f64)| (e.0 - s.0) * (p.1 - s.1) - (e.1 - s.1) * (p.0 - s.0);
    [(x - r, y), (x + r, y), (x, y - r), (x, y + r)]
        .into_iter()
        .filter(|p| side(*p) * side(m) > 0.0)
        .collect()
}

fn add_outline(node: &Node, outline: &mut Option<BBox>) -> bool {
    if node.value("layer") != Some("Edge.Cuts") {
        return false;
    }
    match node.head() {
        Some("gr_circle") => {
            if let Some(((cx, cy), (ex, ey))) = start_end(node).or_else(|| {
                let c = node.child("center")?;
                let e = node.child("end")?;
                Some((
                    (c.arg_f64(0)?, c.arg_f64(1)?),
                    (e.arg_f64(0)?, e.arg_f64(1)?),
                ))
            }) {
                let r = ((ex - cx).powi(2) + (ey - cy).powi(2)).sqrt();
                BBox::add(outline, cx - r, cy - r);
                BBox::add(outline, cx + r, cy + r);
            }
        }
        Some("gr_poly") | Some("gr_curve") => {
            if let Some(pts) = node.child("pts") {
                for p in pts.children("xy") {
                    if let (Some(x), Some(y)) = (p.arg_f64(0), p.arg_f64(1)) {
                        BBox::add(outline, x, y);
                    }
                }
            }
        }
        _ => {
            let points: Vec<(f64, f64)> = ["start", "mid", "end"]
                .iter()
                .filter_map(|name| node.child(name))
                .filter_map(|p| Some((p.arg_f64(0)?, p.arg_f64(1)?)))
                .collect();
            let bulge = match points[..] {
                [s, m, e] => arc_extremes(s, m, e),
                _ => Vec::new(),
            };
            for (x, y) in points.into_iter().chain(bulge) {
                BBox::add(outline, x, y);
            }
        }
    }
    true
}

pub fn parse_board(text: &str) -> Result<Board, sexpr::ParseError> {
    let root = sexpr::parse(text)?;
    if !root.is("kicad_pcb") {
        return Err(sexpr::ParseError {
            offset: 0,
            message: "not a kicad_pcb board".into(),
        });
    }
    let table: HashMap<String, String> = root
        .children("net")
        .filter_map(|n| Some((n.arg(0)?.to_string(), n.arg(1)?.to_string())))
        .collect();
    let mut b = Board {
        file_version: root.value("version").unwrap_or("").to_string(),
        title: root
            .child("title_block")
            .and_then(|t| t.value("title"))
            .unwrap_or("")
            .to_string(),
        ..Default::default()
    };
    if let Some(layers) = root.child("layers") {
        for l in layers.as_list().iter().skip(1) {
            if let (Some(name), Some(kind)) = (l.arg(0), l.arg(1)) {
                if name.ends_with(".Cu") && matches!(kind, "signal" | "power" | "mixed" | "jumper")
                {
                    b.copper_layers.push(name.to_string());
                }
            }
        }
    }
    for item in root.as_list().iter().skip(1) {
        b.silk.extend(Silk::read(item, (0.0, 0.0), 0.0, "", ""));
        let edge = |n: &Node, at, angle| {
            let on_edge = n.value("layer") == Some("Edge.Cuts");
            on_edge.then(|| shape::drawn(n, at, angle)).flatten()
        };
        b.edges.extend(edge(item, (0.0, 0.0), 0.0));
        match item.head() {
            Some("footprint") | Some("module") => {
                let mut fp = footprint(item, &table);
                let fab = item.as_list().iter().filter(|n| {
                    n.value("layer").is_some_and(|l| l.ends_with(".Fab"))
                        && n.head().is_some_and(|h| h.starts_with("fp_"))
                });
                let fab: Vec<Shape> = fab
                    .filter_map(|n| shape::drawn(n, (fp.x, fp.y), fp.rotation))
                    .collect();
                let own = item.as_list().iter();
                b.edges
                    .extend(own.filter_map(|n| edge(n, (fp.x, fp.y), fp.rotation)));
                for s in fab.iter().chain(fp.pads.iter().flat_map(|p| &p.copper)) {
                    for (x, y) in &s.points {
                        BBox::add(&mut fp.body, x - s.grow, y - s.grow);
                        BBox::add(&mut fp.body, x + s.grow, y + s.grow);
                    }
                }
                b.footprints.push(fp);
                for g in item
                    .as_list()
                    .iter()
                    .filter(|n| n.head().is_some_and(|h| h.starts_with("fp_")))
                {
                    if g.value("layer") == Some("Edge.Cuts") {
                        // Footprint outlines are relative; count them but leave the box to the board items.
                        b.outline_items += 1;
                    }
                }
            }
            Some("segment") | Some("arc") => {
                b.track_count += 1;
                let net = net_name(item, &table);
                if let Some((s, e)) = start_end(item) {
                    b.tracks.push(Track {
                        uuid: item
                            .value("uuid")
                            .or_else(|| item.value("tstamp"))
                            .unwrap_or("")
                            .to_string(),
                        net: net.clone(),
                        layer: item.value("layer").unwrap_or("").to_string(),
                        start: s,
                        end: e,
                        mid: item
                            .child("mid")
                            .and_then(|m| Some((m.arg_f64(0)?, m.arg_f64(1)?))),
                        width: item
                            .value("width")
                            .and_then(|w| w.parse().ok())
                            .unwrap_or(0.0),
                        locked: item.flag("locked"),
                    });
                }
                let c = b.copper.entry(net).or_default();
                c.track_count += 1;
                if let Some(((x1, y1), (x2, y2))) = start_end(item) {
                    // Arcs are measured as their chord, close enough for a summary.
                    c.track_length_mm += ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
                }
            }
            Some("via") => {
                b.via_count += 1;
                b.vias.push(Via {
                    uuid: item
                        .value("uuid")
                        .or_else(|| item.value("tstamp"))
                        .unwrap_or("")
                        .to_string(),
                    net: net_name(item, &table),
                    at: item.at().map(|(x, y, _)| (x, y)).unwrap_or_default(),
                    size: item
                        .value("size")
                        .and_then(|w| w.parse().ok())
                        .unwrap_or(0.0),
                    drill: item
                        .value("drill")
                        .and_then(|w| w.parse().ok())
                        .unwrap_or(0.0),
                    layers: atoms(item.child("layers")),
                    locked: item.flag("locked"),
                });
                b.copper
                    .entry(net_name(item, &table))
                    .or_default()
                    .via_count += 1;
            }
            Some("zone") => {
                b.zone_count += 1;
                let zone = Zone::read(item, net_name(item, &table), &b.copper_layers);
                b.copper
                    .entry(zone.net.clone())
                    .or_default()
                    .zone_layers
                    .extend(zone.layers.iter().cloned());
                b.zones.push(zone);
            }
            Some(h) if h.starts_with("gr_") && add_outline(item, &mut b.outline) => {
                b.outline_items += 1;
                let mut extent = None;
                add_outline(item, &mut extent);
                let ends = match h {
                    "gr_line" | "gr_arc" => start_end(item).map(|(s, e)| [s, e]),
                    "gr_curve" => item.child("pts").and_then(|p| {
                        let at = |n: &Node| Some((n.arg_f64(0)?, n.arg_f64(1)?));
                        let points: Vec<_> = p.children("xy").filter_map(at).collect();
                        Some([*points.first()?, *points.last()?])
                    }),
                    _ => None,
                };
                b.edge_items.push(EdgeItem {
                    uuid: item
                        .value("uuid")
                        .or_else(|| item.value("tstamp"))
                        .unwrap_or("")
                        .to_string(),
                    locked: item.flag("locked"),
                    ends,
                    extent,
                });
            }
            _ => {}
        }
    }
    b.copper.remove("");
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_are_exact_or_rounded() {
        let (p, c) = ((1_237_258, 522_500), (1_000_000, 0));
        assert_eq!(turn_nm(p, c, 180.0), (762_742, -522_500));
        assert_eq!(turn_nm(p, c, 90.0), (1_522_500, -237_258));
        assert_eq!(turn_nm(p, c, -90.0), (477_500, 237_258));
        assert_eq!(turn_nm(p, c, 360.0), p);
        // Off the quarter turns it agrees with `place` to the nearest nanometre.
        let at = place((1e6, 0.0), 30.0, (237_258.0, 522_500.0));
        assert_eq!(
            turn_nm(p, c, 30.0),
            (at.0.round() as i64, at.1.round() as i64)
        );
    }

    #[test]
    fn outline_measures_how_far_arcs_reach() {
        // Three quarters of a circle of radius 5 around 10, 10: it reaches left, up and right.
        let r = 5.0 / 2f64.sqrt();
        let text = format!(
            r#"(kicad_pcb (gr_arc (start {a} {b}) (mid 10 5) (end {b} {b}) (layer "Edge.Cuts") (uuid "a")))"#,
            a = 10.0 - r,
            b = 10.0 + r
        );
        let o = parse_board(&text).unwrap().outline.unwrap();
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(near(o.min_x, 5.0) && near(o.max_x, 15.0) && near(o.min_y, 5.0));
        assert!(near(o.max_y, 10.0 + r), "{o:?}");
    }

    const V10: &str = r#"(kicad_pcb (version 20260101)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
      (footprint "R:R_0603" (layer "F.Cu") (at 10 20 90)
        (property "Reference" "R1") (property "Value" "10k") (path "/abc") (attr smd)
        (pad "1" smd rect (at 0 0) (net "VCC")) (pad "2" smd rect (at 1 0) (net "GND")))
      (segment (start 0 0) (end 3 4) (width 0.2) (layer "F.Cu") (net "VCC"))
      (via (at 3 4) (net "VCC"))
      (zone (net "GND") (layer "B.Cu"))
      (gr_rect (start 0 0) (end 50 30) (layer "Edge.Cuts")))"#;

    #[test]
    fn reads_kicad_10_board() {
        let b = parse_board(V10).unwrap();
        assert_eq!(b.copper_layers, vec!["F.Cu", "B.Cu"]);
        let r1 = &b.footprints[0];
        assert_eq!(
            (r1.reference.as_str(), r1.value.as_str(), r1.path.as_str()),
            ("R1", "10k", "/abc")
        );
        assert!(r1.smd);
        assert_eq!(r1.rotation, 90.0);
        assert_eq!(r1.pads[1].net, "GND");
        assert_eq!(b.copper["VCC"].track_count, 1);
        assert!((b.copper["VCC"].track_length_mm - 5.0).abs() < 1e-9);
        assert_eq!(b.copper["VCC"].via_count, 1);
        assert_eq!(b.copper["GND"].zone_layers, vec!["B.Cu"]);
        let o = b.outline.unwrap();
        assert_eq!((o.width(), o.height()), (50.0, 30.0));
    }

    #[test]
    fn reads_kicad_9_net_table() {
        let b = parse_board(
            r#"(kicad_pcb (version 20241229) (net 0 "") (net 1 "VCC")
              (footprint "x" (layer "F.Cu") (at 0 0) (property "Reference" "U1") (pad "1" smd rect (net 1 "VCC")))
              (segment (start 0 0) (end 1 0) (net 1)))"#,
        )
        .unwrap();
        assert_eq!(b.footprints[0].pads[0].net, "VCC");
        assert_eq!(b.copper["VCC"].track_count, 1);
    }
}
