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
}

#[derive(Debug, Clone, Default)]
pub struct LibSymbol {
    pub power: bool,
    /// KiCad 10 power symbols can be local to one sheet.
    pub power_local: bool,
    pub unit_count: u32,
    pub pins: Vec<LibPin>,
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
}

impl Symbol {
    pub fn cache_key(&self) -> &str {
        self.lib_name.as_deref().unwrap_or(&self.lib_id)
    }

    /// Maps a library point (Y up) to a sheet point (Y down).
    pub fn transform(&self, (x, y): Pt) -> Pt {
        // Library Y is up and sheet Y is down.
        let (mut dx, mut dy) = (x, -y);
        // Positive angles turn counterclockwise on screen.
        (dx, dy) = match self.angle.rem_euclid(360) {
            90 => (dy, -dx),
            180 => (-dx, -dy),
            270 => (-dy, dx),
            _ => (dx, dy),
        };
        if self.mirror_x {
            dy = -dy;
        }
        if self.mirror_y {
            dx = -dx;
        }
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
}

#[derive(Debug, Clone, Default)]
pub struct SheetFile {
    pub uuid: String,
    pub version: String,
    pub title: String,
    pub lib_symbols: HashMap<String, LibSymbol>,
    pub symbols: Vec<Symbol>,
    pub wires: Vec<(Pt, Pt)>,
    pub junctions: Vec<Pt>,
    pub no_connects: Vec<Pt>,
    pub labels: Vec<Label>,
    pub sheets: Vec<SheetRef>,
    pub buses: Vec<(Pt, Pt)>,
    pub bus_aliases: HashMap<String, Vec<String>>,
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
    let (x, y, _) = node.at()?;
    Some(LibPin {
        number: node.value("number").unwrap_or("").to_string(),
        name: node.value("name").unwrap_or("").to_string(),
        kind: node.arg(0).unwrap_or("unspecified").to_string(),
        hidden: node.flag("hide"),
        at: (to_iu(x), to_iu(y)),
        unit,
        body_style,
    })
}

fn lib_symbol(node: &Node) -> LibSymbol {
    let power = node.child("power");
    let mut sym = LibSymbol {
        power: power.is_some(),
        power_local: power.and_then(|p| p.arg(0)) == Some("local"),
        unit_count: 1,
        pins: Vec::new(),
    };
    for pin in node.children("pin") {
        sym.pins.extend(lib_pin(pin, 0, 0));
    }
    for sub in node.children("symbol") {
        let (unit, style) = parse_unit_suffix(sub.arg(0).unwrap_or(""));
        sym.unit_count = sym.unit_count.max(unit);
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
        }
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
