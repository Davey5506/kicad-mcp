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
            // An open outline says no more than how far the part reaches in all.
            None => {
                let mut b = None;
                for p in all.iter().chain(closed.iter().flatten()) {
                    BBox::add(&mut b, p.0, p.1);
                }
                closed = Vec::from_iter(b.map(|b| {
                    let (l, t, r, b) = (b.min_x, b.min_y, b.max_x, b.max_y);
                    vec![(l, t), (r, t), (r, b), (l, b)]
                }));
            }
        }
        out.extend(closed.into_iter().map(|points| Ring { front, points }));
    }
    out
}

/// The outlines of a part at a position, turned over top to bottom first if it is flipped, as
/// KiCad keeps it.
pub fn placed(rings: &[Ring], at: Point, rotation: f64, flipped: bool) -> Vec<Ring> {
    let turn = |p: &Point| place(at, rotation, (p.0, if flipped { -p.1 } else { p.1 }));
    rings
        .iter()
        .map(|r| Ring {
            front: r.front != flipped,
            points: r.points.iter().map(turn).collect(),
        })
        .collect()
}

type Side = (Point, Point);

fn sides(ring: &Ring) -> Vec<Side> {
    let next = ring.points.iter().cycle().skip(1);
    ring.points.iter().copied().zip(next.copied()).collect()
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

/// Where a height crosses the sides of an outline, left to right.
fn cuts(ring: &[Side], y: f64) -> Vec<f64> {
    let across = ring.iter().filter(|s| (s.0 .1 > y) != (s.1 .1 > y));
    let mut x: Vec<f64> = across.map(|s| x_at(*s, y)).collect();
    x.sort_by(f64::total_cmp);
    x
}

fn within(ring: &[Side], p: Point) -> bool {
    cuts(ring, p.1).iter().filter(|x| **x < p.0).count() % 2 == 1
}

fn area(ring: &[Side]) -> f64 {
    let twice: f64 = ring.iter().map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum();
    twice.abs() / 2.0
}

/// One side of a part: its outlines, each with the numbers of those it lies in.
struct Region(Vec<(Vec<Side>, Vec<usize>)>);

impl Region {
    fn new(rings: &[Ring], front: bool) -> Region {
        let all = rings.iter().filter(|r| r.front == front);
        let rings: Vec<Vec<Side>> = all.map(sides).collect();
        let around = |r: &Vec<Side>| {
            let holds =
                |o: &Vec<Side>| area(o) > area(r) + 1e-6 && r.iter().all(|side| within(o, side.0));
            (0..rings.len()).filter(|&i| holds(&rings[i])).collect()
        };
        let outer: Vec<Vec<usize>> = rings.iter().map(around).collect();
        Region(rings.into_iter().zip(outer).collect())
    }

    /// An outline is solid, one in it is a hole, one in that is solid again. A hole cuts
    /// only the outlines it lies in.
    fn holds(&self, p: Point) -> bool {
        let around: Vec<usize> = (0..self.0.len())
            .filter(|&i| within(&self.0[i].0, p))
            .collect();
        let depth = |i: usize| self.0[i].1.len();
        let cut = |i: usize| {
            let hole = |&j: &usize| self.0[j].1.contains(&i) && depth(j) == depth(i) + 1;
            around.iter().any(hole)
        };
        around.iter().any(|&i| depth(i) % 2 == 0 && !cut(i))
    }
}

/// The area two parts share, in mm², on the side of the board where it is larger.
pub fn shared(a: &[Ring], b: &[Ring]) -> f64 {
    let on = |front: bool| {
        let (a, b) = (Region::new(a, front), Region::new(b, front));
        if a.0.is_empty() || b.0.is_empty() {
            return 0.0;
        }
        let rings: Vec<&Vec<Side>> = a.0.iter().chain(&b.0).map(|r| &r.0).collect();
        let all: Vec<Side> = rings.iter().flat_map(|r| r.iter().copied()).collect();
        // Between these heights every side is straight and none cross, so the width at the
        // middle of a slice gives its exact area.
        let mut heights: Vec<f64> = all.iter().map(|s| s.0 .1).collect();
        for (i, p) in all.iter().enumerate() {
            heights.extend(all[..i].iter().filter_map(|q| crossing(*p, *q)));
        }
        heights.sort_by(f64::total_cmp);
        let slice = |h: &[f64]| {
            if h[1] - h[0] < 1e-9 {
                return 0.0;
            }
            let y = (h[0] + h[1]) / 2.0;
            let mut x: Vec<f64> = rings.iter().flat_map(|r| cuts(r, y)).collect();
            x.sort_by(f64::total_cmp);
            let both = |x: &&[f64]| {
                let p = ((x[0] + x[1]) / 2.0, y);
                a.holds(p) && b.holds(p)
            };
            let width: f64 = x.windows(2).filter(both).map(|x| x[1] - x[0]).sum();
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
        let over = placed(&t, (0.0, 0.0), 0.0, true);
        assert!(near(shared(&over, &under), 4.0));
        // KiCad turns a part over top to bottom, so the wide end is now below.
        let beside = |y: f64| shared(&over, &placed(&small, (8.0, y), 0.0, true));
        assert_eq!((beside(-7.0), beside(7.0) > 3.9), (0.0, true));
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
        // A second outline over the hole is solid there.
        let bar = r#"(fp_rect (start 0 -2) (end 12 2) (width 0.05) (layer "F.CrtYd"))"#;
        let mut both = ring.clone();
        both.extend(rings(bar));
        assert!(near(shared(&both, &small), 2.0));
        // An outline that does not close counts as its box.
        let open = rings(&lines(&T[..7], "F.CrtYd").replacen("(end 10 -10)", "(end 9 -10)", 1));
        assert_eq!(open[0].points.len(), 4);
        // Also when another outline is closed, which the box must not cut.
        let rect = r#"(fp_rect (start -5 -5) (end 5 5) (width 0.05) (layer "F.CrtYd"))"#;
        let stray = r#"(fp_line (start -4 -4) (end 4 -4) (width 0.05) (layer "F.CrtYd"))"#;
        assert!(near(shared(&rings(&format!("{rect}{stray}")), &small), 4.0));
        // Outlines that repeat or partly cover each other are no holes.
        let cross = r#"(fp_rect (start -2 -9) (end 2 9) (width 0.05) (layer "F.CrtYd"))"#;
        for more in [rect, cross] {
            assert!(near(shared(&rings(&format!("{rect}{more}")), &small), 4.0));
        }
    }
}
