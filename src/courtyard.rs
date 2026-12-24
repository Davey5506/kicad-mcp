//! The space a part keeps for itself, with its real outline. A box around it would also
//! take in empty corners, such as those beside the antenna of a radio module.

use crate::board::{place, BBox};
use crate::sexpr::Node;
use crate::shape::{drawn, width, Point};

/// Ends of courtyard lines this close, in mm, belong together, as in KiCad.
const MEET: f64 = 0.02;

/// One closed outline. Outlines inside each other cut holes.
#[derive(Debug, Clone)]
pub struct Ring {
    pub front: bool,
    pub points: Vec<Point>,
}

fn close(a: Point, b: Point) -> bool {
    (a.0 - b.0).hypot(a.1 - b.1) <= MEET
}

/// A circle as a polygon of the same area, near enough.
fn round(c: Point, r: f64) -> Vec<Point> {
    let step = std::f64::consts::TAU / 64.0;
    (0..64)
        .map(|i| f64::from(i) * step)
        .map(|a| (c.0 + r * a.cos(), c.1 + r * a.sin()))
        .collect()
}

/// Joins lines end to end into closed outlines. None when some stay open.
fn join(mut lines: Vec<Vec<Point>>) -> Option<Vec<Vec<Point>>> {
    let mut rings = Vec::new();
    while let Some(mut ring) = lines.pop() {
        while ring.len() < 3 || !close(ring[0], ring[ring.len() - 1]) {
            let end = ring[ring.len() - 1];
            let i = lines
                .iter()
                .position(|l| close(l[0], end) || close(l[l.len() - 1], end))?;
            let mut next = lines.swap_remove(i);
            if !close(next[0], end) {
                next.reverse();
            }
            ring.extend(next.into_iter().skip(1));
        }
        ring.pop();
        rings.push(ring);
    }
    Some(rings)
}

/// The courtyards of a footprint in its own coordinates.
pub fn read(footprint: &Node) -> Vec<Ring> {
    let mut out = Vec::new();
    for (front, layer) in [(true, "F.CrtYd"), (false, "B.CrtYd")] {
        let mut lines = Vec::new();
        let mut closed = Vec::new();
        let items = footprint.as_list().iter();
        for g in items.filter(|n| n.value("layer") == Some(layer)) {
            let Some(s) = drawn(g, (0.0, 0.0), 0.0) else {
                continue;
            };
            match s.points.len() {
                0 => {}
                1 => closed.push(round(s.points[0], s.grow - width(g) / 2.0)),
                _ if s.closed => closed.push(s.points),
                _ => lines.push(s.points),
            }
        }
        let all: Vec<Point> = lines.iter().flatten().copied().collect();
        match join(lines) {
            Some(rings) => closed.extend(rings),
            // An open outline says no more than how far the part reaches.
            None => {
                let mut b = None;
                for p in all {
                    BBox::add(&mut b, p.0, p.1);
                }
                closed.extend(b.map(|b| {
                    let (l, t, r, b) = (b.min_x, b.min_y, b.max_x, b.max_y);
                    vec![(l, t), (r, t), (r, b), (l, b)]
                }));
            }
        }
        out.extend(closed.into_iter().map(|points| Ring { front, points }));
    }
    out
}

/// The outlines of a part at a position, mirrored left to right first if it is flipped.
pub fn placed(rings: &[Ring], at: Point, rotation: f64, flipped: bool) -> Vec<Ring> {
    let turn = |p: &Point| place(at, rotation, (if flipped { -p.0 } else { p.0 }, p.1));
    rings
        .iter()
        .map(|r| Ring {
            front: r.front != flipped,
            points: r.points.iter().map(turn).collect(),
        })
        .collect()
}

type Side = (Point, Point);

fn sides(rings: &[Ring], front: bool) -> Vec<Side> {
    rings
        .iter()
        .filter(|r| r.front == front)
        .flat_map(|r| {
            let next = r.points.iter().cycle().skip(1);
            r.points.iter().copied().zip(next.copied())
        })
        .collect()
}

/// Where a side is at a height within its span.
fn x_at((a, b): Side, y: f64) -> f64 {
    a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1)
}

/// The height at which two sides cross.
fn crossing(p: Side, q: Side) -> Option<f64> {
    let (d, e) = (
        (p.1 .0 - p.0 .0, p.1 .1 - p.0 .1),
        (q.1 .0 - q.0 .0, q.1 .1 - q.0 .1),
    );
    let det = d.0 * e.1 - d.1 * e.0;
    if det.abs() < 1e-12 {
        return None;
    }
    let (x, y) = (q.0 .0 - p.0 .0, q.0 .1 - p.0 .1);
    let (t, u) = ((x * e.1 - y * e.0) / det, (x * d.1 - y * d.0) / det);
    let on = |v: f64| (0.0..=1.0).contains(&v);
    (on(t) && on(u)).then_some(p.0 .1 + t * d.1)
}

/// The spans inside an outline at a height.
fn spans(sides: &[Side], y: f64) -> Vec<(f64, f64)> {
    let across = sides.iter().filter(|s| (s.0 .1 > y) != (s.1 .1 > y));
    let mut x: Vec<f64> = across.map(|s| x_at(*s, y)).collect();
    x.sort_by(f64::total_cmp);
    x.as_chunks().0.iter().map(|[l, r]| (*l, *r)).collect()
}

/// The area two parts share, in mm², on the side of the board where it is larger.
pub fn shared(a: &[Ring], b: &[Ring]) -> f64 {
    let on = |front: bool| {
        let (a, b) = (sides(a, front), sides(b, front));
        if a.is_empty() || b.is_empty() {
            return 0.0;
        }
        // Between these heights every side is straight and none cross, so the width at the
        // middle of a slice gives its exact area.
        let mut heights: Vec<f64> = a.iter().chain(&b).map(|s| s.0 .1).collect();
        for p in &a {
            heights.extend(b.iter().filter_map(|q| crossing(*p, *q)));
        }
        heights.sort_by(f64::total_cmp);
        let slice = |h: &[f64]| {
            let middle = (h[0] + h[1]) / 2.0;
            let (a, b) = (spans(&a, middle), spans(&b, middle));
            let both = |p: &(f64, f64), q: &(f64, f64)| (p.1.min(q.1) - p.0.max(q.0)).max(0.0);
            let width: f64 = a
                .iter()
                .flat_map(|p| b.iter().map(move |q| both(p, q)))
                .sum();
            width * (h[1] - h[0])
        };
        heights.windows(2).map(slice).sum()
    };
    f64::max(on(true), on(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sexpr::parse;

    fn rings(items: &str) -> Vec<Ring> {
        read(&parse(&format!("(footprint \"X\" {items})")).unwrap())
    }

    fn lines(points: &[Point], layer: &str) -> String {
        let next = points.iter().cycle().skip(1);
        // Every other line is drawn backwards.
        let pairs = points.iter().zip(next).enumerate();
        pairs
            .map(|(i, (a, b))| {
                let (a, b) = if i % 2 == 0 { (a, b) } else { (b, a) };
                format!(
                    r#"(fp_line (start {} {}) (end {} {}) (width 0.05) (layer "{layer}"))"#,
                    a.0, a.1, b.0, b.1
                )
            })
            .collect()
    }

    /// Like a radio module: wide at the antenna, narrow below.
    const T: [Point; 8] = [
        (-10.0, -10.0),
        (10.0, -10.0),
        (10.0, -4.0),
        (4.0, -4.0),
        (4.0, 8.0),
        (-4.0, 8.0),
        (-4.0, -4.0),
        (-10.0, -4.0),
    ];

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn an_empty_corner_is_free() {
        let t = rings(&lines(&T, "F.CrtYd"));
        let small = rings(r#"(fp_rect (start -1 -1) (end 1 1) (width 0.05) (layer "F.CrtYd"))"#);
        assert_eq!((t.len(), t[0].points.len()), (1, 8));
        let at = |x: f64, y: f64| shared(&t, &placed(&small, (x, y), 0.0, false));
        assert_eq!(at(7.0, 3.0), 0.0);
        assert!(near(at(4.5, 3.0), 1.0));
        assert!(near(at(0.0, 0.0), 4.0));
        // Turned by 45 degrees, only its corner reaches in.
        let corner = placed(&small, (5.0, 3.0), 45.0, false);
        let reach = 2f64.sqrt() - 1.0;
        assert!(near(shared(&t, &corner), reach * reach));
        // Flipped, it is on the other side of the board.
        let under = placed(&small, (0.0, 0.0), 0.0, true);
        assert_eq!(shared(&t, &under), 0.0);
        assert!(near(
            shared(&placed(&t, (0.0, 0.0), 0.0, true), &under),
            4.0
        ));
    }

    #[test]
    fn holes_circles_and_open_outlines() {
        let ring = rings(
            r#"(fp_circle (center 0 0) (end 9 0) (width 0.05) (fill no) (layer "F.CrtYd"))
               (fp_circle (center 0 0) (end 5 0) (width 0.05) (fill no) (layer "F.CrtYd"))"#,
        );
        let small = rings(&lines(
            &[(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)],
            "F.CrtYd",
        ));
        assert_eq!(shared(&ring, &small), 0.0);
        assert!(near(
            shared(&ring, &placed(&small, (7.0, 0.0), 0.0, false)),
            4.0
        ));
        let solid = rings(
            r#"(fp_circle (center 0 0) (end 9 0) (width 0.05) (fill yes) (layer "F.CrtYd"))"#,
        );
        assert!(near(shared(&solid, &small), 4.0));
        // An outline that does not close counts as its box.
        let open = rings(&lines(&T[..7], "F.CrtYd").replacen("(end 10 -10)", "(end 9 -10)", 1));
        assert_eq!(open[0].points.len(), 4);
    }
}
