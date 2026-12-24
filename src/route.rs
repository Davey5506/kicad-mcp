//! Finds tidy paths for schematic wires on the 1.27 mm grid.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::scene::{Dir, Groups, Rect, Scene, DOWN, GRID, LEFT, RIGHT, UP};
use crate::schematic::{LabelKind, Pt};

const DIRS: [Dir; 4] = [RIGHT, UP, LEFT, DOWN];

/// A symbol body, a pin of another net or something else a wire must not touch.
const BLOCKED: u8 = 1;
/// Another net's wire runs through, sideways or up and down. It may be crossed.
const ACROSS: u8 = 2;
const ALONG: u8 = 4;
/// Text sits here.
const TEXT: u8 = 8;
/// Just outside another pin, where its own wire will want to go.
const BUSY: u8 = 16;

const TURN: u32 = 3;
const CROSSING: u32 = 12;
const OVER_TEXT: u32 = 8;
const BUSY_COST: u32 = 3;
const SIDEWAYS: u32 = 3;

/// A place a path may start or end. `out` is the way a wire leaves a pin.
#[derive(Debug, Clone, Copy)]
pub struct Port {
    pub at: Pt,
    pub out: Option<Dir>,
}

/// The grid around the items of one net, with everything that is in the way.
pub struct Field {
    origin: Pt,
    w: i64,
    h: i64,
    cells: Vec<u8>,
}

fn on_grid(p: Pt) -> bool {
    p.0 % GRID == 0 && p.1 % GRID == 0
}

fn is_across(w: (Pt, Pt)) -> bool {
    w.0 .1 == w.1 .1
}

impl Field {
    /// `own` tells which wire groups belong to the net being drawn.
    pub fn new(s: &Scene, groups: &Groups, own: &dyn Fn(usize) -> bool) -> Field {
        let around = s.extent().unwrap_or(Rect::at((0, 0))).grow(20 * GRID);
        let origin = (
            around.l.div_euclid(GRID) * GRID,
            around.t.div_euclid(GRID) * GRID,
        );
        let mut f = Field {
            origin,
            w: around.width() / GRID + 3,
            h: around.height() / GRID + 3,
            cells: Vec::new(),
        };
        f.cells = vec![0; (f.w * f.h) as usize];
        for part in &s.parts {
            f.fill(part.body, BLOCKED);
            for t in &part.texts {
                f.fill(*t, TEXT);
            }
        }
        for (i, part) in s.parts.iter().enumerate() {
            for (k, pin) in part.pins.iter().enumerate() {
                f.fill(Rect::of(pin.at, pin.root()), BLOCKED);
                if !own(groups.pin((i, k))) {
                    for d in 1..=2 {
                        let p = (
                            pin.at.0 + pin.out.0 * d * GRID,
                            pin.at.1 + pin.out.1 * d * GRID,
                        );
                        f.mark(p, BUSY);
                    }
                }
            }
        }
        for (r, pins) in &s.sheets {
            f.fill(*r, BLOCKED);
            for (_, p) in pins {
                f.stop(*p);
            }
        }
        for b in &s.buses {
            f.fill(Rect::of(b.0, b.1), BLOCKED);
        }
        for r in &s.notes {
            f.fill(*r, TEXT);
        }
        for (i, w) in s.wires.iter().enumerate() {
            if own(groups.wire(i)) {
                continue;
            }
            f.fill(
                Rect::of(w.0, w.1),
                if is_across(*w) { ACROSS } else { ALONG },
            );
            f.stop(w.0);
            f.stop(w.1);
        }
        for (i, l) in s.labels.iter().enumerate() {
            f.fill(
                l.rect(),
                if l.kind == LabelKind::Local {
                    TEXT
                } else {
                    BLOCKED
                },
            );
            if !own(groups.label(i)) {
                f.stop(l.at);
            }
        }
        for &p in &s.no_connects {
            f.stop(p);
        }
        f
    }

    fn cell(&self, p: Pt) -> Option<usize> {
        let (x, y) = (
            (p.0 - self.origin.0).div_euclid(GRID),
            (p.1 - self.origin.1).div_euclid(GRID),
        );
        (x >= 0 && y >= 0 && x < self.w && y < self.h).then(|| (y * self.w + x) as usize)
    }

    fn point(&self, cell: usize) -> Pt {
        let c = cell as i64;
        (
            self.origin.0 + c % self.w * GRID,
            self.origin.1 + c / self.w * GRID,
        )
    }

    fn mark(&mut self, p: Pt, flag: u8) {
        if on_grid(p) {
            if let Some(c) = self.cell(p) {
                self.cells[c] |= flag;
            }
        }
    }

    /// Blocks a point where touching would connect, on the grid or beside it.
    fn stop(&mut self, p: Pt) {
        let down = (p.0.div_euclid(GRID) * GRID, p.1.div_euclid(GRID) * GRID);
        let up = (p.0 + (-p.0).rem_euclid(GRID), p.1 + (-p.1).rem_euclid(GRID));
        self.fill(Rect::of(down, up), BLOCKED);
    }

    fn fill(&mut self, r: Rect, flag: u8) {
        let mut y = r.t + (-r.t).rem_euclid(GRID);
        while y <= r.b {
            let mut x = r.l + (-r.l).rem_euclid(GRID);
            while x <= r.r {
                self.mark((x, y), flag);
                x += GRID;
            }
            y += GRID;
        }
    }

    fn flags(&self, p: Pt) -> u8 {
        self.cell(p).map_or(BLOCKED, |c| self.cells[c])
    }

    /// True when a wire may end here without touching another net's wire.
    pub fn may_end(&self, p: Pt) -> bool {
        on_grid(p) && self.flags(p) & (ACROSS | ALONG) == 0
    }

    pub fn is_free(&self, p: Pt) -> bool {
        self.may_end(p) && self.flags(p) & BLOCKED == 0
    }

    /// Walks outwards from `from` up to a cost of `cap`, stopping early at one of `to`.
    pub fn walk(&self, from: &[Port], to: &[Port], cap: u32) -> Walk<'_> {
        let mut dist = vec![u32::MAX; self.cells.len() * 4];
        let mut prev = vec![u32::MAX; self.cells.len() * 4];
        let mut heap: BinaryHeap<Reverse<(u32, usize)>> = BinaryHeap::new();
        let target = |p: Pt| to.iter().find(|t| t.at == p);
        let mut starts = vec![false; self.cells.len()];
        for s in from.iter().filter(|s| self.may_end(s.at)) {
            let Some(c) = self.cell(s.at) else { continue };
            starts[c] = true;
            for (d, dir) in DIRS.iter().enumerate() {
                let cost = match s.out {
                    Some(o) if o != *dir => TURN + SIDEWAYS,
                    _ => 0,
                };
                let n = c * 4 + d;
                if cost < dist[n] {
                    dist[n] = cost;
                    heap.push(Reverse((cost, n)));
                }
            }
        }
        let mut found = None;
        while let Some(Reverse((cost, n))) = heap.pop() {
            if cost > dist[n] {
                continue;
            }
            let (c, d) = (n / 4, n % 4);
            let p = self.point(c);
            if prev[n] != u32::MAX && target(p).is_some() {
                found = Some(n);
                break;
            }
            let through = self.cells[c] & (ACROSS | ALONG) != 0;
            for (nd, dir) in DIRS.iter().enumerate() {
                let start = prev[n] == u32::MAX && starts[c];
                // Go straight over another wire, never turn on it or go back.
                if nd != d && (through || start || (nd + 2) % 4 == d) {
                    continue;
                }
                let q = (p.0 + dir.0 * GRID, p.1 + dir.1 * GRID);
                let Some(qc) = self.cell(q) else { continue };
                let flags = self.cells[qc];
                let goal = target(q).filter(|_| self.may_end(q));
                let mut step = 1;
                if nd != d {
                    step += TURN;
                }
                match goal {
                    Some(t) => {
                        if t.out.is_some_and(|o| (o.0 + dir.0, o.1 + dir.1) != (0, 0)) {
                            step += SIDEWAYS;
                        }
                    }
                    None => {
                        let parallel = if dir.0 != 0 { ACROSS } else { ALONG };
                        if flags & (BLOCKED | parallel) != 0 || starts[qc] {
                            continue;
                        }
                        if flags & (ACROSS | ALONG) != 0 {
                            step += CROSSING;
                        }
                        if flags & TEXT != 0 {
                            step += OVER_TEXT;
                        }
                        if flags & BUSY != 0 {
                            step += BUSY_COST;
                        }
                    }
                }
                let next = cost + step;
                let m = qc * 4 + nd;
                if next <= cap && next < dist[m] {
                    dist[m] = next;
                    prev[m] = n as u32;
                    heap.push(Reverse((next, m)));
                }
            }
        }
        Walk {
            field: self,
            dist,
            prev,
            found,
        }
    }
}

pub struct Walk<'a> {
    field: &'a Field,
    dist: Vec<u32>,
    prev: Vec<u32>,
    found: Option<usize>,
}

impl Walk<'_> {
    /// Corner points of the path to the nearest target.
    pub fn path(&self) -> Option<Vec<Pt>> {
        self.found.map(|n| self.trace(n))
    }

    fn trace(&self, mut n: usize) -> Vec<Pt> {
        let mut pts = vec![self.field.point(n / 4)];
        while self.prev[n] != u32::MAX {
            n = self.prev[n] as usize;
            let p = self.field.point(n / 4);
            let len = pts.len();
            // Keep corners only.
            if len >= 2 {
                let (a, b) = (pts[len - 2], pts[len - 1]);
                if (a.0 == b.0 && b.0 == p.0) || (a.1 == b.1 && b.1 == p.1) {
                    pts[len - 1] = p;
                    continue;
                }
            }
            pts.push(p);
        }
        pts.reverse();
        pts
    }

    /// Every point reached: (cost, point, the way the path arrives, state).
    pub fn reached(&self) -> impl Iterator<Item = (u32, Pt, Option<Dir>, usize)> + '_ {
        self.dist
            .iter()
            .enumerate()
            .filter(|(_, d)| **d != u32::MAX)
            .map(|(n, d)| {
                let arrives = (self.prev[n] != u32::MAX).then(|| DIRS[n % 4]);
                (*d, self.field.point(n / 4), arrives, n)
            })
    }

    pub fn path_to(&self, state: usize) -> Vec<Pt> {
        self.trace(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(x: i64, y: i64) -> Pt {
        (x * GRID, y * GRID)
    }

    fn port(p: Pt, out: Dir) -> Port {
        Port {
            at: p,
            out: Some(out),
        }
    }

    fn field(s: &Scene) -> Field {
        Field::new(s, &Groups::new(s, false), &|_| false)
    }

    #[test]
    fn goes_straight_when_it_can_and_turns_little() {
        let s = Scene::default();
        let f = field(&s);
        let p = f.walk(&[port(g(0, 0), RIGHT)], &[port(g(8, 0), LEFT)], 100);
        assert_eq!(p.path().unwrap(), [g(0, 0), g(8, 0)]);
        let p = f.walk(&[port(g(0, 0), RIGHT)], &[port(g(8, 4), UP)], 100);
        assert_eq!(p.path().unwrap(), [g(0, 0), g(8, 0), g(8, 4)]);
    }

    #[test]
    fn crosses_wires_but_never_joins_or_follows_them() {
        let s = Scene {
            wires: vec![(g(4, -3), g(4, 3)), (g(6, 0), g(9, 0))],
            ..Default::default()
        };
        let f = field(&s);
        let path = f
            .walk(&[port(g(0, 0), RIGHT)], &[port(g(12, 0), LEFT)], 200)
            .path()
            .unwrap();
        for w in path.windows(2) {
            for e in [g(4, -3), g(4, 3), g(6, 0), g(9, 0)] {
                assert!(!crate::scene::on_segment(e, (w[0], w[1])), "{path:?}");
            }
        }
        assert!(!path[1..path.len() - 1].iter().any(|p| p.0 == 4 * GRID));
    }

    #[test]
    fn respects_the_cost_limit() {
        let s = Scene::default();
        let f = field(&s);
        assert!(f
            .walk(&[port(g(0, 0), RIGHT)], &[port(g(9, 0), LEFT)], 8)
            .path()
            .is_none());
    }
}
