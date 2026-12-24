//! Copper zones: reading them, listing them and planning changes to them.

use serde_json::{json, Map, Value};

use crate::board::{BBox, Board};
use crate::edit::{f, nm, s, Plan};
use crate::sexpr::Node;
use crate::table::{num, table, Select};

/// An outline with more corners than this is listed as its bounding box.
const LIST_CORNERS: usize = 12;
/// The shortest start of an id that names a zone.
const MIN_ID: usize = 4;

/// The name a tool uses for a pad connection, and KiCad's.
const CONNECTIONS: [(&str, &str); 4] = [
    ("thermal", "ZCS_THERMAL"),
    ("solid", "ZCS_FULL"),
    ("none", "ZCS_NONE"),
    ("thermal_for_through_hole", "ZCS_PTH_THERMAL"),
];

/// Settings in mm: their name in a request, and in an operation in nm.
const LENGTHS: [(&str, &str); 4] = [
    ("clearance_mm", "clearance_nm"),
    ("min_thickness_mm", "min_thickness_nm"),
    ("thermal_gap_mm", "thermal_gap_nm"),
    ("thermal_width_mm", "thermal_width_nm"),
];

/// The filled copper of a zone on one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub layer: String,
    /// Separate pieces of copper.
    pub pieces: usize,
    pub area_mm2: f64,
}

/// A copper zone, or a rule area when `keepout` is set. Lengths are in mm.
#[derive(Debug, Clone, Default)]
pub struct Zone {
    pub uuid: String,
    pub name: String,
    pub net: String,
    pub layers: Vec<String>,
    pub points: Vec<(f64, f64)>,
    pub priority: i64,
    /// Clearance, minimum thickness, thermal gap and spoke width, as in `LENGTHS`.
    pub lengths: [Option<f64>; 4],
    /// KiCad's name for how pads connect.
    pub connection: &'static str,
    /// What a rule area forbids, in KiCad's names.
    pub keepout: Option<Vec<&'static str>>,
    pub locked: bool,
    /// KiCad makes teardrops itself, so tools leave them alone.
    pub teardrop: bool,
    pub fills: Vec<Fill>,
}

fn points(node: Option<&Node>) -> Vec<(f64, f64)> {
    node.and_then(|p| p.child("pts"))
        .map(|pts| {
            pts.children("xy")
                .filter_map(|p| Some((p.arg_f64(0)?, p.arg_f64(1)?)))
                .collect()
        })
        .unwrap_or_default()
}

fn area(points: &[(f64, f64)]) -> f64 {
    let next = points.iter().cycle().skip(1);
    let twice: f64 = points
        .iter()
        .zip(next)
        .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
        .sum();
    twice.abs() / 2.0
}

impl Zone {
    /// Reads a `(zone ...)` item. `copper` is the board's copper layers, for layer wildcards.
    pub fn read(z: &Node, net: String, copper: &[String]) -> Zone {
        let named = z
            .child("layers")
            .map(Node::as_list)
            .unwrap_or_default()
            .iter()
            .skip(1)
            .filter_map(Node::as_atom);
        let mut layers = Vec::new();
        for l in z.value("layer").into_iter().chain(named) {
            match l {
                "*.Cu" => layers.extend(copper.iter().cloned()),
                "F&B.Cu" => layers.extend(["F.Cu".to_string(), "B.Cu".to_string()]),
                _ => layers.push(l.to_string()),
            }
        }
        let length = |n: Option<&Node>, name: &str| n?.child(name)?.arg_f64(0);
        let fill = z.child("fill");
        let mut fills: Vec<Fill> = Vec::new();
        for p in z.children("filled_polygon") {
            let layer = p.value("layer").unwrap_or("");
            let i = fills
                .iter()
                .position(|f| f.layer == layer)
                .unwrap_or_else(|| {
                    fills.push(Fill {
                        layer: layer.to_string(),
                        pieces: 0,
                        area_mm2: 0.0,
                    });
                    fills.len() - 1
                });
            fills[i].pieces += 1;
            fills[i].area_mm2 += area(&points(Some(p)));
        }
        Zone {
            uuid: z
                .value("uuid")
                .or_else(|| z.value("tstamp"))
                .unwrap_or("")
                .to_string(),
            name: z.value("name").unwrap_or("").to_string(),
            net,
            layers,
            points: points(z.child("polygon")),
            priority: z
                .value("priority")
                .and_then(|p| p.parse().ok())
                .unwrap_or(0),
            lengths: [
                length(z.child("connect_pads"), "clearance"),
                length(Some(z), "min_thickness"),
                length(fill, "thermal_gap"),
                length(fill, "thermal_bridge_width"),
            ],
            connection: match z.value("connect_pads") {
                Some("yes") => "ZCS_FULL",
                Some("no") => "ZCS_NONE",
                Some("thru_hole_only") => "ZCS_PTH_THERMAL",
                _ => "ZCS_THERMAL",
            },
            // KiCad's names for what a rule area can forbid, in the file and over IPC.
            keepout: z.child("keepout").map(|k| {
                [
                    ("copperpour", "keepout_copper"),
                    ("tracks", "keepout_tracks"),
                    ("vias", "keepout_vias"),
                    ("pads", "keepout_pads"),
                    ("footprints", "keepout_footprints"),
                ]
                .into_iter()
                .filter(|(file, _)| k.value(file) == Some("not_allowed"))
                .map(|(_, ipc)| ipc)
                .collect()
            }),
            locked: z.flag("locked"),
            teardrop: z
                .child("attr")
                .is_some_and(|a| a.child("teardrop").is_some()),
            fills,
        }
    }

    /// The operation that draws this zone.
    pub fn op(&self) -> Value {
        let mut op = json!({
            "op": "zone", "net": self.net, "layers": self.layers, "points": self.points_nm(),
            "priority": self.priority, "connection": self.connection,
            "keepout": self.keepout, "name": self.name,
        });
        for ((_, key), v) in LENGTHS.iter().zip(self.lengths) {
            op[key] = json!(v.map(nm));
        }
        op
    }

    fn points_nm(&self) -> Vec<[i64; 2]> {
        self.points.iter().map(|p| [nm(p.0), nm(p.1)]).collect()
    }

    fn bbox(&self) -> Option<BBox> {
        let mut out = None;
        for &(x, y) in &self.points {
            BBox::add(&mut out, x, y);
        }
        out
    }

    fn label(&self) -> String {
        let what = if self.keepout.is_some() {
            "rule area".to_string()
        } else {
            format!("{} zone", self.net)
        };
        if self.name.is_empty() {
            format!("{what} on {}", self.layers.join(", "))
        } else {
            format!("{what} {:?} on {}", self.name, self.layers.join(", "))
        }
    }
}

/// The zones and rule areas of a board, with their settings and how they are filled now.
pub fn list(board: &Board, net: Option<&str>, select: &Select) -> Value {
    let rows = board
        .zones
        .iter()
        .filter(|z| !z.teardrop && net.is_none_or(|n| z.net == n))
        .filter(|z| {
            select.area.is_none_or(|a| {
                z.bbox().is_some_and(|b| {
                    b.min_x <= a.max_x
                        && b.max_x >= a.min_x
                        && b.min_y <= a.max_y
                        && b.max_y >= a.min_y
                })
            })
        })
        .map(|z| {
            let text = |s: &str| if s.is_empty() { Value::Null } else { json!(s) };
            let copper = z.keepout.is_none();
            let connection = CONNECTIONS
                .iter()
                .find(|c| c.1 == z.connection)
                .map(|c| c.0);
            let corners = |p: &[(f64, f64)]| -> Vec<[Value; 2]> {
                p.iter().map(|p| [num(p.0), num(p.1)]).collect()
            };
            let (outline, extent) = if z.points.len() <= LIST_CORNERS {
                (json!(corners(&z.points)), Value::Null)
            } else {
                let b = z
                    .bbox()
                    .map(|b| json!([num(b.min_x), num(b.min_y), num(b.max_x), num(b.max_y)]));
                (Value::Null, json!(b))
            };
            let fills: Map<String, Value> = z
                .fills
                .iter()
                .map(|f| {
                    let area = (f.area_mm2 * 10.0).round() / 10.0;
                    (
                        f.layer.clone(),
                        json!({"pieces": f.pieces, "mm2": num(area)}),
                    )
                })
                .collect();
            let mut row = vec![
                json!(z.uuid),
                text(&z.name),
                text(&z.net),
                json!(z.layers),
                if copper {
                    json!(z.priority)
                } else {
                    Value::Null
                },
            ];
            row.extend(z.lengths.map(|v| match v {
                Some(v) if copper => num(v),
                _ => Value::Null,
            }));
            row.extend([
                if copper {
                    json!(connection)
                } else {
                    Value::Null
                },
                json!(z.keepout),
                if z.locked { json!(true) } else { Value::Null },
                outline,
                extent,
                if fills.is_empty() {
                    Value::Null
                } else {
                    Value::Object(fills)
                },
            ]);
            row
        })
        .collect();
    table(
        &[
            "id",
            "name",
            "net",
            "layers",
            "priority",
            "clearance_mm",
            "min_thickness_mm",
            "thermal_gap_mm",
            "thermal_width_mm",
            "pads",
            "keepout",
            "locked",
            "outline_mm",
            "extent_mm",
            "filled",
        ],
        rows,
        select.limit,
    )
}

/// Finds a zone by its id, the start of its id, or its name.
fn find<'a>(board: &'a Board, request: &Value) -> Result<&'a Zone, String> {
    let key = s(request, "zone").unwrap_or("");
    let zones = || {
        board
            .zones
            .iter()
            .filter(|z| !z.teardrop && !z.uuid.is_empty())
    };
    if let Some(z) = zones().find(|z| z.uuid == key) {
        return Ok(z);
    }
    let found: Vec<&Zone> = zones()
        .filter(|z| {
            !key.is_empty() && (z.name == key || (key.len() >= MIN_ID && z.uuid.starts_with(key)))
        })
        .collect();
    match found[..] {
        [z] => Ok(z),
        [] => Err(format!(
            "There is no zone {key:?}. Use list_zones to find its id."
        )),
        _ => Err(format!(
            "{} zones match {key:?}. Use the id from list_zones.",
            found.len()
        )),
    }
}

/// Whether two sides of a closed outline cross.
pub(crate) fn crosses_itself(p: &[(f64, f64)]) -> bool {
    let turn = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    };
    let n = p.len();
    let side = |i: usize| (p[i], p[(i + 1) % n]);
    (0..n).any(|i| {
        (i + 1..n).any(|j| {
            let ((a, b), (c, d)) = (side(i), side(j));
            turn(a, b, c) * turn(a, b, d) < 0.0 && turn(c, d, a) * turn(c, d, b) < 0.0
        })
    })
}

/// Puts the settings a request names into `z` and returns them as an operation's fields.
fn set(z: &mut Zone, request: &Value, plan: &mut Plan) -> Map<String, Value> {
    let mut op = Map::new();
    if let Some(net) = s(request, "net") {
        z.net = net.to_string();
        op.insert("net".into(), json!(net));
    }
    if let Some(name) = s(request, "name") {
        z.name = name.to_string();
        op.insert("name".into(), json!(name));
    }
    if let Some(layers) = request.get("layers").and_then(Value::as_array) {
        z.layers.clear();
        for l in layers.iter().filter_map(Value::as_str) {
            if !z.layers.iter().any(|x| x == l) {
                z.layers.push(l.to_string());
            }
        }
        op.insert("layers".into(), json!(z.layers));
    }
    if let Some(points) = request.get("points").and_then(Value::as_array) {
        z.points = points
            .iter()
            .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
            .collect();
        op.insert("points".into(), json!(z.points_nm()));
    }
    if let Some(priority) = request.get("priority").and_then(Value::as_i64) {
        z.priority = priority;
        op.insert("priority".into(), json!(priority));
    }
    if let Some(pads) = s(request, "pads") {
        match CONNECTIONS.iter().find(|c| c.0 == pads) {
            Some(c) => {
                z.connection = c.1;
                op.insert("connection".into(), json!(c.1));
            }
            None => plan.errors.push(format!(
                "pads must be one of {}, not {pads}.",
                CONNECTIONS.map(|c| c.0).join(", ")
            )),
        }
    }
    for (i, (key, op_key)) in LENGTHS.iter().enumerate() {
        if let Some(v) = f(request, key) {
            z.lengths[i] = Some(v);
            op.insert((*op_key).into(), json!(nm(v)));
        }
    }
    op
}

/// Checks a zone as it would be after the edit.
fn check(board: &Board, z: &Zone, plan: &mut Plan) {
    if z.layers.is_empty() {
        plan.errors.push("A zone needs at least one layer.".into());
    }
    for l in z.layers.iter().filter(|l| !board.copper_layers.contains(l)) {
        plan.errors.push(format!(
            "{l} is not a copper layer of this board: {}.",
            board.copper_layers.join(", ")
        ));
    }
    if z.points.len() < 3 || area(&z.points) <= 0.0 {
        plan.errors
            .push("A zone outline needs at least three points that enclose an area.".into());
    } else if crosses_itself(&z.points) {
        plan.errors.push("The zone outline crosses itself.".into());
    }
    if z.keepout.is_some() {
        return;
    }
    if !board.net_names().contains(&z.net) {
        plan.errors.push(format!(
            "There is no net {:?} on the board. Use list_nets to find its name.",
            z.net
        ));
    }
    if z.priority < 0 {
        plan.errors.push("Priority must be 0 or more.".into());
    }
    for ((key, _), v) in LENGTHS.iter().zip(z.lengths) {
        if v.is_some_and(|v| v.is_nan() || v < 0.0) {
            plan.errors.push(format!("{key} must be 0 or more."));
        }
    }
    let [_, thickness, _, spoke] = z.lengths;
    if thickness.is_some_and(|t| t <= 0.0) {
        plan.errors
            .push("min_thickness_mm must be more than 0.".into());
    }
    if let (Some(t), Some(w)) = (thickness, spoke) {
        if w < t && matches!(z.connection, "ZCS_THERMAL" | "ZCS_PTH_THERMAL") {
            plan.errors.push(format!(
                "Thermal spokes ({w} mm) cannot be narrower than the zone's minimum thickness ({t} mm)."
            ));
        }
    }
    for other in &board.zones {
        if other.teardrop || other.keepout.is_some() || other.uuid == z.uuid {
            continue;
        }
        let shared: Vec<&str> = z
            .layers
            .iter()
            .filter(|l| other.layers.contains(l))
            .map(String::as_str)
            .collect();
        let overlap = match (z.bbox(), other.bbox()) {
            (Some(a), Some(b)) => a.overlap(&b) > 0.0,
            _ => false,
        };
        if shared.is_empty() || !overlap {
            continue;
        }
        let on = shared.join(", ");
        if other.net == z.net {
            plan.warnings.push(format!(
                "{} already has a zone in this area on {on} (id {}). edit_zone changes it.",
                z.net, other.uuid
            ));
        } else if other.priority == z.priority {
            plan.warnings.push(format!(
                "This may overlap the {} on {on}, which has the same priority. Give the zone that should win a higher one.",
                other.label()
            ));
        }
    }
}

pub fn plan_add(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let mut z = Zone {
        connection: "ZCS_THERMAL",
        ..Default::default()
    };
    let named = request.get("points").is_some_and(|p| !p.is_null());
    set(&mut z, request, &mut plan);
    if !named {
        match board.outline {
            Some(o) => {
                z.points = vec![
                    (o.min_x, o.min_y),
                    (o.max_x, o.min_y),
                    (o.max_x, o.max_y),
                    (o.min_x, o.max_y),
                ]
            }
            None => plan.errors.push(
                "The board has no outline to fill. Give points, or have the user draw the outline first."
                    .into(),
            ),
        }
    }
    if plan.errors.is_empty() {
        check(board, &z, &mut plan);
    }
    plan.summary = format!("Add a {}", z.label());
    plan.ops.push(z.op());
    plan
}

pub fn plan_edit(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let old = match find(board, request) {
        Ok(z) => z,
        Err(e) => {
            plan.errors.push(e);
            return plan;
        }
    };
    if old.locked {
        plan.errors.push(format!(
            "The {} is locked. Unlock it in KiCad first.",
            old.label()
        ));
    }
    let mut z = old.clone();
    let mut op = set(&mut z, request, &mut plan);
    if op.is_empty() {
        plan.errors
            .push("Name at least one setting to change.".into());
        return plan;
    }
    if old.keepout.is_some() {
        let copper_only = |k: &&String| !matches!(k.as_str(), "name" | "layers" | "points");
        if op.keys().any(|k| copper_only(&k)) {
            plan.errors
                .push("This is a rule area: only its name, layers and points can change.".into());
        }
    }
    check(board, &z, &mut plan);
    let changed: Vec<String> = op
        .keys()
        .map(|k| k.trim_end_matches("_nm").replace('_', " "))
        .collect();
    op.insert("op".into(), json!("edit_zone"));
    op.insert("uuid".into(), json!(old.uuid));
    op.insert("reference".into(), json!(format!("the {}", old.label())));
    plan.ops.push(Value::Object(op));
    plan.summary = format!("Change the {} ({})", old.label(), changed.join(", "));
    plan
}

pub fn plan_delete(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    match find(board, request) {
        Ok(z) if z.locked => plan.errors.push(format!(
            "The {} is locked. Unlock it in KiCad first.",
            z.label()
        )),
        Ok(z) => {
            plan.ops.push(json!({ "op": "delete", "uuids": [z.uuid] }));
            plan.summary = format!("Delete the {}", z.label());
        }
        Err(e) => plan.errors.push(e),
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::parse_board;
    use crate::edit::plan;

    const BOARD: &str = r#"(kicad_pcb (version 20260101)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
      (footprint "R:R_0603" (layer "F.Cu") (uuid "u-r1") (at 10 10)
        (property "Reference" "R1")
        (pad "1" smd rect (at -1 0) (size 0.8 0.8) (layers "F.Cu") (net "GND"))
        (pad "2" smd rect (at 1 0) (size 0.8 0.8) (layers "F.Cu") (net "VCC")))
      (zone (net "GND") (layers "F&B.Cu") (uuid "aaaa1111") (name "pour") (priority 1)
        (connect_pads (clearance 0.5)) (min_thickness 0.25)
        (fill yes (thermal_gap 0.5) (thermal_bridge_width 0.5))
        (polygon (pts (xy 0 0) (xy 30 0) (xy 30 20) (xy 0 20)))
        (filled_polygon (layer "F.Cu") (pts (xy 1 1) (xy 11 1) (xy 11 11) (xy 1 11)))
        (filled_polygon (layer "F.Cu") (pts (xy 20 1) (xy 22 1) (xy 22 3) (xy 20 3)))
        (filled_polygon (layer "B.Cu") (pts (xy 1 1) (xy 29 1) (xy 29 19) (xy 1 19))))
      (zone (layer "F.Cu") (uuid "bbbb2222") (locked yes) (keepout (copperpour not_allowed))
        (polygon (pts (xy 1 1) (xy 2 1) (xy 2 2))))
      (zone (net "GND") (layer "F.Cu") (uuid "cccc3333") (attr (teardrop (type padvia)))
        (polygon (pts (xy 1 1) (xy 2 1) (xy 2 2))))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts")))"#;

    fn board() -> Board {
        parse_board(BOARD).unwrap()
    }

    fn all() -> Select {
        Select::new("", None, 50)
    }

    #[test]
    fn lists_settings_and_fill() {
        let v = list(&board(), Some("GND"), &all());
        assert_eq!(v["total"], 1);
        let text = v.to_string();
        assert!(text.contains(r#""F.Cu":{"mm2":104,"pieces":2}"#), "{text}");
        assert!(text.contains(r#"["F.Cu","B.Cu"]"#), "{text}");
        assert!(text.contains("clearance_mm") && text.contains("thermal"));
        // The rule area is listed too, the teardrop is not.
        assert_eq!(list(&board(), None, &all())["total"], 2);
        let far = Select::new("", Some((40.0, 40.0, 50.0, 50.0)), 50);
        assert_eq!(list(&board(), None, &far)["total"], 0);
    }

    #[test]
    fn add_fills_the_outline_by_default() {
        let p = plan(
            &board(),
            &json!({"kind": "add_zone", "net": "VCC", "layers": ["B.Cu"], "clearance_mm": 0.2,
                    "min_thickness_mm": 0.25, "thermal_gap_mm": 0.25, "thermal_width_mm": 0.3, "pads": "solid"}),
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let op = &p.ops[0];
        assert_eq!(
            op["points"],
            json!([
                [0, 0],
                [30_000_000, 0],
                [30_000_000, 20_000_000],
                [0, 20_000_000]
            ])
        );
        assert_eq!(
            (&op["clearance_nm"], &op["connection"]),
            (&json!(200_000), &json!("ZCS_FULL"))
        );
        assert!(op["keepout"].is_null());
        assert!(p.warnings.is_empty(), "{:?}", p.warnings); // the other zone has priority 1
    }

    #[test]
    fn add_warns_about_zones_in_the_way() {
        let add = |net: &str, priority: i64| {
            plan(
                &board(),
                &json!({"kind": "add_zone", "net": net, "layers": ["F.Cu"], "priority": priority}),
            )
        };
        assert!(add("GND", 0).warnings[0].contains("aaaa1111"));
        assert!(add("VCC", 1).warnings[0].contains("same priority"));
    }

    #[test]
    fn bad_zones_are_refused() {
        let errors = |extra: Value| {
            let mut r =
                json!({"kind": "add_zone", "net": "VCC", "layers": ["F.Cu"], "priority": 5});
            for (k, v) in extra.as_object().unwrap() {
                r[k] = v.clone();
            }
            plan(&board(), &r).errors.join(" ")
        };
        assert!(errors(json!({"net": "X"})).contains("no net"));
        assert!(errors(json!({"layers": ["In1.Cu"]})).contains("not a copper layer"));
        assert!(errors(json!({"layers": []})).contains("at least one layer"));
        assert!(errors(json!({"points": [[0, 0], [1, 1]]})).contains("three points"));
        assert!(
            errors(json!({"points": [[0, 0], [5, 5], [5, 0], [0, 4]]})).contains("crosses itself")
        );
        assert!(errors(json!({"clearance_mm": -1})).contains("clearance_mm"));
        assert!(
            errors(json!({"min_thickness_mm": 0.3, "thermal_width_mm": 0.2})).contains("narrower")
        );
        assert!(errors(json!({"pads": "glue"})).contains("pads must be"));
    }

    #[test]
    fn edit_sends_only_what_changes() {
        for key in ["aaaa1111", "aaaa", "pour"] {
            let p = plan(
                &board(),
                &json!({"kind": "edit_zone", "zone": key, "clearance_mm": 0.2, "layers": ["F.Cu"]}),
            );
            assert!(p.errors.is_empty(), "{:?}", p.errors);
            let op = p.ops[0].as_object().unwrap();
            assert_eq!(op["clearance_nm"], 200_000);
            let keys: Vec<&str> = op.keys().map(String::as_str).collect();
            assert_eq!(keys.len(), 5, "{keys:?}"); // op, uuid, reference and the two settings
            assert_eq!(p.warnings.len(), 0, "{:?}", p.warnings);
        }
        let b = board();
        let errors = |r: Value| plan(&b, &r).errors.join(" ");
        assert!(
            errors(json!({"kind": "edit_zone", "zone": "pour"})).contains("at least one setting")
        );
        assert!(
            errors(json!({"kind": "edit_zone", "zone": "nope", "name": "x"})).contains("no zone")
        );
        assert!(
            errors(json!({"kind": "edit_zone", "zone": "bbbb2222", "name": "x"}))
                .contains("locked")
        );
        // Spokes narrower than the thickness the zone already has.
        assert!(
            errors(json!({"kind": "edit_zone", "zone": "pour", "thermal_width_mm": 0.2}))
                .contains("narrower")
        );
    }

    #[test]
    fn delete_takes_one_unlocked_zone() {
        let p = plan(&board(), &json!({"kind": "delete_zone", "zone": "pour"}));
        assert_eq!(p.ops, vec![json!({"op": "delete", "uuids": ["aaaa1111"]})]);
        for key in ["bbbb2222", "bbbb", "cccc3333", ""] {
            assert!(
                !plan(&board(), &json!({"kind": "delete_zone", "zone": key}))
                    .errors
                    .is_empty()
            );
        }
    }
}
