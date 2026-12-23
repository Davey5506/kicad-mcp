//! Compact results: rows under one list of column names instead of the same
//! keys on every row, and the filters the listing tools share.

use serde_json::{json, Map, Value};

use crate::board::BBox;

/// A length or angle to 0.1 µm, without a needless `.0`.
pub fn num(v: f64) -> Value {
    let v = (v * 10_000.0).round() / 10_000.0;
    if v.fract() == 0.0 && v.abs() < 1e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// Which rows a listing tool should return.
#[derive(Debug, Clone, Default)]
pub struct Select {
    /// Text to match, in any case. Empty matches everything.
    pub text: String,
    /// Part of the board, in mm.
    pub area: Option<BBox>,
    pub limit: usize,
}

impl Select {
    pub fn new(text: &str, area: Option<(f64, f64, f64, f64)>, limit: usize) -> Select {
        let mut bbox = None;
        if let Some((x1, y1, x2, y2)) = area {
            BBox::add(&mut bbox, x1, y1);
            BBox::add(&mut bbox, x2, y2);
        }
        Select {
            text: text.to_lowercase(),
            area: bbox,
            limit,
        }
    }

    pub fn matches<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        self.text.is_empty()
            || fields
                .into_iter()
                .any(|s| s.to_lowercase().contains(&self.text))
    }

    /// Whether any of the points is in the area. Without an area all rows pass.
    pub fn inside(&self, points: impl IntoIterator<Item = (f64, f64)>) -> bool {
        self.area
            .is_none_or(|a| points.into_iter().any(|(x, y)| a.contains(x, y)))
    }
}

/// Columns that stay in the rows even when all values agree: a position is read
/// as a pair, and a net is what most callers look for.
const ALWAYS: [&str; 3] = ["x_mm", "y_mm", "net"];

/// Builds `{total, shown, columns, rows}` from the first `limit` rows. A column
/// that is empty in every shown row is left out, and one with the same value in
/// all of them moves to `every_row`.
pub fn table(columns: &[&str], rows: Vec<Vec<Value>>, limit: usize) -> Value {
    let total = rows.len();
    let rows = &rows[..total.min(limit)];
    let mut every = Map::new();
    let mut keep = Vec::new();
    for (i, name) in columns.iter().enumerate() {
        let same = rows.windows(2).all(|w| w[0][i] == w[1][i]);
        match rows.first() {
            Some(r) if same && r[i].is_null() => {}
            // The first column names the row, so it always stays.
            Some(r) if same && rows.len() > 1 && i > 0 && !ALWAYS.contains(name) => {
                every.insert(name.to_string(), r[i].clone());
            }
            _ => keep.push(i),
        }
    }
    let mut out = json!({ "total": total, "shown": rows.len() });
    if rows.is_empty() {
        return out;
    }
    if !every.is_empty() {
        out["every_row"] = Value::Object(every);
    }
    out["columns"] = keep.iter().map(|&i| columns[i]).collect();
    out["rows"] = rows
        .iter()
        .map(|r| keep.iter().map(|&i| r[i].clone()).collect::<Value>())
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_values_are_given_once_and_empty_columns_dropped() {
        let row = |r: &str, x: f64| vec![json!(r), json!("F.Cu"), Value::Null, num(x)];
        let t = table(
            &["ref", "layer", "dnp", "x_mm"],
            vec![row("R1", 1.0), row("R2", 2.54321), row("R3", 3.0)],
            2,
        );
        assert_eq!(
            t,
            json!({
                "total": 3, "shown": 2, "every_row": { "layer": "F.Cu" },
                "columns": ["ref", "x_mm"], "rows": [["R1", 1], ["R2", 2.5432]],
            })
        );
        assert_eq!(table(&["a"], vec![], 5), json!({ "total": 0, "shown": 0 }));
        let pad = |r: &str, y: f64| vec![json!(r), num(5.0), num(y)];
        let line = table(
            &["ref", "x_mm", "y_mm"],
            vec![pad("A", 1.0), pad("B", 2.0)],
            5,
        );
        assert_eq!(line["rows"], json!([["A", 5, 1], ["B", 5, 2]]));
        let one = table(&["ref", "layer", "dnp", "x_mm"], vec![row("R1", 1.0)], 5);
        assert_eq!(one["columns"], json!(["ref", "layer", "x_mm"]));
    }

    #[test]
    fn area_corners_can_come_in_any_order() {
        let s = Select::new("Gnd", Some((10.0, 20.0, 0.0, 5.0)), 1);
        assert!(s.inside([(50.0, 50.0), (5.0, 6.0)]));
        assert!(!s.inside([(5.0, 4.0)]) && !s.inside([]));
        assert!(s.matches(["x", "/AGND"]) && !s.matches(["VCC"]));
        assert!(Select::new("", None, 1).inside([]));
    }
}
