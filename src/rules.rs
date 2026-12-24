//! The design rules of a project: the minimums and net classes in its saved
//! `.kicad_pro` file and the custom rules in `.kicad_dru`. KiCad 9 and 10 do
//! not send them over IPC, except the net class that applies to a net.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::edit::f;
use crate::sexpr::{self, Node};
use crate::table::{num, table, Select};

/// KiCad's own copper to edge clearance and outline width for a new project, in mm.
const EDGE_CLEARANCE_MM: f64 = 0.5;
const EDGE_WIDTH_MM: f64 = 0.05;

/// KiCad's own minimums for a new project, in mm.
const DEFAULTS: [(&str, f64); 3] = [
    ("min_through_hole_diameter", 0.3),
    ("min_hole_to_hole", 0.25),
    ("min_via_annular_width", 0.1),
];

/// Net class columns, with their names in the project file and in the live answer.
const CLASS: [(&str, &str, &str); 6] = [
    ("clearance_mm", "clearance", "clearance_nm"),
    ("track_width_mm", "track_width", "track_width_nm"),
    ("via_diameter_mm", "via_diameter", "via_diameter_nm"),
    ("via_drill_mm", "via_drill", "via_drill_nm"),
    (
        "diff_pair_width_mm",
        "diff_pair_width",
        "diff_pair_width_nm",
    ),
    ("diff_pair_gap_mm", "diff_pair_gap", "diff_pair_gap_nm"),
];

#[derive(Debug, Default)]
pub struct Rules {
    settings: Value,
    nets: Value,
    /// Name, layer, constraints and condition of each custom rule.
    custom: Vec<[Option<String>; 4]>,
    /// What could not be read.
    pub problems: Vec<String>,
}

impl Rules {
    /// Reads the rules beside `project`. What cannot be read is named in the result.
    pub fn load(project: Option<&Path>) -> Rules {
        let mut r = Rules::default();
        let Some(path) = project else {
            r.problems
                .push("The project file was not found, so its rules are not known.".into());
            return r;
        };
        match std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
        {
            Ok(v) => {
                r.settings = v["board"]["design_settings"].clone();
                r.nets = v["net_settings"].clone();
            }
            Err(e) => r
                .problems
                .push(format!("Could not read {}: {e}", path.display())),
        }
        let dru = path.with_extension("kicad_dru");
        if dru.is_file() {
            match std::fs::read_to_string(&dru)
                .map_err(|e| e.to_string())
                .and_then(|t| custom(&t))
            {
                Ok(c) => r.custom = c,
                Err(e) => r
                    .problems
                    .push(format!("Could not read {}: {e}", dru.display())),
            }
        }
        r
    }

    /// How far copper must stay from the board edge, in mm.
    pub fn edge_clearance(&self) -> f64 {
        f(&self.settings["rules"], "min_copper_edge_clearance").unwrap_or(EDGE_CLEARANCE_MM)
    }

    /// One of the board's minimums, by its name in the project file. KiCad uses its
    /// default for one that is not set. None when it is zero.
    pub fn minimum(&self, name: &str) -> Option<f64> {
        f(&self.settings["rules"], name)
            .or_else(|| DEFAULTS.iter().find(|d| d.0 == name).map(|d| d.1))
            .filter(|v| *v > 0.0)
    }

    /// Whether a custom rule sets one of these constraints.
    pub fn has_custom(&self, constraints: &[&str]) -> bool {
        self.custom.iter().any(|r| {
            r[2].iter()
                .flat_map(|c| c.split("; "))
                .any(|c| constraints.contains(&c.split(' ').next().unwrap_or("")))
        })
    }

    /// The line width for the board outline, in mm.
    pub fn edge_width(&self) -> f64 {
        f(&self.settings["defaults"], "board_outline_line_width")
            .filter(|w| *w > 0.0)
            .unwrap_or(EDGE_WIDTH_MM)
    }

    /// `asked` are the nets to look up and `live` what KiCad says about them.
    pub fn view(&self, asked: &[String], live: Option<&Value>, select: &Select) -> Value {
        let mut notes: Vec<String> = Vec::new();
        let mut minimums = Map::new();
        for (key, v) in self.settings["rules"].as_object().into_iter().flatten() {
            let Some(name) = key.strip_prefix("min_") else {
                continue;
            };
            match v.as_f64() {
                Some(v) if v > 0.0 && name == "resolved_spokes" => {
                    minimums.insert(name.into(), num(v));
                }
                Some(v) if v > 0.0 => {
                    minimums.insert(format!("{name}_mm"), num(v));
                }
                _ => {}
            }
        }
        if minimums.is_empty() && self.problems.is_empty() {
            notes.push(
                "The project file holds no board minimums yet. Open and save Board Setup in KiCad to write them."
                    .into(),
            );
        }

        let mut columns = vec!["class"];
        columns.extend(CLASS.iter().map(|c| c.0));
        let classes = self.nets["classes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| select.matches([c["name"].as_str().unwrap_or("")]))
            .map(|c| {
                let mut row = vec![c["name"].clone()];
                row.extend(CLASS.iter().map(|k| f(c, k.1).map_or(Value::Null, num)));
                row
            })
            .collect::<Vec<_>>();
        if classes.iter().any(|r| r[1..].iter().any(Value::is_null)) {
            notes.push("A class without a value takes it from the next class of the net, at last from Default.".into());
        }

        let mut out = json!({
            "minimums": minimums,
            "net_classes": table(&columns, classes, select.limit),
            "class_assignments": table(&["net_or_pattern", "class"], self.assignments(select), select.limit),
            "custom_rules": table(
                &["rule", "layer", "constraints", "condition"],
                self.custom
                    .iter()
                    .filter(|c| select.matches(c.iter().flatten().map(String::as_str)))
                    .map(|c| c.iter().map(|v| json!(v)).collect())
                    .collect(),
                select.limit,
            ),
            "ignored_checks": self.settings["rule_severities"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| *v == "ignore")
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
        });
        if !asked.is_empty() {
            let mut columns = vec!["net", "class"];
            columns.extend(CLASS.iter().map(|c| c.0));
            let mut rows = Vec::new();
            let mut unknown = Vec::new();
            for net in asked {
                match live.and_then(|l| l.get(net)) {
                    Some(c) => {
                        let mut row = vec![json!(net), c["class"].clone()];
                        row.extend(
                            CLASS
                                .iter()
                                .map(|k| f(c, k.2).map_or(Value::Null, |v| num(v / 1e6))),
                        );
                        rows.push(row);
                    }
                    None => unknown.push(net.as_str()),
                }
            }
            if live.is_none() {
                notes.push("KiCad did not answer which class each net has.".into());
            } else if !unknown.is_empty() {
                notes.push(format!(
                    "Not on the board: {}.",
                    crate::views::names(&unknown)
                ));
            }
            out["nets"] = table(&columns, rows, select.limit);
        }
        notes.push("Read from the saved project. Changes in Board Setup count only after the user saves in KiCad.".into());
        notes.extend(self.problems.iter().cloned());
        out["notes"] = json!(notes);
        out
    }

    /// Which nets get which class, by name and by pattern.
    fn assignments(&self, select: &Select) -> Vec<Vec<Value>> {
        let mut rows = Vec::new();
        for (net, classes) in self.nets["netclass_assignments"]
            .as_object()
            .into_iter()
            .flatten()
        {
            let names: Vec<&str> = match classes {
                Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                other => other.as_str().into_iter().collect(),
            };
            rows.push((net.as_str(), names.join(", ")));
        }
        for p in self.nets["netclass_patterns"]
            .as_array()
            .into_iter()
            .flatten()
        {
            rows.push((
                p["pattern"].as_str().unwrap_or(""),
                p["netclass"].as_str().unwrap_or("").to_string(),
            ));
        }
        rows.into_iter()
            .filter(|(net, class)| select.matches([*net, class.as_str()]))
            .map(|(net, class)| vec![json!(net), json!(class)])
            .collect()
    }
}

fn custom(text: &str) -> Result<Vec<[Option<String>; 4]>, String> {
    // The file is a row of expressions with # comment lines.
    let body: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect();
    let root =
        sexpr::parse(&format!("(rules {}\n)", body.join("\n"))).map_err(|e| format!("{e:?}"))?;
    let words = |n: &Node| -> String {
        n.as_list()
            .iter()
            .skip(1)
            .map(|part| match part.as_atom() {
                Some(a) => a.to_string(),
                None => part
                    .as_list()
                    .iter()
                    .filter_map(Node::as_atom)
                    .collect::<Vec<_>>()
                    .join(" "),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    Ok(root
        .children("rule")
        .map(|r| {
            let constraints: Vec<String> = r.children("constraint").map(words).collect();
            [
                r.arg(0).map(str::to_string),
                r.value("layer").map(str::to_string),
                Some(constraints.join("; ")),
                r.value("condition").map(str::to_string),
            ]
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules {
            settings: json!({
                "rules": {"min_clearance": 0.0, "min_track_width": 0.2, "min_resolved_spokes": 2, "max_error": 0.005,
                          "min_copper_edge_clearance": 0.3},
                "rule_severities": {"clearance": "error", "missing_courtyard": "ignore"},
            }),
            nets: json!({
                "classes": [
                    {"name": "Default", "clearance": 0.2, "track_width": 0.25, "via_diameter": 0.6, "via_drill": 0.3},
                    {"name": "Power", "track_width": 0.5},
                ],
                "netclass_assignments": {"/VIN": ["Power"], "/OLD": "Power"},
                "netclass_patterns": [{"netclass": "Power", "pattern": "+*"}],
            }),
            ..Default::default()
        }
    }

    #[test]
    fn shows_minimums_classes_and_assignments() {
        let r = rules();
        let v = r.view(&[], None, &Select::new("", None, 50));
        assert_eq!(
            v["minimums"],
            json!({"track_width_mm": 0.2, "resolved_spokes": 2, "copper_edge_clearance_mm": 0.3})
        );
        assert_eq!(
            v["net_classes"]["rows"][1],
            json!(["Power", null, 0.5, null, null])
        );
        assert_eq!(v["class_assignments"]["total"], 3);
        assert_eq!(v["ignored_checks"], json!(["missing_courtyard"]));
        assert!(v.get("nets").is_none());
        assert_eq!(r.edge_clearance(), 0.3);
        assert_eq!(r.edge_width(), EDGE_WIDTH_MM);
        let some = r.view(&[], None, &Select::new("vin", None, 50));
        assert_eq!(some["class_assignments"]["total"], 1);
    }

    #[test]
    fn nets_use_what_kicad_says() {
        let live = json!({"GND": {"class": "Power,Default", "clearance_nm": 200_000, "track_width_nm": 500_000}});
        let asked = ["GND".to_string(), "NOPE".to_string()];
        let v = rules().view(&asked, Some(&live), &Select::new("", None, 50));
        assert_eq!(
            v["nets"]["rows"],
            json!([["GND", "Power,Default", 0.2, 0.5]])
        );
        assert!(v["notes"][1].as_str().unwrap().contains("NOPE"));
    }

    #[test]
    fn reads_custom_rules() {
        let c = custom(
            "(version 1)\n# (rule \"off\")\n(rule \"pair\" (layer outer)\n (constraint track_width (min 0.1mm) (max 1mm) )\n \
             (constraint disallow via)\n (condition \"A.NetClass == 'x y'\"))",
        )
        .unwrap();
        assert_eq!(c.len(), 1);
        let edge = "(rule e (constraint edge_clearance (min 1mm)))";
        for (text, found) in [(edge, true), ("(rule e (constraint disallow via))", false)] {
            let r = Rules {
                custom: custom(text).unwrap(),
                ..Default::default()
            };
            assert_eq!(r.has_custom(&["edge_clearance"]), found);
        }
        let row: Vec<&str> = c[0].iter().map(|v| v.as_deref().unwrap()).collect();
        assert_eq!(
            row,
            [
                "pair",
                "outer",
                "track_width min 0.1mm max 1mm; disallow via",
                "A.NetClass == 'x y'"
            ]
        );
        assert!(custom("(rule \"x\"").is_err());
    }

    #[test]
    fn missing_files_are_named() {
        let r = Rules::load(Some(Path::new("no-such.kicad_pro")));
        let notes = r.view(&[], None, &Select::new("", None, 5))["notes"].to_string();
        assert!(notes.contains("no-such"), "{notes}");
        assert!(!Rules::load(None).problems.is_empty());
    }
}
