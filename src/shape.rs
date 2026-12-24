//! Copper shapes and the distances between them, in mm.

use crate::board::{circle, place, BBox};
use crate::sexpr::Node;

pub type Point = (f64, f64);

/// How far a chord may lie from its arc.
const CHORD_MM: f64 = 0.001;

/// A corner path with everything within `grow` of it.
#[derive(Debug, Clone)]
pub struct Shape {
    pub points: Vec<Point>,
    pub closed: bool,
    pub filled: bool,
    pub grow: f64,
}

impl Shape {
    /// Distance of a dot's edge to a box, below zero where the dot reaches into it.
    pub fn distance_to_box(&self, b: &BBox) -> f64 {
        let p = self.points[0];
        let x = (b.min_x - p.0).max(p.0 - b.max_x).max(0.0);
        let y = (b.min_y - p.1).max(p.1 - b.max_y).max(0.0);
        x.hypot(y) - self.grow
    }

    /// Distance to a line segment, below zero where the segment is inside the shape.
    pub fn distance(&self, a: Point, b: Point) -> f64 {
        let p = &self.points;
        if self.filled && (inside(p, a) || inside(p, b)) {
            return -self.grow;
        }
        let edges = if self.closed {
            p.len()
        } else {
            p.len().saturating_sub(1)
        };
        let mut d = p.first().map_or(f64::MAX, |p| point_distance(*p, a, b));
        for i in 0..edges {
            d = d.min(between(a, b, p[i], p[(i + 1) % p.len()]));
        }
        d - self.grow
    }
}

fn inside(polygon: &[Point], p: Point) -> bool {
    let mut odd = false;
    for (i, a) in polygon.iter().enumerate() {
        let b = polygon[(i + 1) % polygon.len()];
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            odd = !odd;
        }
    }
    odd
}

/// Distance from a point to a line segment.
pub fn point_distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// Distance between two line segments.
pub fn between(a: Point, b: Point, c: Point, d: Point) -> f64 {
    let cross =
        |a: Point, b: Point, c: Point| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    let apart = |p: f64, q: f64| (p > 0.0 && q < 0.0) || (p < 0.0 && q > 0.0);
    if apart(cross(a, b, c), cross(a, b, d)) && apart(cross(c, d, a), cross(c, d, b)) {
        return 0.0;
    }
    point_distance(a, c, d)
        .min(point_distance(b, c, d))
        .min(point_distance(c, a, b))
        .min(point_distance(d, a, b))
}

/// Points along an arc, close enough together that straight lines follow it.
pub fn arc(start: Point, mid: Point, end: Point) -> Vec<Point> {
    use std::f64::consts::TAU;
    let Some((c, r)) = circle(start, mid, end) else {
        return vec![start, end];
    };
    let angle = |p: Point| (p.1 - c.1).atan2(p.0 - c.0);
    let from = angle(start);
    let turn = |p: Point| (angle(p) - from).rem_euclid(TAU);
    // The middle point tells which way round the arc goes.
    let sweep = match turn(end) {
        end if turn(mid) < end => end,
        end => end - TAU,
    };
    let step = 2.0 * (1.0 - (CHORD_MM / r).min(0.5)).acos();
    let steps = (sweep.abs() / step).ceil().clamp(1.0, 2000.0) as usize;
    let mut out = vec![start];
    for i in 1..steps {
        let a = from + sweep * i as f64 / steps as f64;
        out.push((c.0 + r * a.cos(), c.1 + r * a.sin()));
    }
    out.push(end);
    out
}

/// A slot or round hole, or that shape made thinner by `part`.
pub fn slot(center: Point, angle: f64, size: Point, part: f64) -> Shape {
    let short = size.0.min(size.1);
    let (x, y) = ((size.0 - short) / 2.0, (size.1 - short) / 2.0);
    Shape {
        points: vec![place(center, angle, (-x, -y)), place(center, angle, (x, y))],
        closed: false,
        filled: false,
        grow: part * short / 2.0,
    }
}

/// The copper of a pad whose centre is at `center`, turned by `angle`.
pub fn of_pad(pad: &Node, center: Point, angle: f64, size: Point) -> Vec<Shape> {
    let kind = pad.arg(2).unwrap_or("rect");
    let anchor = pad.child("options").and_then(|o| o.value("anchor"));
    let number = |n: &Node, key: &str| n.value(key).and_then(|v| v.parse::<f64>().ok());
    let ratio = match (kind, anchor) {
        ("circle" | "oval", _) | ("custom", Some("circle")) => 0.5,
        ("roundrect", _) => number(pad, "roundrect_rratio").unwrap_or(0.0),
        _ => 0.0,
    };
    let grow = ratio * size.0.min(size.1);
    let (x, y) = (size.0 / 2.0 - grow, size.1 / 2.0 - grow);
    let on_board = |points: Vec<Point>| {
        points
            .into_iter()
            .map(|p| place(center, angle, p))
            .collect()
    };
    let mut out = vec![Shape {
        points: on_board(vec![(-x, -y), (x, -y), (x, y), (-x, y)]),
        closed: true,
        filled: true,
        grow,
    }];
    let list = pad.child("primitives").map_or(&[][..], |p| p.as_list());
    out.extend(list.iter().filter_map(|item| drawn(item, center, angle)));
    out
}

/// Line width of a drawn item, in mm.
pub fn width(item: &Node) -> f64 {
    let width = item.child("stroke").unwrap_or(item).value("width");
    width.and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// A drawn line, arc, rectangle, circle or polygon, of a board, footprint or pad.
pub fn drawn(item: &Node, center: Point, angle: f64) -> Option<Shape> {
    let kind = item.head()?.split_once('_').map(|(_, k)| k);
    let xy = |key: &str| {
        let n = item.child(key)?;
        Some((n.arg_f64(0)?, n.arg_f64(1)?))
    };
    let (start, end) = (xy("start"), xy("end"));
    let mut grow = width(item) / 2.0;
    let mut filled = match item.value("fill") {
        Some(fill) => !matches!(fill, "no" | "none"),
        None => kind == Some("poly") || grow == 0.0,
    };
    let (points, closed) = match (kind, start, end) {
        (Some("line"), Some(s), Some(e)) => (vec![s, e], false),
        // KiCad 5: `start` is the centre, `end` where the arc starts, and a positive
        // angle goes clockwise.
        (Some("arc"), Some(c), Some(e)) if item.child("angle").is_some() => {
            let sweep: f64 = item.value("angle")?.parse().ok()?;
            let from = (e.0 - c.0, e.1 - c.1);
            (
                arc(e, place(c, -sweep / 2.0, from), place(c, -sweep, from)),
                false,
            )
        }
        (Some("arc"), Some(s), Some(e)) => (xy("mid").map_or(vec![s, e], |m| arc(s, m, e)), false),
        (Some("curve"), ..) => {
            let pts: Vec<Point> = item
                .child("pts")?
                .children("xy")
                .filter_map(|p| Some((p.arg_f64(0)?, p.arg_f64(1)?)))
                .collect();
            let [a, b, c, d] = pts[..] else { return None };
            let at = |i: i32| {
                let (t, u) = (f64::from(i) / 32.0, 1.0 - f64::from(i) / 32.0);
                let mix = |a: f64, b: f64, c: f64, d: f64| {
                    u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
                };
                (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1))
            };
            ((0..=32).map(at).collect(), false)
        }
        (Some("rect"), Some(s), Some(e)) => (vec![s, (e.0, s.1), e, (s.0, e.1)], true),
        (Some("circle"), _, Some(e)) => {
            let c = xy("center")?;
            let opposite = (2.0 * c.0 - e.0, 2.0 * c.1 - e.1);
            if filled {
                grow += (e.0 - c.0).hypot(e.1 - c.1);
                (vec![c], false)
            } else {
                let side = (c.0 - (e.1 - c.1), c.1 + (e.0 - c.0));
                let mut round = arc(e, side, opposite);
                let other = (2.0 * c.0 - side.0, 2.0 * c.1 - side.1);
                round.extend(arc(opposite, other, e));
                (round, true)
            }
        }
        (Some("poly"), ..) => {
            let pts = item.child("pts");
            let mut points = Vec::new();
            for p in pts.map_or(&[][..], |p| p.as_list()) {
                let at = |n: &Node| Some((n.arg_f64(0)?, n.arg_f64(1)?));
                match p.head() {
                    Some("xy") => points.extend(at(p)),
                    Some("arc") => {
                        let corner = |key: &str| p.child(key).and_then(at);
                        if let (Some(s), Some(m), Some(e)) =
                            (corner("start"), corner("mid"), corner("end"))
                        {
                            points.extend(arc(s, m, e));
                        }
                    }
                    _ => {}
                }
            }
            (points, true)
        }
        _ => return None,
    };
    filled &= closed;
    let points: Vec<Point> = points
        .into_iter()
        .map(|p| place(center, angle, p))
        .collect();
    (!points.is_empty()).then_some(Shape {
        points,
        closed,
        filled,
        grow,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_arcs_are_followed_closely() {
        // A quarter circle of radius 50 around the origin.
        let h = 50.0 * 0.5_f64.sqrt();
        let points = arc((50.0, 0.0), (h, h), (0.0, 50.0));
        for w in points.windows(2) {
            let middle = ((w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0);
            assert!((middle.0.hypot(middle.1) - 50.0).abs() < 0.002);
            assert!(middle.0 > 0.0 && middle.1 > 0.0);
        }
    }

    #[test]
    fn an_open_ring_has_a_free_middle() {
        let circle = |fill: &str| {
            let text = format!(
                r#"(pad "1" smd custom (at 0 0) (size 0.1 0.1) (primitives
                  (gr_circle (center 5 0) (end 7 0) (width 0.2) (fill {fill}))))"#
            );
            let node = crate::sexpr::parse(&text).unwrap();
            let all = of_pad(&node, (0.0, 0.0), 0.0, (0.1, 0.1));
            all[1].distance((5.0, 0.0), (5.0, 0.0))
        };
        assert!(circle("yes") < 0.0);
        assert!((circle("no") - 1.9).abs() < 0.01);
    }
}
