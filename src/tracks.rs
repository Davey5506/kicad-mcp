//! Plans new tracks and vias, and which routing to delete.

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::board::{Board, Track};
use crate::edit::{f, nm, s, Plan, TOUCH_MM};
use crate::shape::{arc, between, point_distance, Point};
use crate::table::num;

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

/// A track as straight lines that follow its curve.
fn lines(t: &Track) -> Vec<(Point, Point)> {
    let points = match t.mid {
        Some(m) => arc(t.start, m, t.end),
        None => vec![t.start, t.end],
    };
    points.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Whether copper of a net sits at a point.
fn meets(board: &Board, net: &str, p: Point, layer: &str) -> bool {
    let mut pads = board.footprints.iter().flat_map(|f| &f.pads);
    pads.any(|pad| pad.net == net && pad.on_layer(layer) && pad.distance(p, p) <= TOUCH_MM)
        || board.tracks.iter().any(|t| {
            let near = |(a, b)| point_distance(p, a, b) <= t.width / 2.0 + TOUCH_MM;
            t.net == net && t.layer == layer && lines(t).into_iter().any(near)
        })
        || board.vias.iter().any(|v| {
            v.net == net
                && board.via_on(v, layer)
                && point_distance(p, v.at, v.at) <= v.size / 2.0 + TOUCH_MM
        })
}

/// What a new via of this net at `p` would run into: a hole that joins all layers
/// already, so no via is needed, or an error.
fn hole_at(board: &Board, net: &str, p: Point, drill: f64) -> Option<Result<String, String>> {
    for fp in &board.footprints {
        for pad in &fp.pads {
            let Some(d) = pad.hole.as_ref().map(|h| h.distance(p, p)) else {
                continue;
            };
            if d >= drill / 2.0 {
                continue;
            }
            let name = format!("pad {}.{}", fp.reference, pad.number);
            let through = pad.net == net && board.copper_layers.iter().all(|l| pad.on_layer(l));
            return Some(if through && d <= 0.0 {
                Ok(name)
            } else {
                Err(format!(
                    "The via at {} would cut into the hole of {name}.",
                    at(p)
                ))
            });
        }
    }
    for v in &board.vias {
        let d = point_distance(p, v.at, v.at);
        if d < (v.drill + drill) / 2.0 {
            let through = v.net == net && board.copper_layers.iter().all(|l| board.via_on(v, l));
            return Some(if through && d <= TOUCH_MM {
                Ok("a via".into())
            } else {
                Err(format!(
                    "The via at {} would cut into the hole of the via at {}.",
                    at(p),
                    at(v.at)
                ))
            });
        }
    }
    None
}

fn short(net: &str, other: &str) -> bool {
    !other.is_empty() && other != net
}

/// Adds what a new piece touches on the board: shorts to `errors`, and to `warnings`
/// where that depends on corners the pad's shape leaves out.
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
            if point_distance(pad.at, piece.a, piece.b) > pad.reach + half {
                continue;
            }
            let d = pad.distance(piece.a, piece.b);
            if d >= half - TOUCH_MM {
                continue;
            }
            let name = format!("pad {}.{} on net {}", fp.reference, pad.number, pad.net);
            if pad
                .core
                .as_ref()
                .is_none_or(|c| c.distance(piece.a, piece.b) < half)
            {
                errors.push(format!(
                    "{what} touches {name}, which would short it to {net}."
                ));
            } else {
                warnings.push(format!("{what} may touch the edge of {name}."));
            }
        }
    }
    for t in &board.tracks {
        if !short(net, &t.net) || !piece.on(&t.layer) {
            continue;
        }
        let near = half + t.width / 2.0 - TOUCH_MM;
        if t.mid.is_none() && between(piece.a, piece.b, t.start, t.end) >= near {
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
            && board
                .copper_layers
                .iter()
                .any(|l| piece.on(l) && board.via_on(v, l))
            && point_distance(v.at, piece.a, piece.b) < half + v.size / 2.0 - TOUCH_MM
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
    names: &HashSet<String>,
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
    if !names.contains(net) {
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
    let names: HashSet<String> = board.net_names().into_iter().collect();
    for (i, route) in routes.iter().enumerate() {
        let name = match routes.len() {
            1 => String::new(),
            _ => format!("Route {} ({}): ", i + 1, s(route, "net").unwrap_or("?")),
        };
        let found = read(board, &names, route, i, &name, &mut pieces, &mut errors);
        ends.extend(found.into_iter().map(|e| (i, e.0, e.1)));
    }

    // A hole that is there already joins the layers as well as a new via.
    let mut drilled: Vec<(String, Point, f64)> = Vec::new();
    pieces.retain(|p| {
        if p.layer.is_some() {
            return true;
        }
        let drill = f(&routes[p.route], "via_drill_mm").unwrap_or(0.3);
        let found = hole_at(board, &p.net, p.a, drill).or_else(|| {
            let near =
                |d: &&(String, Point, f64)| point_distance(p.a, d.1, d.1) < (d.2 + drill) / 2.0;
            let (net, there, _) = drilled.iter().find(near)?;
            Some(
                if *net == p.net && point_distance(p.a, *there, *there) <= TOUCH_MM {
                    Ok("a new via".into())
                } else {
                    Err(format!(
                        "The new vias at {} and {} would cut into each other.",
                        at(p.a),
                        at(*there)
                    ))
                },
            )
        });
        match found {
            None => drilled.push((p.net.clone(), p.a, drill)),
            Some(Err(e)) => errors.push(e),
            // Two routes that meet at a new via are as they should be.
            Some(Ok(what)) if what == "a new via" => return false,
            Some(Ok(what)) => {
                warnings.push(format!(
                    "No new via at {}: {what} joins the layers there.",
                    at(p.a)
                ));
                return false;
            }
        }
        true
    });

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
        let meets = meets(board, net, *p, layer)
            || pieces.iter().any(|q| {
                let near = point_distance(*p, q.a, q.b) <= q.width / 2.0 + TOUCH_MM;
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
    let filled = board.zones.iter().any(|z| {
        let hit = |p: &Piece| short(&p.net, &z.net) && z.layers.iter().any(|l| p.on(l));
        z.keepout.is_none() && !z.fills.is_empty() && pieces.iter().any(hit)
    });
    let vias = pieces.iter().filter(|p| p.layer.is_none()).count();
    let nets: HashSet<&str> = pieces.iter().map(|p| p.net.as_str()).collect();
    let on = match nets.len() {
        0 => "the board".to_string(),
        1 => pieces[0].net.clone(),
        n => format!("{n} nets"),
    };
    plan.summary = format!("Add {} on {on}", count(pieces.len() - vias, vias));
    plan.errors = capped(errors);
    plan.warnings = capped(warnings);
    if filled && plan.errors.is_empty() {
        plan.warnings.push(
            "The new copper may lie in a filled zone of another net. Call refill_zones when the \
             routing is done, before run_drc or export_fabrication."
                .into(),
        );
    }
    plan
}

/// One via, as a route of a single point that changes to the last layer.
pub fn plan_via(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let (Some(x), Some(y)) = (f(request, "x_mm"), f(request, "y_mm")) else {
        plan.errors.push("A via needs x_mm and y_mm.".into());
        return plan;
    };
    let (Some(first), Some(last)) = (board.copper_layers.first(), board.copper_layers.last())
    else {
        plan.errors.push("The board has no copper layers.".into());
        return plan;
    };
    if first == last {
        plan.errors
            .push("A via needs a board with two or more copper layers.".into());
        return plan;
    }
    let route = json!({
        "net": request["net"], "layer": first, "points": [[x, y, last]],
        "via_diameter_mm": f(request, "diameter_mm").unwrap_or(0.6),
        "via_drill_mm": f(request, "drill_mm").unwrap_or(0.3),
    });
    plan_routes(board, &json!({ "routes": [route] }))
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
        let whole = lines(t).into_iter().all(|(a, b)| inside(a) && inside(b));
        let reach = |p: Point| {
            let near = |(a, b)| point_distance(p, a, b) <= t.width / 2.0 + TOUCH_MM;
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
                .push(format!("There are no tracks or vias to remove{why}. An area picks a track only if both its ends are inside."));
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
        // Its sides bulge past a rectangle that holds both ends.
        let r = json!({"kind": "delete_routing", "area": [24, 12, 26, 18]});
        assert!(plan(&board, &r).ops.is_empty());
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

    /// The test board with more on it, asked for one track of net C.
    fn with(extra: &str, layer: &str, width: f64, from: Point, to: Point) -> Plan {
        let text = BOARD.replace("(gr_rect", &format!("{extra} (gr_rect"));
        let r = json!({"kind": "tracks", "net": "C", "layer": layer, "width_mm": width,
            "points": [[from.0, from.1], [to.0, to.1]]});
        plan(&parse_board(&text).unwrap(), &r)
    }

    fn pad(rest: &str) -> String {
        format!(
            r#"(footprint "X" (layer "F.Cu") (uuid "u3") (at 25 5 90) (property "Reference" "X1")
              (pad "1" {rest} (net "B")))"#
        )
    }

    #[test]
    fn the_width_of_a_track_counts() {
        let p = with("", "F.Cu", 2.0, (5.0, 9.0), (9.0, 9.0));
        assert!(p.errors[0].contains("pad R1.1"), "{p:?}");
        assert!(with("", "F.Cu", 1.1, (5.0, 9.0), (9.0, 9.0))
            .errors
            .is_empty());
    }

    #[test]
    fn pads_have_their_real_copper() {
        let hits =
            |pad: &str, from: Point, to: Point| !with(pad, "F.Cu", 0.1, from, to).errors.is_empty();
        // Copper 2 mm off its hole. The pad is turned by 90 degrees, so +X is up.
        let off = pad(
            r#"thru_hole rect (at 0 0 90) (size 1 1) (drill 0.5 (offset 2 0)) (layers "*.Cu")"#,
        );
        assert!(hits(&off, (23.0, 3.0), (27.0, 3.0)));
        assert!(!hits(&off, (23.0, 5.0), (27.0, 5.0)));
        // A small anchor with a large polygon and a line beside it.
        let odd = pad(
            r#"smd custom (at 0 0 90) (size 0.2 0.2) (layers "F.Cu") (options (anchor circle))
              (primitives (gr_poly (pts (xy 1 -1) (xy 3 -1) (xy 3 1) (xy 1 1)) (width 0) (fill yes))
                (gr_line (start 0 0) (end -2 0) (width 0.4)))"#,
        );
        assert!(hits(&odd, (24.5, 3.5), (24.6, 3.0)));
        assert!(hits(&odd, (23.0, 6.5), (27.0, 6.5)));
        assert!(!hits(&odd, (23.0, 4.5), (27.0, 4.5)));
        // Cut corners are not modelled, so they only warn.
        let cut =
            pad(r#"smd roundrect (at 0 0 90) (size 1 1) (layers "F.Cu") (chamfer_ratio 0.4)"#);
        assert!(hits(&cut, (24.0, 5.0), (26.0, 5.0)));
        let p = with(&cut, "F.Cu", 0.1, (24.0, 5.0), (25.0, 4.0));
        assert!(
            p.errors.is_empty() && p.warnings[0].contains("may touch"),
            "{p:?}"
        );
    }

    #[test]
    fn a_blind_via_is_only_on_its_layers() {
        let text = BOARD
            .replace(
                r#"(2 "B.Cu" signal)"#,
                r#"(4 "In1.Cu" signal) (2 "B.Cu" signal)"#,
            )
            .replace(r#"(via (at 15 10)"#, r#"(via blind (at 15 10)"#)
            .replace(
                r#"(layers "F.Cu" "B.Cu") (net "B")"#,
                r#"(layers "F.Cu" "In1.Cu") (net "B")"#,
            );
        let b = parse_board(&text).unwrap();
        let errors = |layer: &str| {
            let r = json!({"kind": "tracks", "net": "C", "layer": layer, "points": [[13, 9.8], [17, 9.8]]});
            plan(&b, &r).errors.len()
        };
        assert_eq!((errors("In1.Cu"), errors("B.Cu")), (1, 1)); // B.Cu holds the end of t2
        let far = json!({"kind": "tracks", "net": "C", "layer": "B.Cu", "points": [[13, 9.65], [17, 9.65]]});
        assert!(plan(&b, &far).errors.is_empty());
    }

    #[test]
    fn a_via_is_not_put_on_another_hole() {
        // The board's own via at (15, 10) already joins the layers.
        let p = routes(json!([{"net": "B", "points": [[11, 10], [15, 10, "B.Cu"], [15, 16]]}]));
        assert!(
            p.errors.is_empty() && p.ops.iter().all(|o| o["op"] == "track"),
            "{p:?}"
        );
        assert!(p.warnings[0].contains("No new via"));
        let p = routes(json!([{"net": "B", "points": [[15.1, 10, "B.Cu"]]}]));
        assert!(p.errors[0].contains("cut into"), "{p:?}");
        // Two new routes that change layer at the same point share one via.
        let p = routes(json!([
            {"net": "A", "points": [[5, 5], [6, 5, "B.Cu"]]},
            {"net": "A", "points": [[6, 5, "B.Cu"], [7, 5]]},
        ]));
        assert_eq!(p.summary, "Add 2 track segments and 1 via on A");
        // The hole of a pad does too.
        let hole = pad(r#"thru_hole circle (at 0 0) (size 1.5 1.5) (drill 0.8) (layers "*.Cu")"#);
        let b = parse_board(&BOARD.replace("(gr_rect", &format!("{hole} (gr_rect"))).unwrap();
        let p = plan(
            &b,
            &json!({"kind": "via", "net": "B", "x_mm": 25, "y_mm": 5}),
        );
        assert!(
            p.ops.is_empty() && p.warnings[0].contains("pad X1.1"),
            "{p:?}"
        );
        // Beside a slot there is room for a via, but not at its end.
        let slot =
            pad(r#"thru_hole oval (at 0 0 90) (size 3.4 1) (drill oval 3 0.6) (layers "*.Cu")"#);
        let b = parse_board(&BOARD.replace("(gr_rect", &format!("{slot} (gr_rect"))).unwrap();
        let via = |x: f64, y: f64| {
            plan(
                &b,
                &json!({"kind": "via", "net": "B", "x_mm": x, "y_mm": y}),
            )
        };
        assert_eq!(via(26.2, 5.0).ops.len(), 1);
        assert!(via(25.0, 6.4).ops.is_empty() && via(25.0, 6.4).errors.is_empty());
        assert!(via(25.0, 6.6).errors[0].contains("cut into"));
    }

    #[test]
    fn asks_for_a_refill_where_a_zone_is_filled() {
        let zone = r#"(zone (net "B") (layer "B.Cu") (uuid "z1") (polygon (pts (xy 1 1) (xy 29 1) (xy 29 19)))
          (filled_polygon (layer "B.Cu") (pts (xy 1 1) (xy 29 1) (xy 29 19))))"#;
        let warned = |layer: &str| {
            let p = with(zone, layer, 0.2, (20.0, 3.0), (22.0, 3.0));
            p.warnings.iter().any(|w| w.contains("refill_zones"))
        };
        assert!(warned("B.Cu") && !warned("F.Cu"));
        // Shown even after many other warnings.
        let many: Vec<_> = (0..20)
            .map(|i| json!([i as f64 / 2.0 + 1.0, -1.0]))
            .collect();
        let b = parse_board(&BOARD.replace("(gr_rect", &format!("{zone} (gr_rect"))).unwrap();
        let r = json!({"kind": "tracks", "net": "C", "layer": "B.Cu", "points": many});
        assert!(plan(&b, &r)
            .warnings
            .last()
            .unwrap()
            .contains("refill_zones"));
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
