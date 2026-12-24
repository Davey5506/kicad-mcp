//! Chooses where new schematic symbols go, how they are turned and where
//! their reference and value are written.

use crate::scene::{
    bounds, shape_at, text_rect, Dir, Pin, Rect, Turn, DOWN, GRID, LEFT, RIGHT, UP,
};
use crate::schematic::{LibSymbol, Pt};

/// Symbols sit on this grid so their pins meet KiCad's default one.
const STEP: i64 = 2 * GRID;
/// Parts with more pins than this stay in the middle of their own block.
const SMALL: usize = 4;
/// Drawings such as op-amps read best the way the library draws them.
const MIRRORED: i64 = 4;

/// The space wanted between two parts, in grid steps, and the cost of each step missing.
/// Chosen by drawing 27 circuits and counting overlaps and crossed wires.
const AIR: i64 = 4;
const AIR_COST: i64 = 2;
/// The same between parts with more than two pins, plus a step for each net they share.
const CHIP_AIR: i64 = 12;
const CHIP_AIR_COST: i64 = 3;
const SHARED_AIR: i64 = 8;
/// A body in front of a connected pin.
const IN_THE_WAY: i64 = 40;
/// Two pins of different nets that need the same space.
const LANES_MEET: i64 = 10;
/// The space a power symbol takes, along the pin and to each side of it.
const POWER_LONG: i64 = 5;
const POWER_WIDE: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Caption {
    pub at: Pt,
    /// -1 right, 0 centred, 1 left justified, as seen on the sheet.
    pub justify: i32,
    pub rect: Rect,
}

fn caption(at: Pt, justify: i32, text: &str) -> Caption {
    let rect = match justify {
        0 => text_rect(at, text, RIGHT, true),
        1 => text_rect(at, text, RIGHT, false),
        _ => text_rect(at, text, LEFT, false),
    };
    Caption { at, justify, rect }
}

/// Puts the reference and value on a side of the body that has no pins.
pub fn captions(body: Rect, pins: &[Pin], reference: &str, value: &str) -> [Caption; 2] {
    let busy = |d: Dir| pins.iter().any(|p| p.out == d && !p.hidden);
    // Some units, such as an op-amp's supply pins, have no body: clear the pin names.
    let body = if body.width() < GRID {
        Rect {
            l: body.l - 2 * GRID,
            r: body.r + 2 * GRID,
            ..body
        }
    } else {
        body
    };
    let (cx, cy) = body.center();
    let gap = GRID * 3 / 4;
    let beside = |x: i64, j: i32| {
        [
            caption((x, cy - GRID), j, reference),
            caption((x, cy + GRID), j, value),
        ]
    };
    if !busy(UP) && !busy(DOWN) && body.height() <= 5 * GRID {
        [
            caption((cx, body.t - 2 * gap), 0, reference),
            caption((cx, body.b + 2 * gap), 0, value),
        ]
    } else if !busy(RIGHT) {
        beside(body.r + gap, 1)
    } else if !busy(LEFT) {
        beside(body.l - gap, -1)
    } else if !busy(UP) {
        [
            caption((body.l, body.t - 7 * GRID / 2), 1, reference),
            caption((body.l, body.t - 3 * GRID / 2), 1, value),
        ]
    } else if !busy(DOWN) {
        [
            caption((body.l, body.b + 3 * GRID / 2), 1, reference),
            caption((body.l, body.b + 7 * GRID / 2), 1, value),
        ]
    } else {
        // Pins all round: use the corner past the last pin on the top edge.
        let x = pins
            .iter()
            .filter(|p| p.out == UP)
            .map(|p| p.at.0)
            .max()
            .unwrap_or(cx)
            + 2 * GRID;
        [
            caption((x, body.t - 7 * GRID / 2), 1, reference),
            caption((x, body.t - 3 * GRID / 2), 1, value),
        ]
    }
}

/// One unit of a symbol to place.
#[derive(Clone)]
pub struct Want<'a> {
    pub lib: &'a LibSymbol,
    pub unit: u32,
    pub reference: String,
    pub value: String,
    /// The net each pin will join, in the order of the unit's pins.
    pub nets: Vec<Option<usize>>,
    pub at: Option<Pt>,
    pub turn: Option<Turn>,
    /// Goes in a row below this area when there is no place next to what it connects to.
    pub below: Option<Rect>,
    /// Goes in that row even if it connects to parts elsewhere.
    pub row: bool,
}

/// A net as placement sees it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Net {
    /// Drawn with power symbols, which point this way. Such nets do not pull parts together.
    pub power: Option<Dir>,
    /// Letters in its name, for the room a label takes.
    pub letters: i64,
}

/// A symbol with a position, new or already on the sheet.
#[derive(Clone)]
pub struct Spot {
    /// Body, pins and texts.
    pub bodies: Vec<Rect>,
    /// Each pin's net, position and the way a wire leaves it.
    pub pins: Vec<(Option<usize>, Pt, Dir)>,
}

impl Spot {
    /// A place that is taken by something without pins.
    pub fn of(area: Rect) -> Spot {
        Spot {
            bodies: vec![area],
            pins: Vec::new(),
        }
    }
}

pub struct Placer {
    spots: Vec<Spot>,
    nets: Vec<Net>,
    /// Page area for new content.
    page: Rect,
    /// Draws one block, which is moved to its place later.
    block: bool,
}

fn manhattan(a: Pt, b: Pt) -> i64 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs()
}

fn snap(p: Pt, step: i64) -> Pt {
    (
        (p.0 + step / 2).div_euclid(step) * step,
        (p.1 + step / 2).div_euclid(step) * step,
    )
}

/// Free space between two boxes, along the axis where they are further apart.
fn gap(a: Rect, b: Rect) -> i64 {
    let x = (a.l - b.r).max(b.l - a.r);
    let y = (a.t - b.b).max(b.t - a.b);
    x.max(y).max(0)
}

/// Room in front of a pin for its label, power symbol or wire.
fn lane(at: Pt, out: Dir) -> Rect {
    let far = (at.0 + out.0 * 6 * GRID, at.1 + out.1 * 6 * GRID);
    let r = Rect::of(at, far);
    if out.0 != 0 {
        Rect {
            t: r.t - GRID / 2,
            b: r.b + GRID / 2,
            ..r
        }
    } else {
        Rect {
            l: r.l - GRID / 2,
            r: r.r + GRID / 2,
            ..r
        }
    }
}

/// Where a row of parts below an area starts, with room for power symbols in between.
fn row_below(e: Rect) -> Rect {
    Rect {
        t: e.b + 9 * GRID,
        ..e
    }
}

struct Pose {
    at: Pt,
    turn: Turn,
    bodies: Vec<Rect>,
    pins: Vec<(Option<usize>, Pt, Dir)>,
}

fn pose(w: &Want, turn: Turn) -> Pose {
    let (pins, body) = shape_at(w.lib, w.unit, 1, (0, 0), turn);
    let extent = pins.iter().fold(body, |r, p| r.with(p.at));
    let mut bodies = vec![extent];
    bodies.extend(captions(body, &pins, &w.reference, &w.value).map(|c| c.rect));
    Pose {
        at: (0, 0),
        turn,
        bodies,
        pins: pins
            .iter()
            .enumerate()
            .map(|(i, p)| (w.nets.get(i).copied().flatten(), p.at, p.out))
            .collect(),
    }
}

impl Pose {
    fn moved(&self, by: Pt) -> Pose {
        Pose {
            at: by,
            turn: self.turn,
            bodies: self.bodies.iter().map(|r| r.shift(by)).collect(),
            pins: self
                .pins
                .iter()
                .map(|(n, p, d)| (*n, (p.0 + by.0, p.1 + by.1), *d))
                .collect(),
        }
    }
}

impl Placer {
    /// `existing` is what the sheet already holds.
    pub fn new(existing: Vec<Spot>, nets: Vec<Net>, page: Rect) -> Placer {
        Placer {
            spots: existing,
            nets,
            page,
            block: false,
        }
    }

    pub fn block(mut self) -> Placer {
        self.block = true;
        self
    }

    /// The area of all parts with their labels and power symbols.
    pub fn reach(&self) -> Option<Rect> {
        bounds(self.room())
    }

    /// What the parts take up, with room for their labels and power symbols.
    pub fn room(&self) -> Vec<Rect> {
        let fronts = self
            .spots
            .iter()
            .flat_map(|s| &s.pins)
            .filter_map(|(n, at, out)| {
                let net = &self.nets[(*n)?];
                let long = if net.power.is_some() {
                    0
                } else {
                    net.letters + 2
                };
                let far = (at.0 + out.0 * long * GRID, at.1 + out.1 * long * GRID);
                Some(self.front(*n, *at, *out).union(Rect::of(*at, far)))
            });
        let bodies = self.spots.iter().flat_map(|s| s.bodies.iter().copied());
        bodies.chain(fronts).collect()
    }

    fn signal(&self, net: Option<usize>) -> Option<usize> {
        net.filter(|&n| self.nets[n].power.is_none())
    }

    fn poses(&self, w: &Want) -> Vec<Pose> {
        if let Some(t) = w.turn {
            return vec![pose(w, t)];
        }
        let plain = Turn::default();
        let mirrored = Turn {
            mirror_y: true,
            ..plain
        };
        let first = pose(w, plain);
        let one_sided = first.pins.windows(2).all(|p| p[0].2 == p[1].2);
        let turns: Vec<Turn> = if one_sided && first.pins.len() > 1 {
            vec![plain, mirrored]
        } else if first.pins.len() <= 2 {
            [0, 90, 180, 270]
                .into_iter()
                .map(|angle| Turn { angle, ..plain })
                .collect()
        } else if first.pins.len() <= SMALL {
            vec![plain, mirrored]
        } else {
            vec![plain]
        };
        turns.into_iter().map(|t| pose(w, t)).collect()
    }

    /// How badly the pins point the wrong way for the power symbols they get.
    fn power_cost(&self, p: &Pose) -> i64 {
        p.pins
            .iter()
            .filter_map(|(n, _, out)| Some((self.nets[(*n)?].power?, *out)))
            .map(|(want, out)| match (want.0 + out.0, want.1 + out.1) {
                _ if want == out => 0,
                (0, 0) => 12,
                _ => 5,
            })
            .sum()
    }

    /// Room in front of a pin for what will be drawn there.
    fn front(&self, net: Option<usize>, at: Pt, out: Dir) -> Rect {
        let power = net.and_then(|n| self.nets[n].power).is_some();
        if !power {
            return lane(at, out);
        }
        let (long, wide) = (POWER_LONG * GRID, POWER_WIDE * GRID);
        let far = (at.0 + out.0 * long, at.1 + out.1 * long);
        let side = (out.1.abs() * wide, out.0.abs() * wide);
        let r = Rect::of(at, far);
        Rect {
            l: r.l - side.0,
            r: r.r + side.0,
            t: r.t - side.1,
            b: r.b + side.1,
        }
    }

    /// The cost of bodies in front of connected pins. A pin of the same net may be there.
    fn blocked(
        &self,
        pins: &[(Option<usize>, Pt, Dir)],
        bodies: &[Rect],
        theirs: &[(Option<usize>, Pt, Dir)],
    ) -> i64 {
        let mut cost = 0;
        for (n, at, out) in pins.iter().filter(|x| x.0.is_some()) {
            let l = self.front(*n, *at, *out);
            let mate = theirs
                .iter()
                .any(|(m, q, _)| m == n && self.signal(*n).is_some() && l.contains(*q));
            if !mate && bodies.iter().any(|b| b.hits(l)) {
                cost += IN_THE_WAY;
            }
        }
        cost
    }

    /// None when the pose lands on something.
    fn cost(&self, p: &Pose) -> Option<i64> {
        let room = GRID;
        let near: Vec<&Spot> = {
            let all = bounds(p.bodies.iter().copied())?.grow(24 * GRID);
            self.spots
                .iter()
                .filter(|s| s.bodies.iter().any(|b| b.hits(all)))
                .collect()
        };
        for s in &near {
            for a in &s.bodies {
                if p.bodies.iter().any(|b| b.grow(room).hits(*a)) {
                    return None;
                }
            }
        }
        let mut cost = self.power_cost(p);
        if p.turn.mirror_y && p.pins.len() > 2 {
            cost += MIRRORED;
        }
        for s in &near {
            // Closeness is fine between small parts, not between chips.
            let big = p.pins.len().min(s.pins.len()) > 2;
            // Many shared nets pull hard and need room for many wires or labels.
            let shared = p
                .pins
                .iter()
                .filter(|(n, ..)| self.signal(*n).is_some() && s.pins.iter().any(|q| q.0 == *n))
                .count() as i64;
            let (air, weight) = if big {
                (CHIP_AIR + shared.min(SHARED_AIR), CHIP_AIR_COST + shared)
            } else {
                (AIR, AIR_COST)
            };
            let gap = p
                .bodies
                .iter()
                .flat_map(|a| s.bodies.iter().map(|b| gap(*a, *b)))
                .min()
                .unwrap_or(i64::MAX);
            // Wires, labels and notes on the sheet have no pins and need no space around them.
            if !s.pins.is_empty() {
                cost += (air - gap / GRID).max(0) * weight;
            }
            for (n, at, out) in p.pins.iter().filter(|x| x.0.is_some()) {
                let l = self.front(*n, *at, *out);
                for (m, q, qout) in s.pins.iter().filter(|x| x.0.is_some()) {
                    // Each pin gets its own power symbol, also on the same net.
                    let apart = n != m || self.signal(*n).is_none();
                    if apart && l.hits(self.front(*m, *q, *qout)) {
                        cost += LANES_MEET;
                    }
                }
            }
            cost += self.blocked(&s.pins, &p.bodies, &p.pins);
            cost += self.blocked(&p.pins, &s.bodies, &s.pins);
        }
        for (n, at, out) in &p.pins {
            let Some(n) = self.signal(*n) else { continue };
            let best = self
                .spots
                .iter()
                .flat_map(|s| &s.pins)
                .filter(|x| x.0 == Some(n))
                .map(|(_, q, qout)| {
                    let mut c = manhattan(*at, *q) / GRID;
                    if at.0 != q.0 && at.1 != q.1 {
                        c += 3;
                    }
                    let towards = |from: Pt, d: Dir, to: Pt| {
                        (to.0 - from.0) * d.0 + (to.1 - from.1) * d.1 > 0
                    };
                    if !towards(*at, *out, *q) {
                        c += 4;
                    }
                    if !towards(*q, *qout, *at) {
                        c += 4;
                    }
                    c
                })
                .min();
            cost += best.unwrap_or(0);
        }
        Some(cost)
    }

    fn take(&mut self, p: &Pose) {
        self.spots.push(Spot {
            bodies: p.bodies.clone(),
            pins: p.pins.clone(),
        });
    }

    fn extent(&self) -> Option<Rect> {
        bounds(self.spots.iter().flat_map(|s| s.bodies.iter().copied()))
    }

    /// The best spot next to the parts this one connects to.
    fn beside(&self, w: &Want) -> Option<Pose> {
        // Look close by first, then wider and coarser.
        self.around(w, 1..=12, 7, 1)
            .or_else(|| self.around(w, -14..=22, 24, 2))
    }

    fn around(
        &self,
        w: &Want,
        ahead: std::ops::RangeInclusive<i64>,
        aside: i64,
        step: usize,
    ) -> Option<Pose> {
        let mut best: Option<(i64, Pose)> = None;
        for p in self.poses(w) {
            for (n, own, _) in &p.pins {
                let Some(n) = self.signal(*n) else { continue };
                let mates = self
                    .spots
                    .iter()
                    .flat_map(|s| &s.pins)
                    .filter(|x| x.0 == Some(n))
                    .take(16);
                for (_, q, out) in mates {
                    for k in ahead.clone().step_by(step) {
                        for j in (-aside..=aside).step_by(step) {
                            let target = (
                                q.0 + out.0 * k * STEP + out.1 * j * STEP,
                                q.1 + out.1 * k * STEP + out.0 * j * STEP,
                            );
                            let by = snap((target.0 - own.0, target.1 - own.1), GRID);
                            let m = p.moved(by);
                            let Some(c) = self.cost(&m) else { continue };
                            if best.as_ref().is_none_or(|b| c < b.0) {
                                best = Some((c, m));
                            }
                        }
                    }
                }
            }
        }
        best.map(|b| b.1)
    }

    /// The first free spot in a new block, left to right and then down.
    fn apart(&self, w: &Want, shelf: Option<Rect>) -> Pose {
        let mut poses = self.poses(w);
        poses.sort_by_key(|p| self.power_cost(p));
        let p = poses.swap_remove(0);
        let size = bounds(p.bodies.iter().copied()).unwrap_or(Rect::at((0, 0)));
        let margin = 5 * GRID;
        let start = match (shelf, self.extent()) {
            // Continue the row of power-only parts.
            (Some(s), _) => (s.l - size.l, s.t - size.t),
            (None, None) if self.block => return p.moved(snap((-size.l, -size.t), STEP)),
            (None, None) => {
                let (cx, cy) = self.page.center();
                return p.moved(snap((cx - size.center().0, cy - size.center().1), STEP));
            }
            (None, Some(e)) => (e.r + 12 * GRID - size.l, e.t - size.t),
        };
        let mut at = snap(start, STEP);
        let mut wrapped = false;
        loop {
            let m = p.moved(at);
            let r = bounds(m.bodies.iter().copied())
                .unwrap_or(size)
                .grow(margin);
            let clear = self
                .spots
                .iter()
                .all(|s| s.bodies.iter().all(|b| !b.hits(r)));
            // At the start of a row there is nothing to gain from another one.
            let first = std::mem::take(&mut wrapped);
            if clear && (first || r.r <= self.page.r || r.width() > self.page.width()) {
                return m;
            }
            at.0 += STEP;
            if at.0 + size.r > self.page.r.max(self.page.l + size.width() + 2 * margin) {
                at.0 = snap((self.page.l - size.l + margin, 0), STEP).0;
                // Rows of a block leave room for the power symbols between them.
                wrapped = true;
                at.1 += if self.block { 8 } else { 4 } * STEP;
            }
        }
    }

    /// Places every symbol. The result is in the order of `wants`.
    pub fn arrange(&mut self, wants: &[&Want]) -> Vec<(Pt, Turn)> {
        let mut out: Vec<Option<(Pt, Turn)>> = vec![None; wants.len()];
        for (i, w) in wants.iter().enumerate() {
            if let Some(at) = w.at {
                let best = self
                    .poses(w)
                    .into_iter()
                    .map(|p| p.moved(at))
                    .next()
                    .unwrap_or_else(|| pose(w, Turn::default()).moved(at));
                self.take(&best);
                out[i] = Some((best.at, best.turn));
            }
        }
        let signals = |w: &&Want| w.nets.iter().filter(|n| self.signal(**n).is_some()).count();
        let mut counts: Vec<usize> = wants.iter().map(signals).collect();
        // Parts on power nets only, such as decoupling capacitors, go last in a row.
        for (i, w) in wants.iter().enumerate() {
            if counts[i] == 0 && w.nets.len() > SMALL {
                counts[i] = 1;
            }
        }
        loop {
            // The part with the most connections to what is placed comes next.
            let next = (0..wants.len())
                .filter(|&i| out[i].is_none() && counts[i] > 0)
                .map(|i| {
                    let links = wants[i]
                        .nets
                        .iter()
                        .filter_map(|n| self.signal(*n))
                        .filter(|n| {
                            self.spots
                                .iter()
                                .any(|s| s.pins.iter().any(|p| p.0 == Some(*n)))
                        })
                        .count();
                    (links.min(3), wants[i].nets.len(), std::cmp::Reverse(i))
                })
                .max();
            let Some((links, _, std::cmp::Reverse(i))) = next else {
                break;
            };
            let w = wants[i];
            let p = (links > 0 && !w.row)
                .then(|| self.beside(w))
                .flatten()
                .unwrap_or_else(|| self.apart(w, w.below.map(row_below)));
            self.take(&p);
            out[i] = Some((p.at, p.turn));
        }
        let shelf = self.extent().filter(|_| !self.block).map(row_below);
        for (i, w) in wants.iter().enumerate() {
            if out[i].is_none() {
                let p = self.apart(w, w.below.map(row_below).or(shelf));
                self.take(&p);
                out[i] = Some((p.at, p.turn));
            }
        }
        out.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::lib_symbol;
    use crate::sexpr::parse;

    fn resistor() -> LibSymbol {
        lib_symbol(
            &parse(
                r#"(symbol "R" (symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54)))
                (symbol "R_1_1" (pin passive line (at 0 3.81 270) (length 1.27) (name "") (number "1"))
                (pin passive line (at 0 -3.81 90) (length 1.27) (name "") (number "2"))))"#,
            )
            .unwrap(),
        )
    }

    fn want(lib: &LibSymbol, nets: [usize; 2]) -> Want<'_> {
        Want {
            lib,
            unit: 1,
            reference: "R1".into(),
            value: "10k".into(),
            nets: nets.into_iter().map(Some).collect(),
            at: None,
            turn: None,
            below: None,
            row: false,
        }
    }

    #[test]
    fn a_divider_lines_up_with_power_up_and_ground_down() {
        let r = resistor();
        let nets = vec![
            Net {
                power: Some(UP),
                letters: 0,
            },
            Net::default(),
            Net {
                power: Some(DOWN),
                letters: 0,
            },
        ];
        let page = Rect::of((0, 0), (2_970_000, 2_100_000));
        let mut p = Placer::new(Vec::new(), nets, page);
        let out = p.arrange(&[&want(&r, [0, 1]), &want(&r, [1, 2])]);
        assert_eq!(out[0].0 .0, out[1].0 .0, "same column: {out:?}");
        assert!(out[1].0 .1 > out[0].0 .1, "ground side below: {out:?}");
        assert_eq!((out[0].1.angle, out[1].1.angle), (0, 0));
    }

    #[test]
    fn chips_leave_room_between_them() {
        let pins: String = (0..6)
            .map(|k| {
                let (x, a) = if k < 3 { (-7.62, 0) } else { (7.62, 180) };
                let y = 2.54 * f64::from(k % 3);
                format!(
                    r#"(pin passive line (at {x} {y} {a}) (length 2.54) (name "") (number "{k}"))"#
                )
            })
            .collect();
        let chip = lib_symbol(
            &parse(&format!(
                r#"(symbol "U" (symbol "U_0_1" (rectangle (start -5.08 -2.54) (end 5.08 7.62))) (symbol "U_1_1" {pins}))"#
            ))
            .unwrap(),
        );
        let chip = |r: &str, first: usize| Want {
            lib: &chip,
            unit: 1,
            reference: r.into(),
            value: "chip".into(),
            nets: (first..first + 6).map(Some).collect(),
            at: None,
            turn: None,
            below: None,
            row: false,
        };
        let page = Rect::of((0, 0), (2_970_000, 2_100_000));
        let mut p = Placer::new(Vec::new(), vec![Net::default(); 9], page);
        p.arrange(&[&chip("U1", 0), &chip("U2", 3)]);
        let gap = gap(p.spots[0].bodies[0], p.spots[1].bodies[0]);
        assert!(gap >= CHIP_AIR * GRID, "{}", gap / GRID);
    }

    #[test]
    fn a_part_of_any_width_finds_a_place_in_a_row() {
        for half in 8..60 {
            let w = f64::from(half) * 0.635;
            let wide = lib_symbol(
                &parse(&format!(
                    r#"(symbol "W" (symbol "W_0_1" (rectangle (start -{w} -2.54) (end {w} 2.54)))
                    (symbol "W_1_1" (pin passive line (at 0 -5.08 90) (length 2.54) (name "") (number "1"))))"#
                ))
                .unwrap(),
            );
            let one = |net| Want {
                nets: vec![Some(net)],
                ..want(&wide, [0, 0])
            };
            let page = Rect::of((0, 0), (40 * GRID, 40_000 * GRID));
            let mut p = Placer::new(Vec::new(), vec![Net::default(); 3], page).block();
            assert_eq!(p.arrange(&[&one(0), &one(1), &one(2)]).len(), 3);
        }
    }

    #[test]
    fn captions_keep_clear_of_pins() {
        let r = resistor();
        let (pins, body) = shape_at(&r, 1, 1, (0, 0), Turn::default());
        let c = captions(body, &pins, "R1", "10k");
        assert!(c[0].at.0 > body.r && c[0].justify == 1);
        let (pins, body) = shape_at(
            &r,
            1,
            1,
            (0, 0),
            Turn {
                angle: 90,
                ..Default::default()
            },
        );
        let c = captions(body, &pins, "R1", "10k");
        assert!(c[0].at.1 < body.t && c[1].at.1 > body.b && c[0].justify == 0);
    }
}
