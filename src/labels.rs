//! Moves the reference texts of parts, on request or to where they touch nothing.

use serde_json::{json, Value};

use crate::board::{BBox, Board, Footprint, Label};
use crate::edit::{f, nm, s, Plan};
use crate::shape::{Point, Shape};
use crate::table::num;

/// Room kept to pads, other silkscreen and the board's edge.
const GAP_MM: f64 = 0.15;
/// How far from its part a label may go, and the steps tried.
const FAR_MM: f64 = 6.0;
const STEP_MM: f64 = 0.25;

/// Distance between a label's area and a shape, below zero where they overlap.
fn apart(area: &Shape, other: &Shape) -> f64 {
    let p = &area.points;
    if let Some(q) = other.points.first() {
        if area.distance(*q, *q) <= 0.0 {
            return -1.0;
        }
    }
    let sides = (0..p.len()).map(|i| other.distance(p[i], p[(i + 1) % p.len()]));
    match sides.fold(f64::MAX, f64::min) {
        d if d <= 0.0 => -1.0,
        d => d,
    }
}

/// What a label must stay clear of, with names for messages.
struct Obstacles {
    shapes: Vec<(Shape, Point, f64, String)>,
    outline: Option<BBox>,
}

impl Obstacles {
    /// Everything on one side of the board but the labels of `moving` parts.
    fn new(board: &Board, silk: &str, moving: &[usize]) -> Obstacles {
        let mask = silk.replace("SilkS", "Mask");
        let mut shapes = Vec::new();
        let mut add = |shape: &Shape, what: String| {
            // The circle around a shape rules most of them out quickly.
            let Some(c) = shape.points.first().copied() else {
                return;
            };
            let r = shape.points.iter().map(|p| (p.0 - c.0).hypot(p.1 - c.1));
            shapes.push((shape.clone(), c, r.fold(0.0, f64::max) + shape.grow, what));
        };
        for (i, fp) in board.footprints.iter().enumerate() {
            for pad in &fp.pads {
                if pad.layers.iter().any(|l| *l == mask || l == "*.Mask") {
                    let what = format!("pad {}.{}", fp.reference, pad.number);
                    pad.copper.iter().for_each(|c| add(c, what.clone()));
                }
            }
            for item in fp.silk.iter().filter(|i| i.layer == silk) {
                add(&item.shape, format!("the outline of {}", fp.reference));
            }
            if let Some(l) = fp
                .label
                .as_ref()
                .filter(|l| l.layer == silk && !moving.contains(&i))
            {
                add(&l.area(), format!("the label of {}", fp.reference));
            }
        }
        for item in board.silk.iter().filter(|i| i.layer == silk) {
            add(&item.shape, "other silkscreen".into());
        }
        Obstacles {
            shapes,
            outline: board.outline,
        }
    }

    /// What a label is closer to than `gap`.
    fn hit(&self, label: &Label, gap: f64) -> Option<&str> {
        let area = label.area();
        let half = (area.points[0].0 - label.at.0).hypot(area.points[0].1 - label.at.1);
        let inside = |b: &BBox| {
            let mut p = area.points.iter();
            p.all(|p| {
                p.0 >= b.min_x + gap
                    && p.0 <= b.max_x - gap
                    && p.1 >= b.min_y + gap
                    && p.1 <= b.max_y - gap
            })
        };
        if self.outline.as_ref().is_some_and(|b| !inside(b)) {
            return Some("the board's edge");
        }
        let near = |(shape, c, r, _): &&(Shape, Point, f64, String)| {
            (c.0 - label.at.0).hypot(c.1 - label.at.1) < r + half + gap && apart(&area, shape) < gap
        };
        self.shapes.iter().find(near).map(|o| o.3.as_str())
    }
}

fn box_shape(b: &BBox) -> Shape {
    Shape {
        points: vec![
            (b.min_x, b.min_y),
            (b.max_x, b.min_y),
            (b.max_x, b.max_y),
            (b.min_x, b.max_y),
        ],
        closed: true,
        filled: true,
        grow: 0.0,
    }
}

/// The part's own area, or its position if it has none.
fn body(fp: &Footprint) -> Shape {
    let at = BBox {
        min_x: fp.x,
        min_y: fp.y,
        max_x: fp.x,
        max_y: fp.y,
    };
    box_shape(&fp.body.unwrap_or(at))
}

/// The nearest clear place for a label that is not under a part.
fn search(board: &Board, i: usize, label: &Label, obstacles: &Obstacles) -> Option<Label> {
    let fp = &board.footprints[i];
    let own = body(fp);
    let others: Vec<Shape> = board
        .footprints
        .iter()
        .enumerate()
        .filter(|(j, o)| *j != i && o.layer == fp.layer && o.body.is_some())
        .map(|(_, o)| body(o))
        .collect();
    let size = |a: f64, b: f64| (a - b).abs() / 2.0 + FAR_MM;
    let (p, q) = (own.points[0], own.points[2]);
    let c = ((p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0);
    let (nx, ny) = (
        (size(p.0, q.0) / STEP_MM) as i64,
        (size(p.1, q.1) / STEP_MM) as i64,
    );
    let mut places = Vec::new();
    for angle in [0.0, 90.0] {
        for ix in -nx..=nx {
            for iy in -ny..=ny {
                let round = |v: f64| (v * 100.0).round() / 100.0;
                let at = (
                    round(c.0 + ix as f64 * STEP_MM),
                    round(c.1 + iy as f64 * STEP_MM),
                );
                let l = Label {
                    at,
                    angle,
                    ..label.clone()
                };
                let d = apart(&l.area(), &own);
                if d < 0.0 || d > FAR_MM {
                    continue;
                }
                // Centred beside the part and level reads best.
                let off = (at.0 - c.0).abs().min((at.1 - c.1).abs());
                places.push((d + 0.3 * off + angle / 300.0, d, l));
            }
        }
    }
    places.sort_by(|a, b| a.0.total_cmp(&b.0));
    let clear = |(_, d, l): &&(f64, f64, Label)| {
        let area = l.area();
        // Closer to another part, it would be read as that part's label.
        others.iter().all(|o| apart(&area, o) >= d.max(0.0)) && obstacles.hit(l, GAP_MM).is_none()
    };
    places.iter().find(clear).map(|p| p.2.clone())
}

/// `labels`: which to move, and where if given. Without it, every label that touches something.
pub fn plan(board: &Board, request: &Value) -> Plan {
    let mut plan = Plan::default();
    let mut wanted: Vec<(usize, Value)> = Vec::new();
    let asked = request["labels"].as_array().filter(|l| !l.is_empty());
    if let Some(list) = asked {
        for l in list {
            let name = s(l, "reference").unwrap_or("");
            let mut same =
                (0..board.footprints.len()).filter(|i| board.footprints[*i].reference == name);
            match (same.next(), same.next()) {
                (Some(i), None) if board.footprints[i].label.is_none() => plan.errors.push(
                    format!("{name} has no reference text shown on the silkscreen."),
                ),
                (Some(i), None) if wanted.iter().any(|w| w.0 == i) => {
                    plan.errors.push(format!("{name} is in the list twice."))
                }
                (Some(i), None) => wanted.push((i, l.clone())),
                (None, _) => plan
                    .errors
                    .push(format!("There is no part {name:?} on the board.")),
                _ => plan
                    .errors
                    .push(format!("More than one part is called {name}.")),
            }
            if f(l, "x_mm").is_some() != f(l, "y_mm").is_some() {
                plan.errors
                    .push(format!("Give both x_mm and y_mm for {name}, or neither."));
            }
            if f(l, "size_mm").is_some_and(|v| !(0.2..=10.0).contains(&v)) {
                plan.errors
                    .push(format!("The letter size for {name} must be 0.2 to 10 mm."));
            }
        }
    } else {
        for (i, fp) in board.footprints.iter().enumerate() {
            let Some(l) = &fp.label else { continue };
            if !fp.locked && Obstacles::new(board, &l.layer, &[i]).hit(l, 0.0).is_some() {
                wanted.push((i, json!({})));
            }
        }
    }
    if !plan.errors.is_empty() {
        return plan;
    }
    let mut placed = board.clone();
    let mut moving: Vec<usize> = wanted.iter().map(|w| w.0).collect();
    // Given places first, so that the search keeps clear of them.
    wanted.sort_by_key(|(_, l)| f(l, "x_mm").is_none());
    for (i, l) in &wanted {
        let fp = &board.footprints[*i];
        let name = &fp.reference;
        let Some(old) = &fp.label else { continue };
        let mut new = old.clone();
        if let Some(size) = f(l, "size_mm") {
            new.size = (size, size);
            new.thickness = (size * 0.15).max(0.1);
        }
        let obstacles = Obstacles::new(&placed, &old.layer, &moving);
        let turn = f(l, "rotation_deg");
        if let (Some(x), Some(y)) = (f(l, "x_mm"), f(l, "y_mm")) {
            new.at = (x, y);
            new.angle = turn.unwrap_or(old.angle);
            if let Some(what) = obstacles.hit(&new, 0.0) {
                plan.warnings
                    .push(format!("The label of {name} touches {what} there."));
            }
        } else if let Some(found) = search(&placed, *i, &new, &obstacles) {
            new = found;
        } else {
            plan.warnings.push(format!(
                "There is no clear place near {name} for its label. Try a smaller size_mm, or give a place."
            ));
            moving.retain(|m| m != i);
            continue;
        }
        placed.footprints[*i].label = Some(new.clone());
        moving.retain(|m| m != i);
        if new == *old {
            continue;
        }
        let mut op = json!({
            "op": "label", "uuid": fp.uuid, "reference": name,
            "x_nm": nm(new.at.0), "y_nm": nm(new.at.1), "rotation_deg": new.angle,
        });
        if new.size != old.size {
            op["size_nm"] = json!(nm(new.size.0));
            op["thickness_nm"] = json!(nm(new.thickness));
        }
        plan.ops.push(op);
    }
    plan.summary = match plan.ops.len() {
        0 if asked.is_none() && plan.warnings.is_empty() => {
            plan.warnings
                .push("No label touches a pad, other silkscreen or the edge.".into());
            "Move no labels".into()
        }
        1 => "Move 1 label".into(),
        n => format!("Move {n} labels"),
    };
    plan
}

/// Such as "label of R7 to 12, 5 at 90 deg".
pub fn preview(op: &Value) -> String {
    let mm = |v: &Value| num(v.as_f64().unwrap_or_default() / 1e6);
    let size = match op["size_nm"].is_null() {
        true => String::new(),
        false => format!(", letters {} mm", mm(&op["size_nm"])),
    };
    format!(
        "label of {} to {}, {} at {} deg{size}",
        s(op, "reference").unwrap_or("?"),
        mm(&op["x_nm"]),
        mm(&op["y_nm"]),
        num(f(op, "rotation_deg").unwrap_or_default()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::parse_board;

    fn part(name: &str, x: f64, label: &str) -> String {
        format!(
            r#"(footprint "R" (layer "F.Cu") (uuid "u-{name}") (at {x} 10 180)
              (property "Reference" "{name}" (at {label} 180) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
              (fp_line (start -0.3 -0.5) (end 0.3 -0.5) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
              (fp_rect (start -1.5 -0.7) (end 1.5 0.7) (stroke (width 0.05) (type solid)) (layer "F.CrtYd"))
              (pad "1" smd rect (at -0.8 0 180) (size 0.8 0.9) (layers "F.Cu" "F.Mask") (net "A"))
              (pad "2" smd rect (at 0.8 0 180) (size 0.8 0.9) (layers "F.Cu" "F.Mask") (net "B")))"#
        )
    }

    fn board(parts: &[String]) -> Board {
        let text = format!(
            r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
              (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts")) {})"#,
            parts.join("\n")
        );
        parse_board(&text).unwrap()
    }

    #[test]
    fn finds_and_moves_labels_that_touch_something() {
        // R1's label lies on R2, whose own label is clear.
        let b = board(&[part("R1", 10.0, "-4 0"), part("R2", 14.0, "0 1.5")]);
        let p = plan(&b, &json!({}));
        assert!(p.errors.is_empty() && p.ops.len() == 1, "{p:?}");
        assert_eq!(p.ops[0]["reference"], "R1");
        let at = (
            p.ops[0]["x_nm"].as_f64().unwrap() / 1e6,
            p.ops[0]["y_nm"].as_f64().unwrap() / 1e6,
        );
        assert!((at.0 - 10.0).hypot(at.1 - 10.0) < 3.0, "{at:?}");
        let clean = board(&[part("R1", 10.0, "0 1.5"), part("R2", 14.0, "0 1.5")]);
        assert!(plan(&clean, &json!({})).ops.is_empty());
    }

    #[test]
    fn a_given_place_is_used_and_checked() {
        let b = board(&[part("R1", 10.0, "0 1.5"), part("R2", 14.0, "0 1.5")]);
        let at = |x: f64, y: f64| {
            plan(
                &b,
                &json!({"labels": [{"reference": "R1", "x_mm": x, "y_mm": y, "rotation_deg": 90, "size_mm": 0.8}]}),
            )
        };
        let good = at(10.0, 14.0);
        assert!(good.warnings.is_empty(), "{good:?}");
        assert_eq!(good.ops[0]["size_nm"], 800_000);
        assert_eq!(
            preview(&good.ops[0]),
            "label of R1 to 10, 14 at 90 deg, letters 0.8 mm"
        );
        assert!(at(14.0, 10.0).warnings[0].contains("touches pad R2"));
        assert!(at(10.0, 0.5).warnings[0].contains("edge"));
        for bad in [
            json!([{"reference": "X"}]),
            json!([{"reference": "R1", "x_mm": 1}]),
        ] {
            assert_eq!(plan(&b, &json!({"labels": bad})).errors.len(), 1);
        }
    }

    #[test]
    fn a_label_stays_nearest_to_its_own_part() {
        let parts: Vec<_> = (0..4)
            .map(|i| part(&format!("R{i}"), 6.0 + 3.2 * i as f64, "0 0"))
            .collect();
        let b = board(&parts);
        let p = plan(&b, &json!({}));
        assert_eq!(p.ops.len(), 4, "{p:?}");
        let mut after = b.clone();
        for (fp, op) in after.footprints.iter_mut().zip(&p.ops) {
            let l = fp.label.as_mut().unwrap();
            l.at = (
                op["x_nm"].as_f64().unwrap() / 1e6,
                op["y_nm"].as_f64().unwrap() / 1e6,
            );
            l.angle = op["rotation_deg"].as_f64().unwrap();
        }
        assert!(plan(&after, &json!({})).ops.is_empty());
    }
}
