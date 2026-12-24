//! Plans changes to the live board. The plan says exactly what to change, in
//! KiCad's units, and what to warn about; Python only carries it out.

use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::board::{BBox, Board, Footprint};
use crate::design::natural;
use crate::table::num;
use crate::zone;

const NM_PER_MM: f64 = 1_000_000.0;
/// How close two points must be to count as touching, in mm.
const TOUCH_MM: f64 = 0.001;
/// Courtyard overlaps smaller than this, in mm², are ignored.
const OVERLAP_MM2: f64 = 0.01;
/// How many operations a preview spells out.
const PREVIEW_LIMIT: usize = 60;

pub(crate) fn nm(mm: f64) -> i64 {
    (mm * NM_PER_MM).round() as i64
}

#[derive(Debug, Default)]
pub struct Plan {
    pub ops: Vec<Value>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub summary: String,
}

impl Plan {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.errors.is_empty() && !self.ops.is_empty(),
            "summary": self.summary,
            "ops": self.ops,
            "warnings": self.warnings,
            "errors": self.errors,
            "preview": self.preview(),
        })
    }

    /// The operations as short lines in mm, for the user to look over.
    fn preview(&self) -> Vec<String> {
        let mm = |v: &Value| num(v.as_f64().unwrap_or_default() / NM_PER_MM);
        let layers = |op: &Value| {
            let names = op["layers"].as_array().into_iter().flatten();
            names
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let line = |op: &Value| {
            let name = s(op, "reference").unwrap_or("?");
            match s(op, "op") {
                Some("move") => format!(
                    "{name} to {}, {} at {} deg{}",
                    mm(&op["x_nm"]),
                    mm(&op["y_nm"]),
                    num(f(op, "rotation_deg").unwrap_or_default()),
                    if op["flip"] == true {
                        ", other side"
                    } else {
                        ""
                    }
                ),
                Some("track") => format!(
                    "track {}, {} to {}, {} on {}, {} wide",
                    mm(&op["start"][0]),
                    mm(&op["start"][1]),
                    mm(&op["end"][0]),
                    mm(&op["end"][1]),
                    s(op, "layer").unwrap_or("?"),
                    mm(&op["width_nm"])
                ),
                Some("via") => format!(
                    "via at {}, {}, {} wide with a {} hole",
                    mm(&op["x_nm"]),
                    mm(&op["y_nm"]),
                    mm(&op["diameter_nm"]),
                    mm(&op["drill_nm"])
                ),
                Some("lock") if op["locked"] == true => format!("lock {name}"),
                Some("lock") => format!("unlock {name}"),
                Some("delete") => format!(
                    "delete {} items",
                    op["uuids"].as_array().map_or(0, Vec::len)
                ),
                Some("zone") => format!(
                    "{} zone on {}, {} corners",
                    s(op, "net").unwrap_or("?"),
                    layers(op),
                    op["points"].as_array().map_or(0, Vec::len)
                ),
                Some("edge") => {
                    let points = op["points"].as_array().into_iter().flatten();
                    let points: Vec<String> = points
                        .map(|p| format!("{}, {}", mm(&p[0]), mm(&p[1])))
                        .collect();
                    format!("{} {}", s(op, "shape").unwrap_or("?"), points.join(" to "))
                }
                Some("edit_zone") => format!("change {name}"),
                other => other.unwrap_or("?").to_string(),
            }
        };
        let mut lines: Vec<String> = self.ops.iter().take(PREVIEW_LIMIT).map(line).collect();
        if self.ops.len() > PREVIEW_LIMIT {
            lines.push(format!("and {} more", self.ops.len() - PREVIEW_LIMIT));
        }
        lines
    }
}

pub(crate) fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

pub(crate) fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn find<'a>(board: &'a Board, reference: &str) -> Option<&'a Footprint> {
    board
        .footprints
        .iter()
        .find(|f| f.reference == reference)
        .or_else(|| {
            board
                .footprints
                .iter()
                .find(|f| f.reference.eq_ignore_ascii_case(reference))
        })
}

/// Where a footprint will end up.
#[derive(Debug, Clone)]
struct Placement<'a> {
    fp: &'a Footprint,
    at: (f64, f64),
    rotation: f64,
    bottom: bool,
}

impl Placement<'_> {
    fn courtyard(&self) -> Option<BBox> {
        let flipped = self.bottom != (self.fp.side() == "bottom");
        let mut fp = self.fp.clone();
        if flipped {
            // Flipping mirrors the footprint left to right.
            if let Some(c) = fp.courtyard.as_mut() {
                (c.min_x, c.max_x) = (-c.max_x, -c.min_x);
            }
        }
        fp.courtyard_at(self.at, self.rotation)
    }
}

/// Checks the new positions against the outline and the other parts, and
/// turns them into move operations.
fn finish_moves(board: &Board, moves: Vec<Placement>, plan: &mut Plan) {
    let moved: BTreeSet<&str> = moves.iter().map(|m| m.fp.uuid.as_str()).collect();
    let mut all: Vec<Placement> = board
        .footprints
        .iter()
        .filter(|f| !moved.contains(f.uuid.as_str()))
        .map(|f| Placement {
            fp: f,
            at: (f.x, f.y),
            rotation: f.rotation,
            bottom: f.side() == "bottom",
        })
        .collect();
    all.extend(moves.iter().cloned());
    for m in &moves {
        if m.fp.locked {
            plan.errors
                .push(format!("{} is locked. Unlock it first.", m.fp.reference));
            continue;
        }
        if let Some(o) = board.outline {
            let box_ = m.courtyard().unwrap_or(BBox {
                min_x: m.at.0,
                min_y: m.at.1,
                max_x: m.at.0,
                max_y: m.at.1,
            });
            if !(o.contains(box_.min_x, box_.min_y) && o.contains(box_.max_x, box_.max_y)) {
                plan.warnings.push(format!(
                    "{} would sit partly or wholly outside the board outline at ({:.3}, {:.3}) mm.",
                    m.fp.reference, m.at.0, m.at.1
                ));
            }
        }
        if let Some(mine) = m.courtyard() {
            for other in &all {
                if other.fp.uuid == m.fp.uuid || other.bottom != m.bottom {
                    continue;
                }
                // Report each pair once when both parts move.
                if moved.contains(other.fp.uuid.as_str()) && other.fp.reference < m.fp.reference {
                    continue;
                }
                if let Some(theirs) = other.courtyard() {
                    if mine.overlap(&theirs) > OVERLAP_MM2 {
                        plan.warnings.push(format!(
                            "{} would overlap the courtyard of {}.",
                            m.fp.reference, other.fp.reference
                        ));
                    }
                }
            }
        }
        plan.ops.push(json!({
            "op": "move",
            "uuid": m.fp.uuid,
            "reference": m.fp.reference,
            "x_nm": nm(m.at.0),
            "y_nm": nm(m.at.1),
            "rotation_deg": m.rotation.rem_euclid(360.0),
            "flip": m.bottom != (m.fp.side() == "bottom"),
        }));
    }
}

fn side_is_bottom(v: &Value, fp: &Footprint, plan: &mut Plan) -> bool {
    match s(v, "side") {
        None => fp.side() == "bottom",
        Some("top") => false,
        Some("bottom") => true,
        Some(other) => {
            plan.errors
                .push(format!("Side must be top or bottom, not {other}."));
            fp.side() == "bottom"
        }
    }
}

pub fn plan_moves(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let mut moves = Vec::new();
    for m in request
        .get("moves")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(reference) = s(m, "reference") else {
            plan.errors.push("Every move needs a reference.".into());
            continue;
        };
        let Some(fp) = find(board, reference) else {
            plan.errors
                .push(format!("There is no footprint {reference} on the board."));
            continue;
        };
        let x = f(m, "x_mm").unwrap_or(fp.x) + f(m, "dx_mm").unwrap_or(0.0);
        let y = f(m, "y_mm").unwrap_or(fp.y) + f(m, "dy_mm").unwrap_or(0.0);
        let rotation =
            f(m, "rotation_deg").unwrap_or(fp.rotation) + f(m, "rotate_by_deg").unwrap_or(0.0);
        let bottom = side_is_bottom(m, fp, &mut plan);
        moves.push(Placement {
            fp,
            at: (x, y),
            rotation,
            bottom,
        });
    }
    let n = moves.len();
    finish_moves(board, moves, &mut plan);
    plan.summary = format!("Move {n} footprint{}", if n == 1 { "" } else { "s" });
    plan
}

/// Lays parts out in a grid, row or column.
pub fn plan_arrange(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let mut fps: Vec<&Footprint> = Vec::new();
    for r in request
        .get("references")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match r.as_str().and_then(|r| find(board, r)) {
            Some(fp) => fps.push(fp),
            None => plan
                .errors
                .push(format!("There is no footprint {r} on the board.")),
        }
    }
    fps.sort_by_key(|f| natural(&f.reference));
    fps.dedup_by(|a, b| a.uuid == b.uuid);
    if fps.is_empty() {
        plan.errors
            .push("Name at least one footprint to arrange.".into());
        return plan;
    }
    let pattern = s(request, "pattern").unwrap_or("grid");
    let columns = match pattern {
        "row" => fps.len(),
        "column" => 1,
        "grid" => request
            .get("columns")
            .and_then(Value::as_u64)
            .map(|c| c.max(1) as usize)
            .unwrap_or_else(|| (fps.len() as f64).sqrt().ceil() as usize),
        other => {
            plan.errors
                .push(format!("Pattern must be grid, row or column, not {other}."));
            return plan;
        }
    };
    // Default pitch: the largest courtyard plus a 0.5 mm gap.
    let rotation = f(request, "rotation_deg");
    let (mut w, mut h) = (0.0f64, 0.0f64);
    for fp in &fps {
        if let Some(c) = fp.courtyard_at((0.0, 0.0), rotation.unwrap_or(fp.rotation)) {
            w = w.max(c.width());
            h = h.max(c.height());
        }
    }
    let pitch_x = f(request, "pitch_mm")
        .or(f(request, "pitch_x_mm"))
        .unwrap_or(if w > 0.0 { w + 0.5 } else { 2.54 });
    let pitch_y = f(request, "pitch_mm")
        .or(f(request, "pitch_y_mm"))
        .unwrap_or(if h > 0.0 { h + 0.5 } else { 2.54 });
    let origin = match (f(request, "x_mm"), f(request, "y_mm")) {
        (Some(x), Some(y)) => (x, y),
        _ => (
            fps.iter().map(|f| f.x).fold(f64::INFINITY, f64::min),
            fps.iter().map(|f| f.y).fold(f64::INFINITY, f64::min),
        ),
    };
    let moves: Vec<Placement> = fps
        .iter()
        .enumerate()
        .map(|(i, fp)| Placement {
            fp,
            at: (
                origin.0 + (i % columns) as f64 * pitch_x,
                origin.1 + (i / columns) as f64 * pitch_y,
            ),
            rotation: rotation.unwrap_or(fp.rotation),
            bottom: fp.side() == "bottom",
        })
        .collect();
    let n = moves.len();
    finish_moves(board, moves, &mut plan);
    plan.summary = format!("Arrange {n} footprints in a {pattern}");
    plan
}

fn net_names(board: &Board) -> BTreeSet<String> {
    board.net_names().into_iter().collect()
}

#[cfg(test)]
fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() <= TOUCH_MM && (a.1 - b.1).abs() <= TOUCH_MM
}

/// Distance from a point to a line segment, in mm.
fn seg_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// What copper sits at a point, as (net, description).
fn copper_at(board: &Board, p: (f64, f64), layer: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for fp in &board.footprints {
        for pad in &fp.pads {
            if pad.on_layer(layer) && pad.contains(p, TOUCH_MM) {
                out.push((
                    pad.net.clone(),
                    format!("pad {}.{}", fp.reference, pad.number),
                ));
            }
        }
    }
    for t in board.tracks.iter().filter(|t| t.layer == layer) {
        if seg_distance(p, t.start, t.end) <= t.width / 2.0 + TOUCH_MM {
            out.push((t.net.clone(), "a track".into()));
        }
    }
    for v in &board.vias {
        if (v.at.0 - p.0).hypot(v.at.1 - p.1) <= v.size / 2.0 + TOUCH_MM {
            out.push((v.net.clone(), "a via".into()));
        }
    }
    out
}

pub fn plan_tracks(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let net = s(request, "net").unwrap_or("");
    let layer = s(request, "layer").unwrap_or("F.Cu");
    let width = f(request, "width_mm").unwrap_or(0.25);
    if !net_names(board).contains(net) {
        plan.errors.push(format!(
            "There is no net {net:?} on the board. Use list_nets to find its name."
        ));
    }
    if !board.copper_layers.iter().any(|l| l == layer) {
        plan.errors.push(format!(
            "{layer} is not a copper layer of this board: {}.",
            board.copper_layers.join(", ")
        ));
    }
    if width.is_nan() || width <= 0.0 {
        plan.errors
            .push("Track width must be more than 0 mm.".into());
    }
    let points: Vec<(f64, f64)> = request
        .get("points")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
        .collect();
    if points.len() < 2 {
        plan.errors
            .push("A track needs at least two points.".into());
    }
    for (i, &p) in points.iter().enumerate() {
        let here = copper_at(board, p, layer);
        for (other, what) in &here {
            if !other.is_empty() && other != net {
                plan.errors.push(format!(
                    "Point ({:.3}, {:.3}) touches {what} on net {other}, which would short it to {net}.",
                    p.0, p.1
                ));
            }
        }
        let end = i == 0 || i == points.len() - 1;
        if end && !here.iter().any(|(n, _)| n == net) {
            plan.warnings.push(format!(
                "The track end at ({:.3}, {:.3}) does not meet any copper of {net}.",
                p.0, p.1
            ));
        }
        if let Some(o) = board.outline {
            if !o.contains(p.0, p.1) {
                plan.warnings.push(format!(
                    "Point ({:.3}, {:.3}) is outside the board outline.",
                    p.0, p.1
                ));
            }
        }
    }
    for w in points.windows(2) {
        plan.ops.push(json!({
            "op": "track",
            "net": net,
            "layer": layer,
            "width_nm": nm(width),
            "start": [nm(w[0].0), nm(w[0].1)],
            "end": [nm(w[1].0), nm(w[1].1)],
        }));
    }
    plan.summary = format!(
        "Add {} track segment{} on {net}",
        plan.ops.len(),
        if plan.ops.len() == 1 { "" } else { "s" }
    );
    plan
}

pub fn plan_via(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let net = s(request, "net").unwrap_or("");
    let (Some(x), Some(y)) = (f(request, "x_mm"), f(request, "y_mm")) else {
        plan.errors.push("A via needs x_mm and y_mm.".into());
        return plan;
    };
    let diameter = f(request, "diameter_mm").unwrap_or(0.6);
    let drill = f(request, "drill_mm").unwrap_or(0.3);
    if !net_names(board).contains(net) {
        plan.errors
            .push(format!("There is no net {net:?} on the board."));
    }
    if drill.is_nan() || drill <= 0.0 || diameter.is_nan() || diameter <= drill {
        plan.errors.push(
            "The via diameter must be larger than its drill, and both more than 0 mm.".into(),
        );
    }
    for layer in &board.copper_layers {
        for (other, what) in copper_at(board, (x, y), layer) {
            if !other.is_empty() && other != net {
                plan.errors.push(format!(
                    "The via would touch {what} on net {other} on {layer}."
                ));
            }
        }
    }
    if let Some(o) = board.outline {
        if !o.contains(x, y) {
            plan.warnings
                .push("The via is outside the board outline.".into());
        }
    }
    plan.ops.push(json!({
        "op": "via", "net": net, "x_nm": nm(x), "y_nm": nm(y),
        "diameter_nm": nm(diameter), "drill_nm": nm(drill),
    }));
    plan.summary = format!("Add a via on {net}");
    plan
}

pub fn plan_delete_routing(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let net = s(request, "net").unwrap_or("");
    let layer = s(request, "layer");
    let vias = request
        .get("include_vias")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut uuids: Vec<&str> = board
        .tracks
        .iter()
        .filter(|t| t.net == net && layer.is_none_or(|l| t.layer == l))
        .map(|t| t.uuid.as_str())
        .collect();
    let track_count = uuids.len();
    if vias && layer.is_none() {
        uuids.extend(
            board
                .vias
                .iter()
                .filter(|v| v.net == net)
                .map(|v| v.uuid.as_str()),
        );
    }
    uuids.retain(|u| !u.is_empty());
    if uuids.is_empty() {
        plan.errors.push(format!(
            "Net {net:?} has no tracks or vias to remove{}.",
            layer.map_or(String::new(), |l| format!(" on {l}"))
        ));
        return plan;
    }
    plan.ops.push(json!({ "op": "delete", "uuids": uuids }));
    plan.summary = format!(
        "Remove {track_count} track segments and {} vias from {net}",
        uuids.len() - track_count
    );
    plan
}

pub fn plan_lock(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let locked = request
        .get("locked")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    for r in request
        .get("references")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match r.as_str().and_then(|r| find(board, r)) {
            Some(fp) => plan.ops.push(json!({ "op": "lock", "uuid": fp.uuid, "reference": fp.reference, "locked": locked })),
            None => plan.errors.push(format!("There is no footprint {r} on the board.")),
        }
    }
    plan.summary = format!(
        "{} {} footprints",
        if locked { "Lock" } else { "Unlock" },
        plan.ops.len()
    );
    plan
}

/// Dispatches on `request.kind`.
pub fn plan(board: &Board, request: &Value) -> Plan {
    let mut p = match s(request, "kind") {
        Some("move") => plan_moves(board, request),
        Some("arrange") => plan_arrange(board, request),
        Some("tracks") => plan_tracks(board, request),
        Some("via") => plan_via(board, request),
        Some("delete_routing") => plan_delete_routing(board, request),
        Some("lock") => plan_lock(board, request),
        Some("add_zone") => zone::plan_add(board, request),
        Some("edit_zone") => zone::plan_edit(board, request),
        Some("delete_zone") => zone::plan_delete(board, request),
        other => Plan {
            errors: vec![format!("Unknown edit kind {other:?}.")],
            ..Default::default()
        },
    };
    if board.footprints.iter().any(|f| f.uuid.is_empty())
        && p.ops.iter().any(|o| o["op"] == "move" || o["op"] == "lock")
    {
        p.errors.push(
            "Some footprints have no id in the board data, so they cannot be edited safely.".into(),
        );
    }
    let mut seen = HashMap::new();
    p.warnings.retain(|w| seen.insert(w.clone(), ()).is_none());
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::parse_board;

    const BOARD: &str = r#"(kicad_pcb (version 20260101)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
      (footprint "R:R_0603" (layer "F.Cu") (uuid "u-r1") (at 10 10 0)
        (property "Reference" "R1")
        (pad "1" smd rect (at -1 0) (size 0.8 0.8) (layers "F.Cu") (net "A"))
        (pad "2" smd rect (at 1 0) (size 0.8 0.8) (layers "F.Cu") (net "B"))
        (fp_rect (start -1.5 -0.7) (end 1.5 0.7) (layer "F.CrtYd")))
      (footprint "R:R_0603" (layer "F.Cu") (uuid "u-r2") (at 20 10 90) (locked yes)
        (property "Reference" "R2")
        (pad "1" smd rect (at -1 0) (size 0.8 0.8) (layers "F.Cu") (net "B"))
        (pad "2" smd rect (at 1 0) (size 0.8 0.8) (layers "F.Cu") (net "C"))
        (fp_rect (start -1.5 -0.7) (end 1.5 0.7) (layer "F.CrtYd")))
      (segment (start 11 10) (end 15 10) (width 0.25) (layer "F.Cu") (net "B") (uuid "t1"))
      (via (at 15 10) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "B") (uuid "v1"))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts")))"#;

    fn board() -> Board {
        parse_board(BOARD).unwrap()
    }

    #[test]
    fn rotated_pads_land_where_kicad_puts_them() {
        let b = board();
        let r2 = &b.footprints[1];
        // At 90 degrees, local +X points up the screen, which is -Y.
        assert!(near(r2.pads[1].at, (20.0, 9.0)));
        assert!(near(r2.pads[0].at, (20.0, 11.0)));
    }

    #[test]
    fn move_converts_to_nanometres_and_checks_overlap() {
        let p = plan(
            &board(),
            &json!({"kind": "move", "moves": [{"reference": "R1", "x_mm": 19.5, "y_mm": 10.0}]}),
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.ops[0]["x_nm"], 19_500_000);
        assert_eq!(p.ops[0]["uuid"], "u-r1");
        assert!(p
            .warnings
            .iter()
            .any(|w| w.contains("overlap the courtyard of R2")));
    }

    #[test]
    fn locked_and_unknown_parts_are_errors() {
        let p = plan(
            &board(),
            &json!({"kind": "move", "moves": [{"reference": "R2", "dx_mm": 1}, {"reference": "R9"}]}),
        );
        assert_eq!(p.errors.len(), 2);
        assert!(!p.to_json()["ok"].as_bool().unwrap());
    }

    #[test]
    fn move_outside_outline_warns_and_flip_is_planned() {
        let p = plan(
            &board(),
            &json!({"kind": "move", "moves": [{"reference": "R1", "x_mm": 40, "y_mm": 5, "side": "bottom"}]}),
        );
        assert!(p
            .warnings
            .iter()
            .any(|w| w.contains("outside the board outline")));
        assert_eq!(p.ops[0]["flip"], true);
        assert_eq!(
            p.to_json()["preview"][0],
            "R1 to 40, 5 at 0 deg, other side"
        );
    }

    #[test]
    fn arrange_row_uses_courtyard_pitch() {
        let mut b = board();
        b.footprints[1].locked = false;
        let p = plan(
            &b,
            &json!({"kind": "arrange", "references": ["R2", "R1"], "pattern": "row", "x_mm": 5, "y_mm": 5, "rotation_deg": 0}),
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.ops[0]["reference"], "R1");
        assert_eq!(p.ops[1]["x_nm"], 8_500_000); // 3 mm courtyard + 0.5 mm gap
        assert_eq!(p.ops[1]["rotation_deg"], 0.0);
    }

    #[test]
    fn tracks_check_nets_layers_and_shorts() {
        let b = board();
        let ok = plan(
            &b,
            &json!({"kind": "tracks", "net": "B", "layer": "F.Cu", "points": [[15, 10], [19, 10], [20, 11]]}),
        );
        assert!(ok.errors.is_empty(), "{:?}", ok.errors);
        assert_eq!(ok.ops.len(), 2);
        assert_eq!(
            ok.to_json()["preview"][1],
            "track 19, 10 to 20, 11 on F.Cu, 0.25 wide"
        );
        assert!(ok.warnings.is_empty(), "{:?}", ok.warnings);
        let short = plan(
            &b,
            &json!({"kind": "tracks", "net": "A", "points": [[9, 10], [20, 9]]}),
        );
        assert!(short.errors.iter().any(|e| e.contains("short")));
        let bad = plan(
            &b,
            &json!({"kind": "tracks", "net": "Z", "layer": "In1.Cu", "points": [[0, 0]]}),
        );
        assert_eq!(bad.errors.len(), 3);
    }

    #[test]
    fn delete_routing_collects_tracks_and_vias() {
        let p = plan(&board(), &json!({"kind": "delete_routing", "net": "B"}));
        assert_eq!(p.ops[0]["uuids"], json!(["t1", "v1"]));
        assert_eq!(p.to_json()["preview"], json!(["delete 2 items"]));
        let none = plan(&board(), &json!({"kind": "delete_routing", "net": "A"}));
        assert!(!none.errors.is_empty());
    }

    #[test]
    fn via_rejects_bad_drill() {
        let p = plan(
            &board(),
            &json!({"kind": "via", "net": "B", "x_mm": 15, "y_mm": 12, "diameter_mm": 0.3, "drill_mm": 0.4}),
        );
        assert!(!p.errors.is_empty());
    }
}
