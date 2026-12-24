//! Draws or replaces the board outline on Edge.Cuts and says what no longer
//! fits inside it.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::board::{BBox, Board, EdgeItem};
use crate::edit::{f, nm, Plan};
use crate::rules::Rules;
use crate::table::num;
use crate::views::names;
use crate::zone::crosses_itself;

type Pt = (f64, f64);

/// Ends of outline lines this close belong together, in mm.
const JOIN_MM: f64 = 0.01;
/// Straight pieces that stand in for a rounded corner in the checks.
const ARC_STEPS: usize = 12;
/// Where a new outline starts on an empty sheet.
const ORIGIN: Pt = (100.0, 100.0);

fn dist(a: Pt, b: Pt) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Distance from a point to a straight piece.
fn to_piece(p: Pt, (a, b): (Pt, Pt)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    dist(p, (a.0 + t * dx, a.1 + t * dy))
}

fn between((a, b): (Pt, Pt), (c, d): (Pt, Pt)) -> f64 {
    let turn = |a: Pt, b: Pt, c: Pt| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    if turn(a, b, c) * turn(a, b, d) < 0.0 && turn(c, d, a) * turn(c, d, b) < 0.0 {
        return 0.0;
    }
    to_piece(a, (c, d))
        .min(to_piece(b, (c, d)))
        .min(to_piece(c, (a, b)))
        .min(to_piece(d, (a, b)))
}

/// A closed shape as straight pieces.
struct Shape(Vec<(Pt, Pt)>);

impl Shape {
    fn contains(&self, p: Pt) -> bool {
        self.0.iter().fold(false, |inside, &(a, b)| {
            let crosses =
                (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0;
            inside != crosses
        })
    }

    /// How far a line of the given width stays from the edge. None when it is not inside.
    fn gap(&self, line: (Pt, Pt), width: f64) -> Option<f64> {
        let nearest = self
            .0
            .iter()
            .map(|&piece| between(line, piece))
            .fold(f64::INFINITY, f64::min);
        (self.contains(line.0) && self.contains(line.1) && nearest > 0.0)
            .then_some(nearest - width / 2.0)
    }
}

/// The outline's lines and arcs as operations, and its shape for the checks.
fn draw(corners: &[Pt], radius: f64, width: f64) -> Result<(Vec<Value>, Shape), String> {
    let n = corners.len();
    let op = |shape: &str, points: &[Pt]| {
        let points: Vec<[i64; 2]> = points.iter().map(|p| [nm(p.0), nm(p.1)]).collect();
        json!({"op": "edge", "shape": shape, "points": points, "width_nm": nm(width)})
    };
    // Where each corner's arc starts, its middle and end. A sharp corner is one point.
    let mut arcs: Vec<[Pt; 3]> = Vec::new();
    let mut cut = Vec::new();
    for i in 0..n {
        let (a, p, b) = (corners[(i + n - 1) % n], corners[i], corners[(i + 1) % n]);
        let unit = |q: Pt| ((q.0 - p.0) / dist(p, q), (q.1 - p.1) / dist(p, q));
        let (u, v) = (unit(a), unit(b));
        let half = (u.0 * v.0 + u.1 * v.1).clamp(-1.0, 1.0).acos() / 2.0;
        let straight = (std::f64::consts::FRAC_PI_2 - half).abs() < 1e-6;
        if radius == 0.0 || straight {
            arcs.push([p; 3]);
            cut.push(0.0);
            continue;
        }
        let t = radius / half.tan();
        let mid = ((u.0 + v.0) / 2.0, (u.1 + v.1) / 2.0);
        let len = mid.0.hypot(mid.1);
        let reach = radius / half.sin() - radius;
        arcs.push([
            (p.0 + u.0 * t, p.1 + u.1 * t),
            (p.0 + mid.0 / len * reach, p.1 + mid.1 / len * reach),
            (p.0 + v.0 * t, p.1 + v.1 * t),
        ]);
        cut.push(t);
    }
    let (mut ops, mut pieces) = (Vec::new(), Vec::new());
    for i in 0..n {
        let j = (i + 1) % n;
        let side = dist(corners[i], corners[j]);
        if cut[i] + cut[j] > side + 1e-6 {
            return Err(format!(
                "A corner radius of {} mm does not fit the side from {}, {} to {}, {}, which is {} mm long.",
                num(radius), num(corners[i].0), num(corners[i].1), num(corners[j].0), num(corners[j].1), num(side)
            ));
        }
        let [start, mid, end] = arcs[i];
        if cut[i] > 0.0 {
            ops.push(op("arc", &[start, mid, end]));
            pieces.extend(flatten(start, mid, end));
        }
        let next = arcs[j][0];
        if (nm(end.0), nm(end.1)) != (nm(next.0), nm(next.1)) {
            ops.push(op("line", &[end, next]));
            pieces.push((end, next));
        }
    }
    Ok((ops, Shape(pieces)))
}

/// Straight pieces along the arc through three points, the middle one halfway.
fn flatten(start: Pt, mid: Pt, end: Pt) -> Vec<(Pt, Pt)> {
    let chord = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    let (half, rise) = (dist(start, end) / 2.0, dist(chord, mid));
    let r = (half * half + rise * rise) / (2.0 * rise);
    let k = r / rise;
    let c = (mid.0 + (chord.0 - mid.0) * k, mid.1 + (chord.1 - mid.1) * k);
    let angle = |p: Pt| (p.1 - c.1).atan2(p.0 - c.0);
    let (from, mut sweep) = (angle(start), angle(end) - angle(start));
    if sweep.abs() > std::f64::consts::PI {
        sweep -= sweep.signum() * std::f64::consts::TAU;
    }
    let at = |i: usize| {
        if i == 0 {
            return start;
        }
        if i == ARC_STEPS {
            return end;
        }
        let a = from + sweep * i as f64 / ARC_STEPS as f64;
        (c.0 + r * a.cos(), c.1 + r * a.sin())
    };
    (0..ARC_STEPS).map(|i| (at(i), at(i + 1))).collect()
}

/// Splits the drawn items into closed shapes by their touching ends.
fn shapes(items: &[EdgeItem]) -> Vec<Vec<&EdgeItem>> {
    let mut groups: Vec<Vec<&EdgeItem>> = Vec::new();
    for item in items {
        let touches = |other: &&EdgeItem| match (item.ends, other.ends) {
            (Some(a), Some(b)) => a.iter().any(|p| b.iter().any(|q| dist(*p, *q) <= JOIN_MM)),
            _ => false,
        };
        let (joined, mut rest): (Vec<_>, Vec<_>) = groups
            .into_iter()
            .partition(|g: &Vec<&EdgeItem>| g.iter().any(touches));
        let mut group: Vec<&EdgeItem> = joined.into_iter().flatten().collect();
        group.push(item);
        rest.push(group);
        groups = rest;
    }
    groups
}

fn extent(items: &[&EdgeItem]) -> Option<BBox> {
    let mut out = None;
    for b in items.iter().filter_map(|i| i.extent) {
        BBox::add(&mut out, b.min_x, b.min_y);
        BBox::add(&mut out, b.max_x, b.max_y);
    }
    out
}

fn size(b: &BBox) -> String {
    format!("{} x {} mm", num(b.width()), num(b.height()))
}

/// The corners a request asks for, without repeats.
fn corners(board: &Board, request: &Value) -> Result<Vec<Pt>, String> {
    if let Some(points) = request.get("points").and_then(Value::as_array) {
        if f(request, "width_mm").or(f(request, "height_mm")).is_some() {
            return Err("Give points or a width and height, not both.".into());
        }
        let mut out: Vec<Pt> = Vec::new();
        for p in points {
            let p = p[0].as_f64().zip(p[1].as_f64());
            let p = p.ok_or("Every point needs an x and a y in mm.")?;
            if out.last().is_none_or(|q| dist(*q, p) > 1e-6) {
                out.push(p);
            }
        }
        while out.len() > 1 && dist(out[0], out[out.len() - 1]) <= 1e-6 {
            out.pop();
        }
        let area: f64 = (0..out.len())
            .map(|i| {
                let (a, b) = (out[i], out[(i + 1) % out.len()]);
                a.0 * b.1 - b.0 * a.1
            })
            .sum::<f64>()
            / 2.0;
        if out.len() < 3 || area.abs() < 0.01 {
            return Err("An outline needs at least three points that enclose an area.".into());
        }
        if crosses_itself(&out) {
            return Err("The outline crosses itself.".into());
        }
        return Ok(out);
    }
    let (Some(w), Some(h)) = (f(request, "width_mm"), f(request, "height_mm")) else {
        return Err("Give a width and height, or points.".into());
    };
    if w < 0.1 || h < 0.1 {
        return Err("Width and height must be at least 0.1 mm.".into());
    }
    let x = f(request, "x_mm").unwrap_or(board.outline.map_or(ORIGIN.0, |o| o.min_x));
    let y = f(request, "y_mm").unwrap_or(board.outline.map_or(ORIGIN.1, |o| o.min_y));
    Ok(vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
}

pub fn plan(board: &Board, rules: &Rules, request: &Value) -> Plan {
    let mut plan = Plan::default();
    if let Err(e) = fill(board, rules, request, &mut plan) {
        plan.errors.push(e);
        plan.ops.clear();
    }
    plan
}

fn fill(board: &Board, rules: &Rules, request: &Value, plan: &mut Plan) -> Result<(), String> {
    let corners = corners(board, request)?;
    let radius = f(request, "corner_radius_mm").unwrap_or(0.0);
    if radius < 0.0 {
        return Err("The corner radius cannot be negative.".into());
    }
    let width = rules.edge_width();
    let (mut ops, shape) = draw(&corners, radius, width)?;
    let mut new = None;
    for (a, _) in &shape.0 {
        BBox::add(&mut new, a.0, a.1);
    }
    let new = new.ok_or("The outline is empty.")?;
    let square = request.get("points").is_none_or(Value::is_null) && radius == 0.0;
    if square {
        // One rectangle is easier to change by hand than four lines.
        ops = vec![json!({
            "op": "edge", "shape": "rect", "width_nm": nm(width),
            "points": [[nm(new.min_x), nm(new.min_y)], [nm(new.max_x), nm(new.max_y)]],
        })];
    }

    let mut groups = shapes(&board.edge_items);
    let area = |g: &Vec<&EdgeItem>| extent(g).map_or(0.0, |b| b.width() * b.height());
    groups.sort_by(|a, b| area(b).total_cmp(&area(a)));
    let mut verb = "Draw a".to_string();
    if !groups.is_empty() {
        let outer = groups.remove(0);
        let old = extent(&outer).ok_or("The present outline could not be read.")?;
        let inside = |b: &BBox| {
            b.min_x >= old.min_x - JOIN_MM
                && b.min_y >= old.min_y - JOIN_MM
                && b.max_x <= old.max_x + JOIN_MM
                && b.max_y <= old.max_y + JOIN_MM
        };
        if groups.iter().any(|g| extent(g).is_none_or(|b| !inside(&b))) {
            return Err("Edge.Cuts holds several separate shapes, so it is not clear which one is the outline. Ask the user to tidy it in KiCad.".into());
        }
        if request["replace"] != true {
            return Err(format!(
                "The board already has an outline of {} at {}, {}. Set replace=true to replace it.",
                size(&old),
                num(old.min_x),
                num(old.min_y)
            ));
        }
        if outer.iter().any(|i| i.locked) {
            return Err(
                "The present outline is locked. Ask the user to unlock it in KiCad first.".into(),
            );
        }
        if outer.iter().any(|i| i.uuid.is_empty()) {
            return Err("The present outline has no ids. Have the user save the board in this KiCad version first.".into());
        }
        if !groups.is_empty() {
            plan.warnings.push(format!(
                "{} cut-outs inside the outline stay as they are.",
                groups.len()
            ));
            let lost = groups.iter().filter_map(|g| extent(g)).filter(|b| {
                [
                    (b.min_x, b.min_y),
                    (b.max_x, b.min_y),
                    (b.max_x, b.max_y),
                    (b.min_x, b.max_y),
                ]
                .iter()
                .any(|p| !shape.contains(*p))
            });
            let lost = lost.count();
            if lost > 0 {
                plan.warnings.push(format!(
                    "{lost} of them reach outside the new outline. Have the user move or delete them in KiCad."
                ));
            }
        }
        let grown = new.min_x < old.min_x - JOIN_MM
            || new.min_y < old.min_y - JOIN_MM
            || new.max_x > old.max_x + JOIN_MM
            || new.max_y > old.max_y + JOIN_MM;
        if grown && board.zones.iter().any(|z| z.keepout.is_none()) {
            plan.warnings.push(
                "Copper zones keep their own corners. Use edit_zone to extend them over the larger board."
                    .into(),
            );
        }
        verb = format!("Replace the {} outline with a", size(&old));
        let uuids: Vec<&str> = outer.iter().map(|i| i.uuid.as_str()).collect();
        plan.ops.push(json!({"op": "delete", "uuids": uuids}));
    }
    let of_parts = board.outline_items - board.edge_items.len().min(board.outline_items);
    if of_parts > 0 {
        plan.warnings.push(format!(
            "{of_parts} more shapes on Edge.Cuts belong to footprints and stay."
        ));
    }
    plan.ops.extend(ops);
    check(board, &shape, rules.edge_clearance(), plan);
    plan.summary = format!(
        "{verb} {} outline from {}, {} to {}, {}{}",
        size(&new),
        num(new.min_x),
        num(new.min_y),
        num(new.max_x),
        num(new.max_y),
        if radius > 0.0 {
            format!(" with {} mm corners", num(radius))
        } else {
            String::new()
        }
    );
    Ok(())
}

/// Warns about copper outside the shape or too close to its edge.
fn check(board: &Board, shape: &Shape, clearance: f64, plan: &mut Plan) {
    let (mut out, mut near) = (BTreeSet::new(), BTreeSet::new());
    let mut note = |what: String, gap: Option<f64>| match gap {
        None => {
            out.insert(what);
        }
        Some(g) if g < clearance - 1e-6 => {
            near.insert(what);
        }
        _ => {}
    };
    for part in &board.footprints {
        if part.pads.is_empty() && !shape.contains((part.x, part.y)) {
            note(part.reference.clone(), None);
        }
        for pad in &part.pads {
            let (hx, hy) = (pad.size.0 / 2.0, pad.size.1 / 2.0);
            let c = [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)]
                .map(|p| crate::board::place(pad.at, pad.angle, p));
            for i in 0..4 {
                note(
                    part.reference.clone(),
                    shape.gap((c[i], c[(i + 1) % 4]), 0.0),
                );
            }
        }
    }
    for t in &board.tracks {
        note(
            format!("tracks of {}", t.net),
            shape.gap((t.start, t.end), t.width),
        );
    }
    for v in &board.vias {
        note(
            format!("vias of {}", v.net),
            shape.gap((v.at, v.at), v.size),
        );
    }
    let near: Vec<&String> = near.difference(&out).collect();
    let out: Vec<&String> = out.iter().collect();
    if !out.is_empty() {
        plan.warnings.push(format!(
            "Partly or wholly outside the new outline: {}.",
            names(&out)
        ));
    }
    if !near.is_empty() {
        plan.warnings.push(format!(
            "Closer to the new edge than the {} mm rule: {}.",
            num(clearance),
            names(&near)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::parse_board;

    const PARTS: &str = r#"
      (footprint "R" (layer "F.Cu") (at 105 105) (property "Reference" "R1")
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net "A")))
      (footprint "R" (layer "F.Cu") (at 118 105) (property "Reference" "R2")
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net "A")))
      (segment (start 105 105) (end 118 105) (width 0.2) (layer "F.Cu") (net "A") (uuid "t1"))"#;

    fn board(edges: &str) -> Board {
        parse_board(&format!(
            r#"(kicad_pcb (version 20260101) (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user)) {PARTS} {edges})"#
        ))
        .unwrap()
    }

    fn line(id: &str, a: Pt, b: Pt) -> String {
        format!(
            r#"(gr_line (start {} {}) (end {} {}) (layer "Edge.Cuts") (uuid "{id}"))"#,
            a.0, a.1, b.0, b.1
        )
    }

    fn square(id: &str, x: f64, y: f64, s: f64) -> String {
        let p = [(x, y), (x + s, y), (x + s, y + s), (x, y + s)];
        // Out of order, so that groups have to be merged.
        [0, 2, 1, 3]
            .map(|i| line(&format!("{id}{i}"), p[i], p[(i + 1) % 4]))
            .concat()
    }

    fn run(b: &Board, request: Value) -> Plan {
        plan(b, &Rules::default(), &request)
    }

    #[test]
    fn draws_a_rectangle_on_an_empty_board() {
        let p = run(&board(""), json!({"width_mm": 20, "height_mm": 10}));
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(
            p.ops,
            [json!({"op": "edge", "shape": "rect", "width_nm": 50_000,
                         "points": [[100_000_000, 100_000_000], [120_000_000, 110_000_000]]})]
        );
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert!(p.summary.contains("20 x 10 mm"), "{}", p.summary);
    }

    #[test]
    fn rounds_corners_with_arcs_that_meet_the_lines() {
        let p = run(
            &board(""),
            json!({"width_mm": 20, "height_mm": 10, "corner_radius_mm": 2}),
        );
        assert_eq!(p.ops.len(), 8);
        // Every piece starts where the one before it ended.
        for i in 0..8 {
            let last = p.ops[i]["points"].as_array().unwrap().last().unwrap();
            assert_eq!(last, &p.ops[(i + 1) % 8]["points"][0]);
        }
        let mid = &p.ops[0]["points"][1];
        let r = 2.0 - 2.0 / 2f64.sqrt();
        assert_eq!(mid, &json!([nm(100.0 + r), nm(100.0 + r)]));
        let full = run(
            &board(""),
            json!({"width_mm": 20, "height_mm": 10, "corner_radius_mm": 5}),
        );
        assert_eq!(full.ops.len(), 6); // the short sides are all arc
        let big = run(
            &board(""),
            json!({"width_mm": 20, "height_mm": 10, "corner_radius_mm": 6}),
        );
        assert!(big.errors[0].contains("does not fit") && big.ops.is_empty());
    }

    #[test]
    fn rounds_inner_corners_too() {
        let l = json!([
            [100, 100],
            [130, 100],
            [130, 110],
            [110, 110],
            [110, 130],
            [100, 130],
            [100, 100]
        ]);
        let p = run(&board(""), json!({"points": l, "corner_radius_mm": 1}));
        assert_eq!(p.ops.len(), 12);
        let arc = p
            .ops
            .iter()
            .find(|o| o["points"][0] == json!([111_000_000, 110_000_000]));
        let r = 1.0 - 1.0 / 2f64.sqrt();
        // The inner corner's arc bulges into the notch, away from the board.
        assert_eq!(
            arc.unwrap()["points"][1],
            json!([nm(110.0 + r), nm(110.0 + r)])
        );
    }

    #[test]
    fn names_what_is_outside_or_too_close() {
        let p = run(&board(""), json!({"width_mm": 15, "height_mm": 10}));
        assert!(p.warnings[0].contains("R2") && p.warnings[0].contains("tracks of A"));
        assert!(!p.warnings[0].contains("R1"));
        let p = run(&board(""), json!({"width_mm": 18.8, "height_mm": 10}));
        assert_eq!(p.warnings.len(), 1);
        assert!(
            p.warnings[0].contains("0.5 mm rule: R2."),
            "{:?}",
            p.warnings
        );
        // Both ends are inside, but the track crosses the notch.
        let u = json!([
            [100, 100],
            [120, 100],
            [120, 110],
            [115, 110],
            [115, 104],
            [110, 104],
            [110, 110],
            [100, 110]
        ]);
        let p = run(&board(""), json!({"points": u}));
        assert_eq!(
            p.warnings,
            ["Partly or wholly outside the new outline: tracks of A."]
        );
    }

    #[test]
    fn replaces_only_the_outer_shape() {
        let b = board(&(square("a", 100.0, 100.0, 30.0) + &square("b", 110.0, 110.0, 5.0)));
        let ask = |extra: Value| {
            let mut r = json!({"width_mm": 40, "height_mm": 40});
            r.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            run(&b, r)
        };
        let refused = ask(json!({}));
        assert!(refused.errors[0].contains("30 x 30 mm at 100, 100") && refused.ops.is_empty());
        let p = ask(json!({"replace": true}));
        let mut ids: Vec<&str> = p.ops[0]["uuids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u.as_str().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, ["a0", "a1", "a2", "a3"]);
        assert_eq!(
            p.warnings,
            ["1 cut-outs inside the outline stay as they are."]
        );
        let small = ask(json!({"replace": true, "width_mm": 12}));
        assert!(small.warnings.iter().any(|w| w.contains("reach outside")));
    }

    #[test]
    fn refuses_unclear_or_locked_outlines() {
        let two = board(&(square("a", 100.0, 100.0, 30.0) + &square("b", 140.0, 100.0, 5.0)));
        let r = json!({"width_mm": 40, "height_mm": 40, "replace": true});
        assert!(run(&two, r.clone()).errors[0].contains("several separate shapes"));
        let locked = board(
            r#"(gr_rect (start 100 100) (end 130 130) (locked yes) (layer "Edge.Cuts") (uuid "a"))"#,
        );
        assert!(run(&locked, r).errors[0].contains("locked"));
        let none = board("");
        for bad in [
            json!({"width_mm": 40}),
            json!({"width_mm": 0, "height_mm": 5}),
            json!({"points": [[0, 0], [1, 0], [0, 0]]}),
            json!({"points": [[0, 0], [9, 9], [9, 0], [0, 9]]}),
            json!({"points": [[0, 0], [9, 9], [9, 0]], "width_mm": 4}),
            json!({"width_mm": 9, "height_mm": 9, "corner_radius_mm": -1}),
        ] {
            assert_eq!(run(&none, bad.clone()).errors.len(), 1, "{bad}");
        }
    }
}
