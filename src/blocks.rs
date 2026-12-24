//! Lays out a schematic as blocks: a chip with the parts that serve it, set apart from
//! the next. Nets between blocks are drawn as labels.

use std::collections::BTreeMap;

use crate::place::{Net, Placer, Want};
use crate::scene::{bounds, Rect, Turn, GRID};
use crate::schematic::Pt;

/// A part with this many pins is what a sheet is built around.
const CHIP: usize = 8;
/// On such a sheet, parts from this size on, such as connectors, get their own block.
const OWN: usize = 4;
/// Nets with more pins than this say little about what belongs together.
const WIDE: usize = 8;
/// Parts that do not connect to each other fill rows this wide. The first that fits is taken.
const ROWS: [i64; 3] = [72 * GRID, 54 * GRID, 40 * GRID];
const TITLE: i64 = 5 * GRID;
const BETWEEN: i64 = 5 * GRID;

pub struct Block {
    pub title: Option<String>,
    /// Numbers of the parts.
    pub parts: Vec<usize>,
}

/// What sorting does with a part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// Goes in a block.
    New,
    /// Goes in a named block it connects to, or else beside older parts, so in no block here.
    Tied,
    /// Has its place already.
    Placed,
}

/// Sorts parts into blocks: by the names given, or else around the chips. Parts without a
/// name join the named block they connect to, or else a last block. None when the sheet
/// reads better as one drawing.
pub fn sort(
    wants: &[Want],
    names: &[Option<&str>],
    kinds: &[Kind],
    nets: &[Net],
) -> Option<Vec<Block>> {
    let mut titles: Vec<&str> = Vec::new();
    let mut home: Vec<Option<usize>> = vec![None; wants.len()];
    for (i, name) in names
        .iter()
        .enumerate()
        .filter(|(i, _)| kinds[*i] == Kind::New)
    {
        let Some(name) = name else { continue };
        let known = titles.iter().position(|t| t == name);
        home[i] = Some(known.unwrap_or_else(|| {
            titles.push(name);
            titles.len() - 1
        }));
    }
    let named = names.iter().any(Option::is_some);
    if !named && !wants.iter().any(|w| w.nets.len() >= CHIP) {
        return None;
    }
    let mut pins: BTreeMap<usize, usize> = BTreeMap::new();
    for n in wants.iter().flat_map(|w| w.nets.iter().flatten()) {
        *pins.entry(*n).or_default() += 1;
    }
    let signals = |i: usize| -> Vec<usize> {
        let own = wants[i].nets.iter().flatten().copied();
        own.filter(|n| nets[*n].power.is_none() && pins[n] <= WIDE)
            .collect()
    };
    let mut count = titles.len();
    for (i, w) in wants.iter().enumerate() {
        if !named && w.nets.len() >= OWN {
            home[i] = Some(count);
            count += 1;
        }
    }
    loop {
        // The part with the closest tie to a block joins it. Small nets tie closer.
        let mut best: Option<(usize, usize, usize)> = None;
        for i in (0..wants.len()).filter(|&i| home[i].is_none() && kinds[i] != Kind::Placed) {
            for n in signals(i) {
                for j in (0..wants.len()).filter(|&j| wants[j].nets.contains(&Some(n))) {
                    if let Some(h) = home[j] {
                        let tie = (pins[&n], i, h);
                        best = Some(best.map_or(tie, |b| b.min(tie)));
                    }
                }
            }
        }
        if let Some((_, i, h)) = best {
            home[i] = Some(h);
            continue;
        }
        if named {
            break;
        }
        // What is left starts a block of its own.
        let free = |i: &usize| home[*i].is_none() && !signals(*i).is_empty();
        let Some(i) = (0..wants.len()).find(free) else {
            break;
        };
        home[i] = Some(count);
        count += 1;
    }
    let mut out: Vec<Block> = (0..=count)
        .map(|h| Block {
            title: titles.get(h).map(|t| t.to_string()),
            // The last one takes what is left, such as parts on supply nets only.
            parts: (0..wants.len())
                .filter(|&i| {
                    home[i] == Some(h) || h == count && home[i].is_none() && kinds[i] == Kind::New
                })
                .collect(),
        })
        .filter(|b| !b.parts.is_empty())
        .collect();
    if named {
        return Some(out);
    }
    out.sort_by_key(|b| {
        let pins: usize = b.parts.iter().map(|&i| wants[i].nets.len()).sum();
        (home[b.parts[0]].is_none(), std::cmp::Reverse(pins))
    });
    Some(out)
}

/// A block with its parts in place, somewhere.
struct Drawn {
    spots: Vec<(Pt, Turn)>,
    area: Rect,
}

fn draw(block: &Block, wants: &[Want], nets: &[Net], row: i64) -> Drawn {
    let sheet = Rect::of((0, 0), (row, 1000 * row));
    let mut placer = Placer::new(Vec::new(), nets.to_vec(), sheet).block();
    let own: Vec<&Want> = block.parts.iter().map(|&i| &wants[i]).collect();
    let spots = placer.arrange(&own);
    let mut area = placer.reach().unwrap_or(Rect::at((0, 0)));
    if let Some(t) = &block.title {
        area.t -= TITLE;
        area.r = area.r.max(area.l + t.chars().count() as i64 * GRID);
    }
    Drawn { spots, area }
}

pub struct Layout {
    /// In the order of the parts. None for a part in no block.
    pub spots: Vec<Option<(Pt, Turn)>>,
    pub titles: Vec<(Pt, String)>,
    /// Where the extra area begins.
    pub extra: Option<Pt>,
    pub fits: bool,
}

/// Sets the blocks out on the sheet, left to right and then down, clear of what is there.
/// Of `pages`, each a usable area and a part of it that is taken, the first that holds it all
/// is chosen. `extra` is the size of one more area to keep free. With `centred`, the whole
/// drawing goes to the middle as far as it can.
pub fn lay_out(
    blocks: &[Block],
    wants: &[Want],
    nets: &[Net],
    taken: &[Rect],
    pages: &[(Rect, Rect)],
    extra: Option<Pt>,
    centred: bool,
) -> (usize, Layout) {
    let sets: Vec<Vec<Drawn>> = ROWS
        .iter()
        .map(|&row| {
            let extra = extra.map(|size| Drawn {
                spots: Vec::new(),
                area: Rect::of((0, 0), size),
            });
            let all = blocks.iter().map(|b| draw(b, wants, nets, row));
            all.chain(extra).collect()
        })
        .collect();
    let mut last = None;
    'pages: for (k, (page, corner)) in pages.iter().enumerate() {
        let mut taken = taken.to_vec();
        taken.push(*corner);
        for drawn in &sets {
            let as_given: Vec<usize> = (0..drawn.len()).collect();
            let mut tall = as_given.clone();
            tall.sort_by_key(|&i| std::cmp::Reverse(drawn[i].area.height()));
            for order in [&as_given, &tall] {
                let (at, fits) = pack(drawn, order, &taken, *page);
                if fits || last.is_none() || k + 1 == pages.len() {
                    last = Some((k, drawn, at, fits));
                }
                if fits {
                    break 'pages;
                }
            }
        }
    }
    let Some((k, drawn, mut at, fits)) = last else {
        unreachable!("there is always a page and a way to draw a block")
    };
    let placed = || at.iter().zip(drawn).map(|(p, d)| d.area.shift(*p));
    if let (true, true, Some(all)) = (centred, fits, bounds(placed())) {
        let (page, corner) = pages[k];
        let step = 2 * GRID;
        let half = |free: i64| (free / 2).div_euclid(step).max(0) * step;
        let across = (half(page.r - all.r), 0);
        let down = (0, half(page.b - all.b));
        for by in [across, down] {
            let clear = |r: Rect| !r.shift(by).grow(BETWEEN).hits(corner);
            if at.iter().zip(drawn).all(|(p, d)| clear(d.area.shift(*p))) {
                for p in &mut at {
                    *p = (p.0 + by.0, p.1 + by.1);
                }
            }
        }
    }
    let mut spots = vec![None; wants.len()];
    let mut titles = Vec::new();
    for ((b, d), by) in blocks.iter().zip(drawn).zip(&at) {
        for (&i, (p, turn)) in b.parts.iter().zip(&d.spots) {
            spots[i] = Some(((p.0 + by.0, p.1 + by.1), *turn));
        }
        if let Some(t) = &b.title {
            titles.push(((d.area.l + by.0, d.area.t + by.1 + GRID), t.clone()));
        }
    }
    let layout = Layout {
        spots,
        titles,
        extra: extra.and(at.last().copied()),
        fits,
    };
    (k, layout)
}

/// Finds the first free place for each block. Those that do not fit go below the page.
fn pack(drawn: &[Drawn], order: &[usize], taken: &[Rect], page: Rect) -> (Vec<Pt>, bool) {
    let step = 2 * GRID;
    let mut taken = taken.to_vec();
    let mut at = vec![(0, 0); drawn.len()];
    let mut fits = true;
    for &i in order {
        let a = drawn[i].area;
        let snap = |v: i64| v.div_euclid(step) * step;
        let (left, top) = (snap(page.l - a.l + step - 1), snap(page.t - a.t + step - 1));
        let mut by = (left, top);
        loop {
            let r = a.shift(by);
            let room = r.grow(BETWEEN);
            let Some(hit) = taken.iter().find(|t| t.hits(room)) else {
                if r.r <= page.r || by.0 == left {
                    fits &= r.r <= page.r && r.b <= page.b;
                    break;
                }
                by = (left, by.1 + step);
                continue;
            };
            // Go on right behind what is in the way.
            by.0 = snap(hit.r + BETWEEN - a.l + 2 * step - 1).max(by.0 + step);
            if a.shift(by).r > page.r {
                by = (left, by.1 + step);
            }
        }
        at[i] = by;
        taken.push(a.shift(by));
    }
    (at, fits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::UP;
    use crate::schematic::{lib_symbol, LibSymbol};
    use crate::sexpr::parse;

    fn part(pins: usize) -> LibSymbol {
        let pins: String = (0..pins)
            .map(|k| {
                let y = 2.54 * k as f64;
                format!(
                    r#"(pin passive line (at 7.62 {y} 180) (length 2.54) (name "") (number "{k}"))"#
                )
            })
            .collect();
        let body = r#"(symbol "U_0_1" (rectangle (start -5.08 -2.54) (end 5.08 7.62)))"#;
        let text = format!(r#"(symbol "U" {body} (symbol "U_1_1" {pins}))"#);
        lib_symbol(&parse(&text).unwrap())
    }

    fn want<'a>(lib: &'a LibSymbol, reference: &str, nets: &[usize]) -> Want<'a> {
        Want {
            lib,
            unit: 1,
            reference: reference.into(),
            value: "x".into(),
            nets: nets.iter().copied().map(Some).collect(),
            at: None,
            turn: None,
            below: None,
            row: false,
        }
    }

    #[test]
    fn small_parts_join_the_chip_they_serve() {
        let (chip, conn, small) = (part(8), part(4), part(2));
        let mut nets = vec![Net::default(); 12];
        nets[0].power = Some(UP);
        let wants = [
            want(&small, "C1", &[0, 0]),
            want(&chip, "U1", &[0, 1, 2, 3, 4, 5, 6, 7]),
            want(&conn, "J1", &[0, 2, 3, 8]),
            want(&small, "R1", &[0, 1]),
            want(&small, "R2", &[0, 8]),
            want(&small, "R3", &[0, 9]),
            want(&small, "D1", &[9, 0]),
        ];
        let none = [None; 7];
        let found = sort(&wants, &none, &[Kind::New; 7], &nets).unwrap();
        let parts: Vec<_> = found.iter().map(|b| b.parts.clone()).collect();
        assert_eq!(parts, [vec![1, 3], vec![2, 4], vec![5, 6], vec![0]]);
        // Without a chip it stays one drawing, unless blocks are named.
        assert!(sort(&wants[2..], &none[2..], &[Kind::New; 5], &nets).is_none());
        // D1 has no name and joins R3 over net 9. R2 has its place, R1 is on its own.
        let names = [Some("B"), None, Some("A"), Some("B"), None];
        let mut kinds = [Kind::New, Kind::New, Kind::Placed, Kind::New, Kind::New];
        let named = sort(&wants[2..], &names, &kinds, &nets).unwrap();
        let parts: Vec<_> = named.iter().map(|b| b.parts.clone()).collect();
        assert_eq!(parts, [vec![0, 3, 4], vec![1]]);
        kinds[1] = Kind::Tied;
        assert_eq!(sort(&wants[2..], &names, &kinds, &nets).unwrap().len(), 1);
    }

    #[test]
    fn blocks_keep_apart_and_off_the_title_block() {
        let chip = part(8);
        let nets = vec![Net::default(); 8];
        let own = [0, 1, 2, 3, 4, 5, 6, 7];
        let wants: Vec<Want> = (0..6).map(|_| want(&chip, "U1", &own)).collect();
        let names: Vec<String> = (0..6).map(|i| format!("BLOCK {i}")).collect();
        let names: Vec<Option<&str>> = names.iter().map(|n| Some(n.as_str())).collect();
        let blocks = sort(&wants, &names, &[Kind::New; 6], &nets).unwrap();
        let small = Rect::of((0, 0), (60 * GRID, 40 * GRID));
        let page = Rect::of((0, 0), (160 * GRID, 100 * GRID));
        let corner = Rect::of((100 * GRID, 60 * GRID), (160 * GRID, 100 * GRID));
        let pages = [(small, Rect::at((0, 0))), (page, corner)];
        let extra = Some((20 * GRID, 8 * GRID));
        let (k, l) = lay_out(&blocks, &wants, &nets, &[], &pages, extra, true);
        assert!(k == 1 && l.fits && l.titles.len() == 6 && l.extra.is_some());
        let boxes: Vec<Rect> = l
            .spots
            .iter()
            .flatten()
            .map(|(at, turn)| crate::scene::shape_at(&chip, 1, 1, *at, *turn).1)
            .collect();
        for (i, a) in boxes.iter().enumerate() {
            assert!(!a.hits(corner) && page.contains(a.center()));
            assert!(boxes[..i].iter().all(|b| !a.grow(BETWEEN).hits(*b)));
        }
    }
}
