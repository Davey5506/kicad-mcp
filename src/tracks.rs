//! Plans new tracks and vias, and which routing to delete.

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::board::{circle, Board, Pad, Track};
use crate::edit::{copper_at, f, nm, s, seg_distance, Plan, TOUCH_MM};
use crate::table::num;

type Point = (f64, f64);

/// How many messages of one sort are spelled out.
const MESSAGE_LIMIT: usize = 12;

/// A new track or via, with the number of the route it belongs to.
struct Piece {
    route: usize,
    net: String,
    a: Point,
    b: Point,
    width: f64,
    /// None for a via, which is on every layer.
    layer: Option<String>,
}

impl Piece {
    fn on(&self, layer: &str) -> bool {
        self.layer.as_deref().is_none_or(|l| l == layer)
    }

    fn describe(&self) -> String {
        match &self.layer {
            Some(l) => format!("The track from {} to {} on {l}", at(self.a), at(self.b)),
            None => format!("The via at {}", at(self.a)),
        }
    }
}

fn at(p: Point) -> String {
    format!("({}, {})", num(p.0), num(p.1))
}

fn cross(a: Point, b: Point, c: Point) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

/// Distance between two line segments, in mm.
fn between(a: Point, b: Point, c: Point, d: Point) -> f64 {
    let apart = |p: f64, q: f64| (p > 0.0 && q < 0.0) || (p < 0.0 && q > 0.0);
    if apart(cross(a, b, c), cross(a, b, d)) && apart(cross(c, d, a), cross(c, d, b)) {
        return 0.0;
    }
    seg_distance(a, c, d)
        .min(seg_distance(b, c, d))
        .min(seg_distance(c, a, b))
        .min(seg_distance(d, a, b))
}

/// Distance between a line segment and a pad, in mm.
fn to_pad(pad: &Pad, a: Point, b: Point) -> f64 {
    // A rounded pad is a smaller rectangle, or a line or point, grown by the radius.
    let r = pad.radius;
    if pad.contains(a, -r) || pad.contains(b, -r) {
        return 0.0;
    }
    let (sin, cos) = pad.angle.to_radians().sin_cos();
    let corner = |sx: f64, sy: f64| {
        let (x, y) = (sx * (pad.size.0 / 2.0 - r), sy * (pad.size.1 / 2.0 - r));
        (pad.at.0 + cos * x + sin * y, pad.at.1 - sin * x + cos * y)
    };
    let c = [
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    ];
    (0..4)
        .map(|i| between(a, b, c[i], c[(i + 1) % 4]))
        .fold(f64::MAX, f64::min)
        - r
}

/// A track as straight lines. An arc becomes short chords.
fn lines(t: &Track) -> Vec<(Point, Point)> {
    use std::f64::consts::TAU;
    let Some((m, (c, r))) = t.mid.and_then(|m| Some((m, circle(t.start, m, t.end)?))) else {
        return vec![(t.start, t.end)];
    };
    let angle = |p: Point| (p.1 - c.1).atan2(p.0 - c.0);
    let from = angle(t.start);
    let turn = |p: Point| (angle(p) - from).rem_euclid(TAU);
    // The middle point tells which way round the arc goes.
    let sweep = match turn(t.end) {
        end if turn(m) < end => end,
        end => end - TAU,
    };
    // Few enough degrees each that the chords stay within a hundredth of the radius.
    let steps = (sweep.abs() / 0.25).ceil().max(1.0) as usize;
    let on = |i: usize| match i {
        0 => t.start,
        i if i == steps => t.end,
        i => {
            let a = from + sweep * i as f64 / steps as f64;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        }
    };
    (0..steps).map(|i| (on(i), on(i + 1))).collect()
}

fn short(net: &str, other: &str) -> bool {
    !other.is_empty() && other != net
}

/// Adds what a new piece touches on the board: certain shorts to `errors`, and to
/// `warnings` where only the edge meets a pad, whose corners may be rounded.
fn clashes(board: &Board, piece: &Piece, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    let half = piece.width / 2.0;
    let what = piece.describe();
    let net = &piece.net;
    for fp in &board.footprints {
        for pad in &fp.pads {
            if !short(net, &pad.net)
                || !board
                    .copper_layers
                    .iter()
                    .any(|l| piece.on(l) && pad.on_layer(l))
            {
                continue;
            }
            let reach = pad.size.0.hypot(pad.size.1) / 2.0 + half;
            if seg_distance(pad.at, piece.a, piece.b) > reach {
                continue;
            }
            let d = to_pad(pad, piece.a, piece.b);
            let name = format!("pad {}.{} on net {}", fp.reference, pad.number, pad.net);
            if d <= TOUCH_MM {
                errors.push(format!(
                    "{what} touches {name}, which would short it to {net}."
                ));
            } else if d < half - TOUCH_MM {
                warnings.push(format!("{what} may touch the edge of {name}."));
            }
        }
    }
    for t in &board.tracks {
        if !short(net, &t.net) || !piece.on(&t.layer) {
            continue;
        }
        let d = lines(t)
            .into_iter()
            .map(|(c, d)| between(piece.a, piece.b, c, d))
            .fold(f64::MAX, f64::min);
        if d < half + t.width / 2.0 - TOUCH_MM {
            errors.push(format!(
                "{what} touches a track on net {} near {}, which would short it to {net}.",
                t.net,
                at(t.start)
            ));
        }
    }
    for v in &board.vias {
        if short(net, &v.net)
            && seg_distance(v.at, piece.a, piece.b) < half + v.size / 2.0 - TOUCH_MM
        {
            errors.push(format!(
                "{what} touches a via at {} on net {}, which would short it to {net}.",
                at(v.at),
                v.net
            ));
        }
    }
}

/// Keeps the first messages and counts the rest.
fn capped(mut messages: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    messages.retain(|m| seen.insert(m.clone()));
    let more = messages.len().saturating_sub(MESSAGE_LIMIT);
    if more > 0 {
        messages.truncate(MESSAGE_LIMIT);
        messages.push(format!("And {more} more like these."));
    }
    messages
}

/// Reads one route into pieces and returns its two ends with their layers. An end
/// with a via of its own has no layer: a via often ends in a zone.
fn read(
    board: &Board,
    route: &Value,
    number: usize,
    name: &str,
    pieces: &mut Vec<Piece>,
    errors: &mut Vec<String>,
) -> Vec<(Point, Option<String>)> {
    let net = s(route, "net").unwrap_or("");
    let width = f(route, "width_mm").unwrap_or(0.25);
    let diameter = f(route, "via_diameter_mm").unwrap_or(0.6);
    let drill = f(route, "via_drill_mm").unwrap_or(0.3);
    let mut layer = s(route, "layer").unwrap_or("F.Cu").to_string();
    if !board.net_names().iter().any(|n| n == net) {
        errors.push(format!(
            "{name}There is no net {net:?} on the board. Use list_nets to find its name."
        ));
    }
    let known = |l: &str| board.copper_layers.iter().any(|c| c == l);
    let not_copper = |l: &str| {
        let all = board.copper_layers.join(", ");
        format!("{name}{l} is not a copper layer of this board: {all}.")
    };
    if !known(&layer) {
        errors.push(not_copper(&layer));
    }
    if width.is_nan() || width <= 0.0 {
        errors.push(format!("{name}Track width must be more than 0 mm."));
    }
    let given = route.get("points").and_then(Value::as_array);
    let mut points: Vec<(Point, String, bool)> = Vec::new();
    for p in given.into_iter().flatten() {
        let (Some(x), Some(y)) = (
            p.get(0).and_then(Value::as_f64),
            p.get(1).and_then(Value::as_f64),
        ) else {
            errors.push(format!("{name}A point needs x and y in mm, not {p}."));
            continue;
        };
        let before = layer.clone();
        if let Some(to) = p.get(2).and_then(Value::as_str) {
            if !known(to) {
                errors.push(not_copper(to));
            }
            layer = to.to_string();
        }
        points.push(((x, y), before.clone(), before != layer));
    }
    let vias = points.iter().filter(|p| p.2).count();
    if points.len() < 2 && vias == 0 {
        errors.push(format!("{name}A track needs at least two points."));
    }
    if vias > 0 && (drill.is_nan() || drill <= 0.0 || diameter.is_nan() || diameter <= drill) {
        errors.push(format!(
            "{name}The via diameter must be larger than its drill, and both more than 0 mm."
        ));
    }
    let piece = |a: Point, b: Point, width: f64, layer: Option<String>| Piece {
        route: number,
        net: net.to_string(),
        a,
        b,
        width,
        layer,
    };
    for (i, (p, _, via)) in points.iter().enumerate() {
        if *via {
            pieces.push(piece(*p, *p, diameter, None));
        }
        // A track to the next point is on the layer that point is reached on.
        if let Some((q, on, _)) = points.get(i + 1).filter(|q| q.0 != *p) {
            pieces.push(piece(*p, *q, width, Some(on.clone())));
        }
    }
    let end = |p: &(Point, String, bool)| (p.0, (!p.2).then(|| p.1.clone()));
    points
        .first()
        .into_iter()
        .chain(points.last())
        .map(end)
        .collect()
}

pub fn plan_routes(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let one = [request.clone()];
    let routes = match request.get("routes").and_then(Value::as_array) {
        Some(r) => r.as_slice(),
        None => &one,
    };
    if routes.is_empty() {
        plan.errors.push("Give at least one route.".into());
        return plan;
    }
    let (mut pieces, mut ends, mut errors, mut warnings) = (vec![], vec![], vec![], vec![]);
    for (i, route) in routes.iter().enumerate() {
        let name = match routes.len() {
            1 => String::new(),
            _ => format!("Route {} ({}): ", i + 1, s(route, "net").unwrap_or("?")),
        };
        let found = read(board, route, i, &name, &mut pieces, &mut errors);
        ends.extend(found.into_iter().map(|e| (i, e.0, e.1)));
    }

    for piece in &pieces {
        clashes(board, piece, &mut errors, &mut warnings);
        for p in [piece.a, piece.b] {
            if board.outline.is_some_and(|o| !o.contains(p.0, p.1)) {
                warnings.push(format!("Point {} is outside the board outline.", at(p)));
            }
        }
    }
    for (i, p) in pieces.iter().enumerate() {
        for q in &pieces[..i] {
            let layers = |l: &String| p.on(l) && q.on(l);
            if p.net != q.net
                && board.copper_layers.iter().any(layers)
                && between(p.a, p.b, q.a, q.b) < (p.width + q.width) / 2.0 - TOUCH_MM
            {
                errors.push(format!(
                    "{} on {} touches the new copper of {} near {}, which would short them.",
                    p.describe(),
                    p.net,
                    q.net,
                    at(q.a)
                ));
            }
        }
    }
    for (route, p, layer) in &ends {
        let Some(layer) = layer else { continue };
        let net = s(&routes[*route], "net").unwrap_or("");
        let meets = copper_at(board, *p, layer).iter().any(|(n, _)| n == net)
            || pieces.iter().any(|q| {
                let near = seg_distance(*p, q.a, q.b) <= q.width / 2.0 + TOUCH_MM;
                q.route != *route && q.net == net && q.on(layer) && near
            });
        if !meets {
            warnings.push(format!(
                "The track end at {} on {layer} does not meet any copper of {net}.",
                at(*p)
            ));
        }
    }

    for p in &pieces {
        let route = &routes[p.route];
        plan.ops.push(match &p.layer {
            Some(layer) => json!({
                "op": "track", "net": p.net, "layer": layer, "width_nm": nm(p.width),
                "start": [nm(p.a.0), nm(p.a.1)], "end": [nm(p.b.0), nm(p.b.1)],
            }),
            None => json!({
                "op": "via", "net": p.net, "x_nm": nm(p.a.0), "y_nm": nm(p.a.1),
                "diameter_nm": nm(p.width),
                "drill_nm": nm(f(route, "via_drill_mm").unwrap_or(0.3)),
            }),
        });
    }
    let vias = pieces.iter().filter(|p| p.layer.is_none()).count();
    let nets: HashSet<&str> = pieces.iter().map(|p| p.net.as_str()).collect();
    let on = match nets.len() {
        1 => pieces[0].net.clone(),
        n => format!("{n} nets"),
    };
    plan.summary = format!("Add {} on {on}", count(pieces.len() - vias, vias));
    plan.errors = capped(errors);
    plan.warnings = capped(warnings);
    plan
}

/// Such as "3 track segments and 1 via".
fn count(tracks: usize, vias: usize) -> String {
    let many = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match (tracks, vias) {
        (t, 0) => many(t, "track segment"),
        (0, v) => many(v, "via"),
        (t, v) => format!("{} and {}", many(t, "track segment"), many(v, "via")),
    }
}

pub fn plan_delete(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let net = s(request, "net");
    let layer = s(request, "layer");
    let vias = request["include_vias"].as_bool().unwrap_or(true) && layer.is_none();
    let area = request["area"].as_array().and_then(|a| {
        let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
        let [x1, y1, x2, y2] = v[..] else { return None };
        Some((x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)))
    });
    let points: Option<Vec<Point>> = request["points"].as_array().map(|all| {
        let xy = |p: &Value| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?));
        all.iter().filter_map(xy).collect()
    });
    if net.is_none() && area.is_none() && points.is_none() {
        plan.errors
            .push("Say which routing to delete: a net, an area or points on it.".into());
        return plan;
    }
    if let Some(net) = net.filter(|n| !board.net_names().iter().any(|b| b == n)) {
        plan.errors.push(format!(
            "There is no net {net:?} on the board. Use list_nets to find its name."
        ));
        return plan;
    }
    if let Some(l) = layer.filter(|l| !board.copper_layers.iter().any(|c| c == l)) {
        let all = board.copper_layers.join(", ");
        plan.errors
            .push(format!("{l} is not a copper layer of this board: {all}."));
        return plan;
    }
    let inside = |p: Point| {
        area.is_none_or(|(x1, y1, x2, y2)| p.0 >= x1 && p.0 <= x2 && p.1 >= y1 && p.1 <= y2)
    };
    let mut hit = vec![false; points.as_ref().map_or(0, Vec::len)];
    // A point picks what lies under it; every point has to pick something.
    let mut under = |reach: &dyn Fn(Point) -> bool| match &points {
        None => true,
        Some(points) => {
            let mut any = false;
            for (p, hit) in points.iter().zip(&mut hit) {
                if reach(*p) {
                    (any, *hit) = (true, true);
                }
            }
            any
        }
    };
    let (mut uuids, mut items, mut locked) = (vec![], vec![], 0);
    let (mut track_count, mut nets) = (0, HashSet::new());
    for t in &board.tracks {
        let fits = net.is_none_or(|n| n == t.net) && layer.is_none_or(|l| l == t.layer);
        let whole = inside(t.start) && inside(t.end) && t.mid.is_none_or(inside);
        let reach = |p: Point| {
            let near = |(a, b)| seg_distance(p, a, b) <= t.width / 2.0 + TOUCH_MM;
            lines(t).into_iter().any(near)
        };
        if !fits || !whole || t.uuid.is_empty() || !under(&reach) {
            continue;
        }
        if t.locked {
            locked += 1;
            continue;
        }
        track_count += 1;
        nets.insert(t.net.as_str());
        uuids.push(t.uuid.as_str());
        items.push(format!(
            "delete the {} track from {} to {} on {}",
            t.net,
            at(t.start),
            at(t.end),
            t.layer
        ));
    }
    for v in board.vias.iter().filter(|_| vias) {
        let reach = |p: Point| (v.at.0 - p.0).hypot(v.at.1 - p.1) <= v.size / 2.0 + TOUCH_MM;
        let fits = net.is_none_or(|n| n == v.net) && inside(v.at);
        if !fits || v.uuid.is_empty() || !under(&reach) {
            continue;
        }
        if v.locked {
            locked += 1;
            continue;
        }
        nets.insert(v.net.as_str());
        uuids.push(v.uuid.as_str());
        items.push(format!("delete the {} via at {}", v.net, at(v.at)));
    }
    for (p, _) in points.iter().flatten().zip(&hit).filter(|(_, hit)| !**hit) {
        plan.errors
            .push(format!("There is no routing to delete at {}.", at(*p)));
    }
    if locked > 0 {
        plan.warnings.push(format!(
            "{locked} locked items stay. Unlock them in KiCad to delete them."
        ));
    }
    if uuids.is_empty() {
        if plan.errors.is_empty() {
            let why = if locked > 0 {
                " that are not locked"
            } else {
                ""
            };
            plan.errors
                .push(format!("There are no tracks or vias to remove{why}. An area picks only what lies wholly inside it."));
        }
        return plan;
    }
    let from = match (net, nets.len()) {
        (Some(n), _) => n.to_string(),
        (None, 1) => nets.into_iter().collect(),
        (None, n) => format!("{n} nets"),
    };
    plan.summary = format!(
        "Remove {} from {from}",
        count(track_count, uuids.len() - track_count)
    );
    plan.ops
        .push(json!({ "op": "delete", "uuids": uuids, "items": items }));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::parse_board;
    use crate::edit::plan;

    const BOARD: &str = r#"(kicad_pcb (version 20260101)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
      (footprint "R:R_0603" (layer "F.Cu") (uuid "u1") (at 10 10 0)
        (property "Reference" "R1")
        (pad "1" smd rect (at -1 0) (size 0.8 0.8) (layers "F.Cu") (net "A"))
        (pad "2" smd rect (at 1 0) (size 0.8 0.8) (layers "F.Cu") (net "B")))
      (footprint "R:R_0603" (layer "F.Cu") (uuid "u2") (at 20 10 45)
        (property "Reference" "R2")
        (pad "1" smd rect (at 0 0 45) (size 2 0.4) (layers "F.Cu") (net "C")))
      (segment (start 11 10) (end 15 10) (width 0.25) (layer "F.Cu") (net "B") (uuid "t1"))
      (segment (start 15 10) (end 15 16) (width 0.25) (layer "B.Cu") (net "B") (uuid "t2"))
      (segment (start 2 2) (end 4 2) (width 0.25) (layer "F.Cu") (net "A") (uuid "t3") (locked yes))
      (via (at 15 10) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "B") (uuid "v1"))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts")))"#;

    fn ask(request: Value) -> Plan {
        plan(&parse_board(BOARD).unwrap(), &request)
    }

    fn routes(routes: Value) -> Plan {
        ask(json!({"kind": "tracks", "routes": routes}))
    }

    #[test]
    fn a_route_changes_layer_with_a_via() {
        let p = routes(json!([
            {"net": "A", "points": [[9, 10], [9, 5, "B.Cu"], [18, 5, "F.Cu"]], "width_mm": 0.3},
            {"net": "A", "points": [[18, 5], [18, 3]]},
        ]));
        assert!(p.errors.is_empty() && p.warnings.len() == 1, "{p:?}");
        assert!(p.warnings[0].contains("(18, 3)"));
        assert_eq!(p.summary, "Add 3 track segments and 2 vias on A");
        let kinds: Vec<_> = p.ops.iter().map(|o| (&o["op"], &o["layer"])).collect();
        assert_eq!(kinds[0], (&json!("track"), &json!("F.Cu")));
        assert_eq!(kinds[1].0, "via");
        assert_eq!(kinds[2], (&json!("track"), &json!("B.Cu")));
        assert_eq!(kinds[3].0, "via");
        // A single point with a layer is a via, such as one into a ground plane.
        let p = routes(json!([{"net": "A", "points": [[5, 5, "B.Cu"]], "via_drill_mm": 0.4}]));
        assert!(p.errors.is_empty() && p.warnings.is_empty(), "{p:?}");
        assert_eq!((p.ops.len(), &p.ops[0]["drill_nm"]), (1, &json!(400_000)));
    }

    #[test]
    fn finds_shorts_between_the_points() {
        // Both ends are free, but the middle crosses the pads and track of R1.
        let p = routes(json!([{"net": "C", "points": [[5, 10], [18, 10]]}]));
        let text = p.errors.join(" ");
        for what in [
            "pad R1.1",
            "pad R1.2",
            "a track on net B",
            "a via at (15, 10)",
        ] {
            assert!(text.contains(what), "{what}: {text}");
        }
        // On the other side only the via is in the way.
        let p = routes(json!([{"net": "C", "layer": "B.Cu", "points": [[5, 10], [14.8, 10]]}]));
        assert_eq!(p.errors.len(), 2, "{:?}", p.errors);
        // The turned pad reaches (20.7, 9.3), not (20.7, 10.7).
        let through = |y1: f64, y2: f64| {
            routes(json!([{"net": "A", "points": [[20.6, y1], [20.6, y2]]}])).errors
        };
        assert_eq!(through(9.0, 9.6).len(), 1);
        assert!(through(10.5, 11.0).is_empty());
    }

    #[test]
    fn rounded_pads_leave_their_corners_free() {
        let errors = |shape: &str| {
            let text = BOARD.replace(
                r#"(pad "1" smd rect (at -1 0) (size 0.8 0.8)"#,
                &format!(r#"(pad "1" smd {shape} (at -1 0) (size 0.8 0.8)"#),
            );
            // Cuts the corner of the square, 0.42 mm from its centre.
            let route = json!({"kind": "tracks", "net": "C", "width_mm": 0.01,
                "points": [[8.4, 10], [9, 9.4]]});
            plan(&parse_board(&text).unwrap(), &route).errors.len()
        };
        assert_eq!(errors("rect"), 1);
        assert_eq!(errors("circle"), 0);
        assert_eq!(errors("roundrect (roundrect_rratio 0.5)"), 0);
        assert_eq!(errors("roundrect (roundrect_rratio 0.1)"), 1);
    }

    #[test]
    fn arcs_are_followed_along_their_curve() {
        // A half circle of radius 2 around (25, 15), open to the left.
        let arc = r#"(arc (start 25 13) (mid 27 15) (end 25 17) (width 0.2) (layer "F.Cu") (net "B") (uuid "a1"))
      (gr_rect"#;
        let board = parse_board(&BOARD.replace("(gr_rect", arc)).unwrap();
        let errors = |x1: f64, x2: f64| {
            let r = json!({"kind": "tracks", "net": "C", "width_mm": 0.1,
                "points": [[x1, 13.6], [x2, 13.6]]});
            plan(&board, &r).errors.len()
        };
        // At this height the curve is at x = 26.43.
        assert_eq!((errors(24.0, 26.2), errors(26.7, 28.0)), (0, 0));
        assert_eq!(errors(26.2, 26.7), 1);
        let r = json!({"kind": "delete_routing", "points": [[27, 15]]});
        assert_eq!(plan(&board, &r).ops[0]["uuids"], json!(["a1"]));
    }

    #[test]
    fn new_routes_may_not_cross_each_other() {
        let cross = |layer: &str| {
            routes(json!([
                {"net": "A", "points": [[5, 14], [9, 18]]},
                {"net": "C", "points": [[5, 18], [9, 14]], "layer": layer},
            ]))
            .errors
        };
        assert_eq!(cross("F.Cu").len(), 1);
        assert!(cross("F.Cu")[0].contains("new copper of A"));
        assert!(cross("B.Cu").is_empty());
    }

    #[test]
    fn errors_name_their_route() {
        let p = routes(json!([
            {"net": "A", "points": [[5, 5], [6, 5]]},
            {"net": "Z", "points": [[5, 6], [6, 6, "In1.Cu"]]},
        ]));
        assert_eq!(p.errors.len(), 2, "{:?}", p.errors);
        assert!(p.errors.iter().all(|e| e.starts_with("Route 2 (Z)")));
        assert!(!routes(json!([])).errors.is_empty());
    }

    #[test]
    fn deletes_by_point_and_area() {
        let gone = |r: Value| {
            let mut r = r;
            r["kind"] = json!("delete_routing");
            let p = ask(r);
            assert!(p.errors.is_empty(), "{:?}", p.errors);
            p.ops[0]["uuids"].clone()
        };
        assert_eq!(gone(json!({"points": [[13, 10]]})), json!(["t1"]));
        assert_eq!(
            gone(json!({"points": [[15, 10]], "layer": "B.Cu"})),
            json!(["t2"])
        );
        // Only what is wholly inside, with the corners in any order.
        assert_eq!(gone(json!({"area": [16, 11, 10, 9]})), json!(["t1", "v1"]));
        assert_eq!(
            gone(json!({"area": [10, 9, 16, 11], "include_vias": false})),
            json!(["t1"])
        );
        let p = ask(json!({"kind": "delete_routing", "points": [[13, 10], [1, 1]]}));
        assert!(p.errors[0].contains("(1, 1)"));
        assert!(!ask(json!({"kind": "delete_routing"})).errors.is_empty());
    }

    #[test]
    fn locked_tracks_stay() {
        let p = ask(json!({"kind": "delete_routing", "net": "A"}));
        assert!(
            p.ops.is_empty() && p.errors[0].contains("not locked"),
            "{p:?}"
        );
        let p = ask(json!({"kind": "delete_routing", "area": [0, 0, 30, 20]}));
        assert_eq!(p.ops[0]["uuids"], json!(["t1", "t2", "v1"]));
        assert!(p.warnings[0].starts_with("1 locked"));
        assert_eq!(p.summary, "Remove 2 track segments and 1 via from B");
    }
}
