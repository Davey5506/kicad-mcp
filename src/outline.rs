//! Draws or replaces the board outline on Edge.Cuts and says what no longer
//! fits inside it.

use std::collections::BTreeSet;
use std::f64::consts::TAU;

use serde_json::{json, Value};

use crate::board::{circle, BBox, Board, EdgeItem};
use crate::edit::{f, nm, Plan};
use crate::rules::Rules;
use crate::table::num;
use crate::views::names;

type Pt = (f64, f64);

/// Ends of outline lines this close belong together, in mm.
const JOIN_MM: f64 = 0.01;
/// Straight pieces that stand in for a rounded corner in the checks.
const ARC_STEPS: usize = 32;
/// A rounded corner that bulges less than this stays sharp, in mm.
const FLAT_MM: f64 = 0.0001;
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
    /// Whether parts of the edge that are not neighbours cross or touch.
    fn touches_itself(&self) -> bool {
        let n = self.0.len();
        (0..n).any(|i| {
            (i + 2..n)
                .filter(|j| (j + 1) % n != i)
                .any(|j| between(self.0[i], self.0[j]) < 1e-6)
        })
    }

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
        if half < 1e-4 {
            return Err(format!(
                "The outline doubles back on itself at {}, {}.",
                num(p.0),
                num(p.1)
            ));
        }
        if radius * (1.0 - half.sin()) < FLAT_MM {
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
    let shape = Shape(pieces);
    if shape.touches_itself() {
        return Err("The outline crosses or touches itself.".into());
    }
    Ok((ops, shape))
}

/// Straight pieces along the arc through three points.
fn flatten(start: Pt, mid: Pt, end: Pt) -> Vec<(Pt, Pt)> {
    let Some((c, r)) = circle(start, mid, end) else {
        return vec![(start, end)];
    };
    let angle = |p: Pt| (p.1 - c.1).atan2(p.0 - c.0);
    let from = angle(start);
    let turn = |p: Pt| (angle(p) - from).rem_euclid(TAU);
    let mut sweep = turn(end);
    if turn(mid) > sweep {
        sweep -= TAU; // the arc goes the other way round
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

/// Whether the items form one closed line: exactly two of them meet at every point.
fn closed(items: &[&EdgeItem]) -> bool {
    let ends: Vec<[Pt; 2]> = items.iter().filter_map(|i| i.ends).collect();
    if ends.is_empty() {
        return items.len() == 1; // a rectangle, circle or polygon
    }
    // Ends that belong together, each with the number of items that leave from there.
    let mut points: Vec<(Vec<Pt>, usize)> = Vec::new();
    for [a, b] in &ends {
        // Imported outlines can hold pieces shorter than the gap allowed here: they only join.
        let short = dist(*a, *b) <= JOIN_MM;
        for group in if short {
            vec![vec![*a, *b]]
        } else {
            vec![vec![*a], vec![*b]]
        } {
            let near = |(have, _): &(Vec<Pt>, usize)| {
                have.iter()
                    .any(|p| group.iter().any(|q| dist(*p, *q) <= JOIN_MM))
            };
            let (joined, mut rest): (Vec<_>, Vec<_>) = points.into_iter().partition(near);
            let mut all = (group, usize::from(!short));
            for (have, count) in joined {
                all.0.extend(have);
                all.1 += count;
            }
            rest.push(all);
            points = rest;
        }
    }
    ends.len() == items.len() && points.iter().all(|p| p.1 == 2)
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

fn box_corners(b: &BBox) -> [Pt; 4] {
    [
        (b.min_x, b.min_y),
        (b.max_x, b.min_y),
        (b.max_x, b.max_y),
        (b.min_x, b.max_y),
    ]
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
        if f(request, "x_mm").or(f(request, "y_mm")).is_some() {
            return Err("Points are board positions, so leave out x_mm and y_mm.".into());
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

/// `live` says that the board came from KiCad just now and not from the saved file.
pub fn plan(board: &Board, rules: &Rules, live: bool, request: &Value) -> Plan {
    let mut plan = Plan::default();
    if !live {
        plan.errors.push(
            "KiCad did not send the live board, so its present outline is not known. Try again."
                .into(),
        );
        return plan;
    }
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
        // A leftover piece of a broken outline must not pass for a cut-out.
        let same = |b: BBox| b.width() * b.height() > 0.999 * old.width() * old.height();
        let broken = |g: &Vec<&EdgeItem>| !closed(g) || extent(g).is_none_or(same);
        if !groups.is_empty() && (!closed(&outer) || groups.iter().any(broken)) {
            return Err("The present outline or a cut-out in it is not one closed line, or is drawn twice. Ask the user to tidy Edge.Cuts in KiCad.".into());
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
                let c = box_corners(b);
                (0..4).any(|i| shape.gap((c[i], c[(i + 1) % 4]), 0.0).is_none())
            });
            let lost = lost.count();
            if lost > 0 {
                plan.warnings.push(format!(
                    "{lost} of them reach the new edge or lie outside it. Have the user check them in KiCad."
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
    if rules.has_custom(&["edge_clearance"]) {
        plan.warnings.push(
            "The project has custom edge clearance rules, which are not applied here. Use run_drc afterwards."
                .into(),
        );
    }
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
    let mut over = BTreeSet::new();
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
        if let Some(body) = part.courtyard_at((part.x, part.y), part.rotation) {
            let c = box_corners(&body);
            if (0..4).any(|i| shape.gap((c[i], c[(i + 1) % 4]), 0.0).is_none()) {
                over.insert(part.reference.clone());
            }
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
        let pieces = match t.mid {
            Some(mid) => flatten(t.start, mid, t.end),
            None => vec![(t.start, t.end)],
        };
        for piece in pieces {
            note(format!("tracks of {}", t.net), shape.gap(piece, t.width));
        }
    }
    for v in &board.vias {
        note(
            format!("vias of {}", v.net),
            shape.gap((v.at, v.at), v.size),
        );
    }
    let near: Vec<&String> = near.difference(&out).collect();
    let over: Vec<&String> = over.difference(&out).collect();
    if !over.is_empty() {
        plan.warnings.push(format!(
            "The courtyard reaches over the new edge, which is normal only for edge connectors: {}.",
            names(&over)
        ));
    }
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
        plan(b, &Rules::default(), true, &request)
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
        assert!(small.warnings.iter().any(|w| w.contains("lie outside")));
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
            json!({"points": [[0, 0], [9, 9], [9, 0]], "x_mm": 4}),
            // Pinched at 10, 10.
            json!({"points": [[0, 0], [10, 10], [20, 0], [20, 20], [10, 10], [0, 20]]}),
            // A spike without width.
            json!({"points": [[0, 0], [9, 0], [15, 0], [9, 0], [9, 9], [0, 9]]}),
            json!({"width_mm": 9, "height_mm": 9, "corner_radius_mm": -1}),
        ] {
            assert_eq!(run(&none, bad.clone()).errors.len(), 1, "{bad}");
        }
    }
    #[test]
    fn broken_outlines_are_not_taken_for_cut_outs() {
        let r = json!({"width_mm": 40, "height_mm": 40, "replace": true});
        let c = [
            (100.0, 100.0),
            (130.0, 100.0),
            (130.0, 130.0),
            (100.0, 130.0),
        ];
        // Two L shapes with gaps at opposite corners.
        let gaps = [
            line("a", (100.1, 100.0), c[1]),
            line("b", c[1], (130.0, 129.9)),
            line("c", (129.9, 130.0), c[3]),
            line("d", c[3], (100.0, 100.1)),
        ];
        let twice = square("a", 100.0, 100.0, 30.0)
            + r#"(gr_rect (start 100 100) (end 130 130) (layer "Edge.Cuts") (uuid "r"))"#;
        let stray = square("a", 100.0, 100.0, 30.0) + &line("s", (110.0, 110.0), (120.0, 115.0));
        for edges in [gaps.concat(), twice, stray] {
            let p = run(&board(&edges), r.clone());
            assert!(p.errors[0].contains("tidy"), "{:?}", p.errors);
            assert!(p.ops.is_empty());
        }
    }

    #[test]
    fn tiny_pieces_of_an_imported_outline_are_fine() {
        let edges = [
            line("a", (100.0, 100.0), (130.0, 100.0)),
            line("b", (130.0, 100.0), (130.0, 130.0)),
            line("t", (130.0, 130.0), (129.992, 130.0)),
            line("c", (129.992, 130.0), (100.0, 130.0)),
            line("d", (100.0, 130.0), (100.0, 100.0)),
            square("h", 110.0, 110.0, 5.0),
        ];
        let p = run(
            &board(&edges.concat()),
            json!({"width_mm": 40, "height_mm": 40, "replace": true}),
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.ops[0]["uuids"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn needs_the_live_board() {
        let r = json!({"width_mm": 40, "height_mm": 40});
        let p = plan(&board(""), &Rules::default(), false, &r);
        assert!(p.errors[0].contains("live board") && p.ops.is_empty());
    }

    #[test]
    fn a_nearly_straight_corner_gets_no_arc() {
        let points = json!([
            [100, 100],
            [110, 100.0001],
            [120, 100],
            [120, 110],
            [100, 110]
        ]);
        let p = run(&board(""), json!({"points": points, "corner_radius_mm": 1}));
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let arcs = p.ops.iter().filter(|o| o["shape"] == "arc").count();
        assert_eq!((arcs, p.ops.len()), (4, 9));
    }

    #[test]
    fn checks_bodies_cut_outs_and_curved_tracks() {
        let ask = |edges: &str, r: Value| run(&board(edges), r).warnings.join(" ");
        let body = r#"(footprint "M" (layer "F.Cu") (at 105 107) (property "Reference" "U9")
            (fp_rect (start -2 -2) (end 20 2) (layer "F.CrtYd"))
            (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net "A")))"#;
        let r = json!({"width_mm": 24, "height_mm": 20});
        assert!(ask(body, r.clone()).contains("courtyard reaches over the new edge"));
        assert!(!ask("", r).contains("courtyard"));

        // The notch passes between the cut-out's corners.
        let cut = square("a", 100.0, 100.0, 40.0)
            + r#"(gr_rect (start 105 115) (end 125 125) (layer "Edge.Cuts") (uuid "c"))"#;
        let notch = json!([
            [100, 100],
            [140, 100],
            [140, 140],
            [117, 140],
            [117, 118],
            [112, 118],
            [112, 140],
            [100, 140]
        ]);
        assert!(ask(&cut, json!({"points": notch, "replace": true})).contains("reach the new edge"));

        // Only the curve leaves the board, not the straight line between its ends.
        let arc = r#"(arc (start 101 108) (mid 101.5 101.5) (end 108 101) (width 0.2) (layer "F.Cu") (net "C") (uuid "t"))"#;
        let round = json!({"width_mm": 40, "height_mm": 40, "corner_radius_mm": 8});
        assert!(ask(arc, round).contains("tracks of C"));
    }
}
