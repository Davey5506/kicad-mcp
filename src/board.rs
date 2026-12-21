//! Reads a board in KiCad's `.kicad_pcb` format, as KiCad returns it over IPC
//! or as it is saved on disk.

use std::collections::{BTreeMap, HashMap};

use crate::sexpr::{self, Node};

#[derive(Debug, Clone)]
pub struct Pad {
    pub number: String,
    pub net: String,
    pub pin_type: String,
}

#[derive(Debug, Clone)]
pub struct Footprint {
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
    fn add(this: &mut Option<BBox>, x: f64, y: f64) {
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
}

#[derive(Debug, Clone, Default)]
pub struct Board {
    pub file_version: String,
    pub title: String,
    pub copper_layers: Vec<String>,
    pub footprints: Vec<Footprint>,
    pub copper: BTreeMap<String, NetCopper>,
    pub track_count: usize,
    pub via_count: usize,
    pub zone_count: usize,
    pub outline: Option<BBox>,
    pub outline_items: usize,
}

impl Board {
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

fn footprint(node: &Node, table: &HashMap<String, String>) -> Footprint {
    let (x, y, rotation) = node.at().unwrap_or_default();
    let attr = node.child("attr");
    let has_attr =
        |name: &str| attr.is_some_and(|a| a.as_list().iter().any(|n| n.as_atom() == Some(name)));
    Footprint {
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
            .map(|p| Pad {
                number: p.arg(0).unwrap_or("").to_string(),
                net: net_name(p, table),
                pin_type: p.value("pintype").unwrap_or("").to_string(),
            })
            .collect(),
    }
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
        Some("gr_poly") => {
            if let Some(pts) = node.child("pts") {
                for p in pts.children("xy") {
                    if let (Some(x), Some(y)) = (p.arg_f64(0), p.arg_f64(1)) {
                        BBox::add(outline, x, y);
                    }
                }
            }
        }
        _ => {
            for name in ["start", "mid", "end"] {
                if let Some(p) = node.child(name) {
                    if let (Some(x), Some(y)) = (p.arg_f64(0), p.arg_f64(1)) {
                        BBox::add(outline, x, y);
                    }
                }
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
        match item.head() {
            Some("footprint") | Some("module") => {
                let fp = footprint(item, &table);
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
                let c = b.copper.entry(net).or_default();
                c.track_count += 1;
                if let Some(((x1, y1), (x2, y2))) = start_end(item) {
                    // Arcs are measured as their chord, close enough for a summary.
                    c.track_length_mm += ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
                }
            }
            Some("via") => {
                b.via_count += 1;
                b.copper
                    .entry(net_name(item, &table))
                    .or_default()
                    .via_count += 1;
            }
            Some("zone") => {
                b.zone_count += 1;
                let mut layers: Vec<String> = item
                    .value("layer")
                    .map(str::to_string)
                    .into_iter()
                    .collect();
                if let Some(ls) = item.child("layers") {
                    layers.extend(
                        ls.as_list()
                            .iter()
                            .skip(1)
                            .filter_map(Node::as_atom)
                            .map(str::to_string),
                    );
                }
                b.copper
                    .entry(net_name(item, &table))
                    .or_default()
                    .zone_layers
                    .extend(layers);
            }
            Some(h) if h.starts_with("gr_") && add_outline(item, &mut b.outline) => {
                b.outline_items += 1;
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
