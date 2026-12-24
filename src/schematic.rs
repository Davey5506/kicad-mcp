//! Reads `.kicad_sch` files into plain data.

use std::collections::HashMap;

use crate::sexpr::{self, Node};

/// A schematic coordinate in KiCad's internal unit, 100 nm.
pub type Pt = (i64, i64);

pub fn to_iu(mm: f64) -> i64 {
    (mm * 10_000.0).round() as i64
}

pub fn iu_to_mm(iu: i64) -> f64 {
    iu as f64 / 10_000.0
}

#[derive(Debug, Clone)]
pub struct LibPin {
    pub number: String,
    pub name: String,
    pub kind: String,
    pub hidden: bool,
    /// Connection point in library coordinates (Y up), in 100 nm.
    pub at: Pt,
    /// 0 means the pin belongs to every unit.
    pub unit: u32,
    /// 0 means the pin belongs to every body style.
    pub body_style: u32,
    /// Direction from the connection point towards the body, in degrees.
    pub angle: i32,
    pub length: i64,
}

/// The extent of the shapes drawn for one unit, in library coordinates.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub unit: u32,
    pub body_style: u32,
    pub min: Pt,
    pub max: Pt,
}

#[derive(Debug, Clone, Default)]
pub struct LibSymbol {
    pub power: bool,
    /// KiCad 10 power symbols can be local to one sheet.
    pub power_local: bool,
    pub unit_count: u32,
    pub pins: Vec<LibPin>,
    pub shapes: Vec<Shape>,
}

/// Turns a library point (Y up) into an offset on the sheet (Y down).
pub fn orient((x, y): Pt, angle: i32, mirror_x: bool, mirror_y: bool) -> Pt {
    let (mut dx, mut dy) = (x, -y);
    // Positive angles turn counterclockwise on screen.
    (dx, dy) = match angle.rem_euclid(360) {
        90 => (dy, -dx),
        180 => (-dx, -dy),
        270 => (-dy, dx),
        _ => (dx, dy),
    };
    if mirror_x {
        dy = -dy;
    }
    if mirror_y {
        dx = -dx;
    }
    (dx, dy)
}

impl LibSymbol {
    pub fn pins_for(&self, unit: u32, body_style: u32) -> impl Iterator<Item = &LibPin> {
        self.pins.iter().filter(move |p| {
            (p.unit == 0 || p.unit == unit) && (p.body_style == 0 || p.body_style == body_style)
        })
    }
}

#[derive(Debug, Clone)]
pub struct Instance {
    /// Sheet path of uuids, such as `/root-uuid/sheet-uuid`.
    pub path: String,
    pub reference: String,
    pub unit: u32,
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub uuid: String,
    pub lib_id: String,
    /// Key into the sheet's library cache when it differs from `lib_id`.
    pub lib_name: Option<String>,
    pub at: Pt,
    pub angle: i32,
    pub mirror_x: bool,
    pub mirror_y: bool,
    pub unit: u32,
    pub body_style: u32,
    pub reference: String,
    pub value: String,
    pub footprint: String,
    pub fields: Vec<(String, String)>,
    pub in_bom: bool,
    pub on_board: bool,
    pub dnp: bool,
    pub instances: Vec<Instance>,
    /// The visible fields.
    pub texts: Vec<FieldText>,
}

#[derive(Debug, Clone)]
pub struct FieldText {
    pub at: Pt,
    pub text: String,
    /// As stored, before the symbol's own rotation is applied.
    pub angle: i32,
    /// -1 for right, 0 for centred and 1 for left justified, as stored.
    pub justify: i32,
}

impl Symbol {
    pub fn cache_key(&self) -> &str {
        self.lib_name.as_deref().unwrap_or(&self.lib_id)
    }

    /// Maps a library point (Y up) to a sheet point (Y down).
    pub fn transform(&self, p: Pt) -> Pt {
        let (dx, dy) = orient(p, self.angle, self.mirror_x, self.mirror_y);
        (self.at.0 + dx, self.at.1 + dy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LabelKind {
    Local,
    Global,
    Hierarchical,
}

#[derive(Debug, Clone)]
pub struct Label {
    pub kind: LabelKind,
    pub text: String,
    pub at: Pt,
    pub angle: i32,
}

#[derive(Debug, Clone)]
pub struct SheetPin {
    pub name: String,
    pub at: Pt,
}

#[derive(Debug, Clone)]
pub struct SheetRef {
    pub uuid: String,
    pub name: String,
    pub file: String,
    pub pins: Vec<SheetPin>,
    pub at: Pt,
    pub size: Pt,
}

#[derive(Debug, Clone, Default)]
pub struct SheetFile {
    pub uuid: String,
    pub version: String,
    pub title: String,
    pub paper: String,
    /// Whether the file says so. Without it, KiCad takes A4.
    pub paper_named: bool,
    /// Width and height in mm.
    pub size: (f64, f64),
    pub lib_symbols: HashMap<String, LibSymbol>,
    pub symbols: Vec<Symbol>,
    pub wires: Vec<(Pt, Pt)>,
    pub junctions: Vec<Pt>,
    pub no_connects: Vec<Pt>,
    pub labels: Vec<Label>,
    pub sheets: Vec<SheetRef>,
    pub buses: Vec<(Pt, Pt)>,
    /// The short diagonals between a bus and a wire, as their two ends.
    pub bus_entries: Vec<(Pt, Pt)>,
    pub bus_aliases: HashMap<String, Vec<String>>,
    pub texts: Vec<Text>,
    /// Points of pictures, drawn shapes, text boxes and tables, which are only read for
    /// where they are.
    pub shapes: Vec<Pt>,
}

/// Paper sizes in mm, landscape. Within each series the smallest comes first.
pub const PAPERS: [&[(&str, f64, f64)]; 3] = [
    &[
        ("A5", 210.0, 148.0),
        ("A4", 297.0, 210.0),
        ("A3", 420.0, 297.0),
        ("A2", 594.0, 420.0),
        ("A1", 841.0, 594.0),
        ("A0", 1189.0, 841.0),
    ],
    &[
        ("A", 279.4, 215.9),
        ("B", 431.8, 279.4),
        ("C", 558.8, 431.8),
        ("D", 863.6, 558.8),
        ("E", 1117.6, 863.6),
    ],
    &[
        ("USLetter", 279.4, 215.9),
        ("USLegal", 355.6, 215.9),
        ("USLedger", 431.8, 279.4),
    ],
];

/// Width and height of the page in mm, turned or of its own size if the sheet says so.
fn paper_size(paper: Option<&Node>) -> (f64, f64) {
    let name = paper.and_then(|p| p.arg(0)).unwrap_or("A4");
    let known = PAPERS.iter().copied().flatten().find(|p| p.0 == name);
    let own = || Some((paper?.arg_f64(1)?, paper?.arg_f64(2)?));
    let (w, h) = match known {
        Some(p) => (p.1, p.2),
        None => own().unwrap_or((297.0, 210.0)),
    };
    let portrait =
        paper.is_some_and(|p| p.as_list().iter().any(|a| a.as_atom() == Some("portrait")));
    if portrait {
        (h, w)
    } else {
        (w, h)
    }
}

/// Collects every point in a drawn item, with the far corner of those that have a size.
fn drawn_points(node: &Node, out: &mut Vec<Pt>) {
    if let (Some((x, y, _)), Some(size)) = (node.at(), node.child("size")) {
        let (w, h) = (size.arg_f64(0), size.arg_f64(1));
        out.push((to_iu(x + w.unwrap_or(0.0)), to_iu(y + h.unwrap_or(0.0))));
    }
    let round = node.child("center").and_then(xy).zip(node.child("radius"));
    if let Some((c, r)) = round {
        let r = to_iu(r.arg_f64(0).unwrap_or(0.0));
        out.extend([(c.0 - r, c.1 - r), (c.0 + r, c.1 + r)]);
    }
    for item in node.as_list() {
        match item.head() {
            Some("at" | "start" | "mid" | "end" | "center" | "xy") => out.extend(xy(item)),
            Some("effects" | "stroke" | "fill" | "data") | None => {}
            Some(_) => drawn_points(item, out),
        }
    }
}

/// Free text on a sheet.
#[derive(Debug, Clone)]
pub struct Text {
    pub text: String,
    pub at: Pt,
    pub angle: i32,
    /// -1 right, 0 centred, 1 left justified.
    pub justify: i32,
    /// -1 with the text above its position, 0 centred, 1 below.
    pub vertical: i32,
    /// Letter height over the usual 1.27 mm.
    pub scale: f64,
}

fn pt(node: &Node) -> Option<Pt> {
    let (x, y, _) = node.at()?;
    Some((to_iu(x), to_iu(y)))
}

fn xy(node: &Node) -> Option<Pt> {
    Some((to_iu(node.arg_f64(0)?), to_iu(node.arg_f64(1)?)))
}

fn parse_unit_suffix(name: &str) -> (u32, u32) {
    // Sub-symbols are named NAME_unit_bodystyle.
    let mut parts = name.rsplitn(3, '_');
    let style = parts.next().and_then(|s| s.parse().ok());
    let unit = parts.next().and_then(|s| s.parse().ok());
    match (unit, style) {
        (Some(u), Some(s)) => (u, s),
        _ => (0, 0),
    }
}

fn lib_pin(node: &Node, unit: u32, body_style: u32) -> Option<LibPin> {
    let (x, y, angle) = node.at()?;
    Some(LibPin {
        number: node.value("number").unwrap_or("").to_string(),
        name: node.value("name").unwrap_or("").to_string(),
        kind: node.arg(0).unwrap_or("unspecified").to_string(),
        hidden: node.flag("hide"),
        at: (to_iu(x), to_iu(y)),
        unit,
        body_style,
        angle: angle.round() as i32,
        length: node
            .child("length")
            .and_then(|l| l.arg_f64(0))
            .map_or(0, to_iu),
    })
}

/// The points that bound a drawn shape. Text is left out: its size depends on the font.
fn shape_points(node: &Node, out: &mut Vec<Pt>) {
    match node.head() {
        Some("rectangle" | "arc") => {
            for k in ["start", "mid", "end"] {
                out.extend(node.child(k).and_then(xy));
            }
        }
        Some("circle") => {
            let r = node
                .child("radius")
                .and_then(|r| r.arg_f64(0))
                .map_or(0, to_iu);
            if let Some((x, y)) = node.child("center").and_then(xy) {
                out.extend([(x - r, y - r), (x + r, y + r)]);
            }
        }
        Some("polyline" | "bezier") => {
            if let Some(pts) = node.child("pts") {
                out.extend(pts.children("xy").filter_map(xy));
            }
        }
        _ => {}
    }
}

fn shape(node: &Node, unit: u32, body_style: u32) -> Option<Shape> {
    let mut pts = Vec::new();
    for item in node.as_list() {
        shape_points(item, &mut pts);
    }
    Some(Shape {
        unit,
        body_style,
        min: (
            pts.iter().map(|p| p.0).min()?,
            pts.iter().map(|p| p.1).min()?,
        ),
        max: (
            pts.iter().map(|p| p.0).max()?,
            pts.iter().map(|p| p.1).max()?,
        ),
    })
}

pub fn lib_symbol(node: &Node) -> LibSymbol {
    let power = node.child("power");
    let mut sym = LibSymbol {
        power: power.is_some(),
        power_local: power.and_then(|p| p.arg(0)) == Some("local"),
        unit_count: 1,
        pins: Vec::new(),
        shapes: shape(node, 0, 0).into_iter().collect(),
    };
    for pin in node.children("pin") {
        sym.pins.extend(lib_pin(pin, 0, 0));
    }
    for sub in node.children("symbol") {
        let (unit, style) = parse_unit_suffix(sub.arg(0).unwrap_or(""));
        sym.unit_count = sym.unit_count.max(unit);
        sym.shapes.extend(shape(sub, unit, style));
        for pin in sub.children("pin") {
            sym.pins.extend(lib_pin(pin, unit, style));
        }
    }
    sym
}

fn symbol(node: &Node) -> Option<Symbol> {
    let (x, y, angle) = node.at()?;
    let mirror = node.value("mirror");
    let mut instances = Vec::new();
    if let Some(inst) = node.child("instances") {
        for project in inst.children("project") {
            for path in project.children("path") {
                instances.push(Instance {
                    path: path.arg(0).unwrap_or("").to_string(),
                    reference: path.value("reference").unwrap_or("").to_string(),
                    unit: path.value("unit").and_then(|u| u.parse().ok()).unwrap_or(1),
                });
            }
        }
    }
    let fields = node
        .children("property")
        .filter_map(|p| Some((p.arg(0)?.to_string(), p.arg(1)?.to_string())))
        .collect();
    let texts = node
        .children("property")
        .filter(|p| !p.flag("hide") && !p.child("effects").is_some_and(|e| e.flag("hide")))
        .filter_map(|p| {
            let text = p.arg(1).filter(|t| !t.is_empty())?.to_string();
            let justify = p.child("effects").and_then(|e| e.child("justify"));
            Some(FieldText {
                at: pt(p)?,
                text,
                angle: p.at()?.2.round() as i32,
                justify: justify.map_or(0, |j| {
                    i32::from(j.flag("left")) - i32::from(j.flag("right"))
                }),
            })
        })
        .collect();
    let yes = |name: &str, default: bool| node.value(name).map_or(default, |v| v == "yes");
    Some(Symbol {
        uuid: node.value("uuid").unwrap_or("").to_string(),
        lib_id: node.value("lib_id").unwrap_or("").to_string(),
        lib_name: node.value("lib_name").map(str::to_string),
        at: (to_iu(x), to_iu(y)),
        angle: angle.round() as i32,
        mirror_x: mirror == Some("x"),
        mirror_y: mirror == Some("y"),
        unit: node.value("unit").and_then(|u| u.parse().ok()).unwrap_or(1),
        body_style: node
            .value("body_style")
            .or_else(|| node.value("convert"))
            .and_then(|u| u.parse().ok())
            .unwrap_or(1),
        reference: node.property("Reference").unwrap_or("").to_string(),
        value: node.property("Value").unwrap_or("").to_string(),
        footprint: node.property("Footprint").unwrap_or("").to_string(),
        fields,
        in_bom: yes("in_bom", true),
        on_board: yes("on_board", true),
        dnp: yes("dnp", false),
        instances,
        texts,
    })
}

pub fn parse_sheet(text: &str) -> Result<SheetFile, sexpr::ParseError> {
    let root = sexpr::parse(text)?;
    if !root.is("kicad_sch") {
        return Err(sexpr::ParseError {
            offset: 0,
            message: "not a kicad_sch file".into(),
        });
    }
    let mut out = SheetFile {
        uuid: root.value("uuid").unwrap_or("").to_string(),
        version: root.value("version").unwrap_or("").to_string(),
        title: root
            .child("title_block")
            .and_then(|t| t.value("title"))
            .unwrap_or("")
            .to_string(),
        paper: root.value("paper").unwrap_or("A4").to_string(),
        paper_named: root.child("paper").is_some(),
        size: paper_size(root.child("paper")),
        ..Default::default()
    };
    if let Some(libs) = root.child("lib_symbols") {
        for s in libs.children("symbol") {
            if let Some(name) = s.arg(0) {
                out.lib_symbols.insert(name.to_string(), lib_symbol(s));
            }
        }
    }
    for item in root.as_list().iter().skip(1) {
        match item.head() {
            Some("symbol") => out.symbols.extend(symbol(item)),
            Some("wire") => {
                let pts: Vec<Pt> = item
                    .child("pts")
                    .map(|p| p.children("xy").filter_map(xy).collect())
                    .unwrap_or_default();
                for w in pts.windows(2) {
                    out.wires.push((w[0], w[1]));
                }
            }
            Some("bus") => {
                let pts: Vec<Pt> = item
                    .child("pts")
                    .map(|p| p.children("xy").filter_map(xy).collect())
                    .unwrap_or_default();
                for w in pts.windows(2) {
                    out.buses.push((w[0], w[1]));
                }
            }
            Some("bus_entry") => {
                if let (Some((x, y, _)), Some(size)) = (item.at(), item.child("size")) {
                    let (w, h) = (
                        size.arg_f64(0).unwrap_or(0.0),
                        size.arg_f64(1).unwrap_or(0.0),
                    );
                    out.bus_entries
                        .push(((to_iu(x), to_iu(y)), (to_iu(x + w), to_iu(y + h))));
                }
            }
            Some("bus_alias") => {
                if let Some(name) = item.arg(0) {
                    let members = item
                        .child("members")
                        .map(|m| {
                            m.as_list()
                                .iter()
                                .skip(1)
                                .filter_map(Node::as_atom)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    out.bus_aliases.insert(name.to_string(), members);
                }
            }
            Some("text") => {
                if let (Some(text), Some(at)) = (item.arg(0), pt(item)) {
                    let effects = item.child("effects");
                    let justify = effects.and_then(|e| e.child("justify"));
                    let has = |k: &str| {
                        justify.is_some_and(|j| j.as_list().iter().any(|a| a.as_atom() == Some(k)))
                    };
                    let size = effects.and_then(|e| e.child("font")?.child("size")?.arg_f64(0));
                    out.texts.push(Text {
                        text: text.to_string(),
                        at,
                        angle: item.at().map_or(0, |a| a.2.round() as i32),
                        justify: i32::from(has("left")) - i32::from(has("right")),
                        vertical: i32::from(has("top")) - i32::from(has("bottom")),
                        scale: size.unwrap_or(1.27) / 1.27,
                    });
                }
            }
            Some(
                "image" | "text_box" | "table" | "rectangle" | "polyline" | "arc" | "circle"
                | "bezier" | "rule_area",
            ) => drawn_points(item, &mut out.shapes),
            Some("junction") => out.junctions.extend(pt(item)),
            Some("no_connect") => out.no_connects.extend(pt(item)),
            Some(kind @ ("label" | "global_label" | "hierarchical_label")) => {
                let kind = match kind {
                    "label" => LabelKind::Local,
                    "global_label" => LabelKind::Global,
                    _ => LabelKind::Hierarchical,
                };
                if let (Some(text), Some(at)) = (item.arg(0), pt(item)) {
                    out.labels.push(Label {
                        kind,
                        text: text.to_string(),
                        at,
                        angle: item.at().map_or(0, |a| a.2.round() as i32),
                    });
                }
            }
            Some("sheet") => {
                let pins = item
                    .children("pin")
                    .filter_map(|p| {
                        Some(SheetPin {
                            name: p.arg(0)?.to_string(),
                            at: pt(p)?,
                        })
                    })
                    .collect();
                out.sheets.push(SheetRef {
                    uuid: item.value("uuid").unwrap_or("").to_string(),
                    name: item
                        .property("Sheetname")
                        .or_else(|| item.property("Sheet name"))
                        .unwrap_or("")
                        .to_string(),
                    file: item
                        .property("Sheetfile")
                        .or_else(|| item.property("Sheet file"))
                        .unwrap_or("")
                        .to_string(),
                    pins,
                    at: pt(item).unwrap_or_default(),
                    size: item.child("size").and_then(xy).unwrap_or_default(),
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(angle: i32, mx: bool, my: bool) -> Symbol {
        Symbol {
            uuid: String::new(),
            lib_id: String::new(),
            lib_name: None,
            at: (0, 0),
            angle,
            mirror_x: mx,
            mirror_y: my,
            unit: 1,
            body_style: 1,
            reference: String::new(),
            value: String::new(),
            footprint: String::new(),
            fields: Vec::new(),
            in_bom: true,
            on_board: true,
            dnp: false,
            instances: Vec::new(),
            texts: Vec::new(),
        }
    }

    #[test]
    fn reads_paper_and_text() {
        let size = |paper: &str| parse_sheet(&format!("(kicad_sch {paper})")).unwrap().size;
        assert_eq!(size(""), (297.0, 210.0));
        let shapes = r#"(rectangle (start 1 2) (end 3 4) (stroke (width 0))) (text_box "x" (at 5 6 0) (size 2 1)) (circle (center 9 9) (radius 2))"#;
        let shapes = parse_sheet(&format!("(kicad_sch {shapes})"))
            .unwrap()
            .shapes;
        let mm: Vec<(f64, f64)> = shapes
            .iter()
            .map(|p| (iu_to_mm(p.0), iu_to_mm(p.1)))
            .collect();
        assert_eq!(
            mm,
            [
                (1.0, 2.0),
                (3.0, 4.0),
                (7.0, 7.0),
                (5.0, 6.0),
                (7.0, 7.0),
                (11.0, 11.0),
                (9.0, 9.0)
            ]
        );
        assert_eq!(size(r#"(paper "A5")"#), (210.0, 148.0));
        assert_eq!(size(r#"(paper "A4" portrait)"#), (210.0, 297.0));
        assert_eq!(size(r#"(paper "User" 500 300)"#), (500.0, 300.0));
        let note =
            r#"(text "a\nb" (at 10 10 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#;
        let sheet = parse_sheet(&format!("(kicad_sch {note})")).unwrap();
        let r = crate::scene::note_rect(&sheet.texts[0]);
        assert_eq!((r.l, r.b), sheet.texts[0].at);
        assert!(r.t < r.b && r.r > r.l);
    }

    #[test]
    fn transform_flips_library_y() {
        // A pin 1 unit above the origin in the library is above it on the sheet,
        // which means a smaller Y.
        assert_eq!(sym(0, false, false).transform((0, 10)), (0, -10));
        assert_eq!(sym(0, false, true).transform((10, 0)), (-10, 0));
        assert_eq!(sym(0, true, false).transform((0, 10)), (0, 10));
    }

    #[test]
    fn unit_suffix() {
        assert_eq!(parse_unit_suffix("LM358_2_1"), (2, 1));
        assert_eq!(parse_unit_suffix("R_0_1"), (0, 1));
        assert_eq!(parse_unit_suffix("weird"), (0, 0));
    }
}
