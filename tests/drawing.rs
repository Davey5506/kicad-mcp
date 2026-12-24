//! Draws schematics in a scratch project with the small libraries in
//! `fixtures/drawing`, then reads the files back and compares the nets.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use kicad_core::{netlist, project::Inputs, schtools::Context, symlib::Machine};
use serde_json::{json, Value};

struct Bench {
    dir: PathBuf,
    ctx: Context,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

type Nets = BTreeMap<String, BTreeSet<String>>;

impl Bench {
    fn new(name: &str) -> Bench {
        let dir = std::env::temp_dir().join(format!("kicad-drawing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let context = |path: Option<String>| Context {
            machine: Machine {
                os: std::env::consts::OS.into(),
                env: HashMap::new(),
                cli: None,
                version: Some((10, 0)),
            },
            inputs: Inputs {
                project_path: path,
                ..Default::default()
            },
        };
        let made = context(None)
            .create(Some("t"), dir.to_str(), None, "A4")
            .unwrap();
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/drawing");
        for f in ["parts.kicad_sym", "power.kicad_sym", "sym-lib-table"] {
            std::fs::copy(fixtures.join(f), dir.join("t").join(f)).unwrap();
        }
        let ctx = context(made["project"].as_str().map(String::from));
        Bench { dir, ctx }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join("t").join(name)
    }

    fn edit(&self, request: Value) -> Result<Value, String> {
        self.ctx.edit(&request, false, false)
    }

    fn nets(&self) -> Nets {
        let n = netlist::build(&netlist::load(&self.file("t.kicad_sch")).unwrap());
        assert_eq!(n.issues, Vec::<String>::new());
        n.nets
            .iter()
            .map(|x| {
                let pins = x.nodes.iter().map(|p| format!("{}.{}", p.reference, p.pin));
                (x.name.clone(), pins.collect())
            })
            .collect()
    }

    fn supply(&self) {
        self.edit(json!({
            "add": [
                {"lib_id": "parts:Reg", "reference": "U1"},
                {"lib_id": "parts:C", "reference": "C1", "value": "1u"},
                {"lib_id": "parts:C", "reference": "C2", "value": "1u"},
                {"lib_id": "parts:R", "reference": "R1", "value": "10k"}
            ],
            "connect": [
                {"net": "VIN", "pins": ["U1.VIN", "C1.1", "R1.1"]},
                {"pins": ["U1.EN", "R1.2"]},
                {"net": "+3V3", "pins": ["U1.VOUT", "C2.1"]},
                {"net": "GND", "pins": ["U1.GND", "C1.2", "C2.2"], "power_flag": true}
            ]
        }))
        .unwrap();
    }
}

fn set(pins: &[&str]) -> BTreeSet<String> {
    pins.iter().map(|s| s.to_string()).collect()
}

fn groups(n: &Nets) -> BTreeSet<BTreeSet<String>> {
    n.values().cloned().collect()
}

#[test]
fn draws_a_circuit_as_asked() {
    let b = Bench::new("draw");
    b.supply();
    let n = b.nets();
    assert_eq!(n["/VIN"], set(&["U1.1", "C1.1", "R1.1"]));
    assert_eq!(n["+3V3"], set(&["U1.3", "C2.1"]));
    assert_eq!(n["GND"], set(&["U1.2", "C1.2", "C2.2"]));
    assert!(groups(&n).contains(&set(&["U1.4", "R1.2"])));
    assert_eq!(n.len(), 4);
}

#[test]
fn blocks_have_titles_and_are_joined_by_labels() {
    let b = Bench::new("blocks");
    b.edit(json!({
        "add": [
            {"lib_id": "parts:R", "reference": "R1", "block": "INPUT"},
            {"lib_id": "parts:R", "reference": "R2", "block": "INPUT"},
            {"lib_id": "parts:C", "reference": "C1", "block": "OUTPUT"}
        ],
        "connect": [
            {"net": "MID", "pins": ["R1.2", "R2.1", "C1.1"]},
            {"net": "END", "pins": ["R2.2", "C1.2"]}
        ]
    }))
    .unwrap();
    let n = b.nets();
    assert_eq!(n["/MID"], set(&["R1.2", "R2.1", "C1.1"]));
    assert_eq!(n["/END"], set(&["R2.2", "C1.2"]));
    let text = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    assert!(text.contains("(text \"INPUT\"") && text.contains("(text \"OUTPUT\""));
    // Each net has a label in both blocks.
    for net in ["MID", "END"] {
        let label = format!("(label \"{net}\"");
        assert_eq!(text.matches(&label).count(), 2, "{text}");
    }
    // A later part joins the block that is there, and a position does not undo the others.
    b.edit(json!({
        "add": [
            {"lib_id": "parts:C", "reference": "C2", "block": "INPUT"},
            {"lib_id": "parts:R", "reference": "R3", "block": "FILTER"},
            {"lib_id": "parts:R", "reference": "R4", "block": "FILTER", "x_mm": 50.8, "y_mm": 50.8}
        ],
        "connect": [
            {"net": "MID", "pins": ["C2.1", "R3.1"]},
            {"pins": ["R3.2", "R4.1"], "style": "wire"}
        ]
    }))
    .unwrap();
    let text = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    assert_eq!(text.matches("(text \"INPUT\"").count(), 1);
    assert_eq!(text.matches("(text \"FILTER\"").count(), 1);
    assert_eq!(
        b.nets()["/MID"],
        set(&["R1.2", "R2.1", "C1.1", "C2.1", "R3.1"])
    );
}

/// Where each reference stands, in mm.
fn places(text: &str) -> BTreeMap<String, (f64, f64)> {
    let sheet = kicad_core::schematic::parse_sheet(text).unwrap();
    let mm = kicad_core::schematic::iu_to_mm;
    let of = |s: &kicad_core::schematic::Symbol| (s.at.0, s.at.1);
    let refs = |s: &kicad_core::schematic::Symbol| s.reference.clone();
    let all = sheet.symbols.iter().map(|s| (refs(s), of(s)));
    all.map(|(r, p)| (r, (mm(p.0), mm(p.1)))).collect()
}

#[test]
fn later_edits_keep_to_the_blocks() {
    let b = Bench::new("later");
    let text = || std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    let r = |reference: &str, block: &str| json!({"lib_id": "parts:R", "reference": reference, "block": block});
    let first = json!({
        "add": [r("R1", "ONE"), r("R2", "ONE"), r("R3", "TWO"), r("R4", "TWO")],
        "connect": [
            {"net": "A", "pins": ["R1.2", "R2.1", "R3.1"]},
            {"net": "B", "pins": ["R3.2", "R4.1"]}
        ]
    });
    b.edit(first.clone()).unwrap();
    // A capacitor on supplies only still goes to its block.
    b.edit(json!({
        "add": [{"lib_id": "parts:C", "reference": "C1", "block": "TWO"}],
        "connect": [{"net": "+3V3", "pins": ["C1.1"]}, {"net": "GND", "pins": ["C1.2"]}]
    }))
    .unwrap();
    let at = places(&text());
    let far = |x: &str, y: &str| (at[x].0 - at[y].0).abs() + (at[x].1 - at[y].1).abs();
    assert!(far("C1", "R3").min(far("C1", "R4")) < 60.0, "{at:?}");
    // Neither is there a second title when a note stands between the title and the parts.
    let title = kicad_core::schematic::parse_sheet(&text()).unwrap();
    let title = title.texts.iter().find(|t| t.text == "TWO").unwrap().at;
    let mm = kicad_core::schematic::iu_to_mm;
    b.edit(json!({"notes": [{"text": "note", "x_mm": mm(title.0), "y_mm": mm(title.1) + 2.54}]}))
        .unwrap();
    b.edit(json!({"add": [{"lib_id": "parts:C", "reference": "C2", "block": "TWO"}]}))
        .unwrap();
    assert_eq!(text().matches("(text \"TWO\"").count(), 1);
    let at = places(&text());
    let far = |x: &str, y: &str| (at[x].0 - at[y].0).abs() + (at[x].1 - at[y].1).abs();
    assert!(far("C2", "R3").min(far("C2", "C1")) < 60.0, "{at:?}");
    // A part that connects to another block still goes to its own.
    b.edit(json!({
        "add": [{"lib_id": "parts:R", "reference": "R5", "block": "TWO"}],
        "connect": [{"net": "C", "pins": ["R5.1", "R1.1"]}]
    }))
    .unwrap();
    let at = places(&text());
    let far = |x: &str, y: &str| (at[x].0 - at[y].0).abs() + (at[x].1 - at[y].1).abs();
    let to = |all: [&str; 2]| {
        all.map(|y| far("R5", y))
            .into_iter()
            .fold(f64::MAX, f64::min)
    };
    assert!(to(["C1", "C2"]) < to(["R1", "R2"]), "{at:?}");
    // Drawing everything again leaves one title for each block, and the blocks.
    b.edit(json!({"remove": ["R1", "R2", "R3", "R4", "R5", "C1", "C2"]}))
        .unwrap();
    b.edit(first).unwrap();
    for title in ["ONE", "TWO"] {
        let title = format!("(text \"{title}\"");
        assert_eq!(text().matches(&title).count(), 1);
    }
    assert_eq!(text().matches("(label \"A\"").count(), 2);
}

#[test]
fn the_paper_can_be_changed() {
    let b = Bench::new("paper");
    b.supply();
    let before = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    let done = b.edit(json!({"paper": "a3 portrait"})).unwrap();
    assert_eq!(done["paper"], "A3 portrait");
    assert_eq!(done["warnings"], json!([]));
    let text = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    // Nothing else changes.
    assert_eq!(
        text,
        before.replace("(paper \"A4\")", "(paper \"A3\" portrait)")
    );
    let small = b.edit(json!({"paper": "A5"})).unwrap();
    assert_eq!(small["paper"], "A5");
    // A file that names no paper gets a line for it.
    let file = b.file("t.kicad_sch");
    let bare = before.replace("(paper \"A4\")", "");
    std::fs::write(&file, &bare).unwrap();
    assert_eq!(b.edit(json!({"paper": "A3"})).unwrap()["paper"], "A3");
    // A frame in the corner of A3 is off A4, and a note can be under the title block.
    let framed = before.replace(
        "(sheet_instances",
        "(rectangle (start 350 230) (end 360 240)) (sheet_instances",
    );
    std::fs::write(&file, framed).unwrap();
    let told = |v: Value| v["warnings"].as_array().unwrap().len();
    assert_eq!(told(b.edit(json!({"paper": "A3"})).unwrap()), 0);
    assert_eq!(told(b.edit(json!({"paper": "A4"})).unwrap()), 1);
    std::fs::write(&file, &before).unwrap();
    b.edit(json!({"notes": [{"text": "x", "x_mm": 230, "y_mm": 180}], "paper": "A3"}))
        .unwrap();
    assert_eq!(told(b.edit(json!({"paper": "A4"})).unwrap()), 1);
    for bad in ["A9", "A4 sideways", "A4 portrait x"] {
        assert!(b.edit(json!({"paper": bad})).unwrap_err().contains(bad));
    }
    // A named paper is kept, even when it is too small.
    let parts: Vec<Value> = (1..=200)
        .map(|i| json!({"lib_id": "parts:R", "reference": format!("R{}", i + 10)}))
        .collect();
    let done = b.edit(json!({"add": parts, "paper": "A5"})).unwrap();
    assert_eq!(done["paper"], "A5");
    assert_eq!(done["warnings"].as_array().unwrap().len(), 1, "{done}");
}

#[test]
fn upright_paper_grows_upright() {
    let b = Bench::new("upright");
    let file = b.file("t.kicad_sch");
    let text = std::fs::read_to_string(&file).unwrap();
    let upright = text.replace("(paper \"A4\")", "(paper \"A4\" portrait)");
    assert_ne!(text, upright);
    std::fs::write(&file, upright).unwrap();
    // With one position given, the rest of the block still finds room.
    let mut parts: Vec<Value> = (1..=200)
        .map(|i| json!({"lib_id": "parts:R", "reference": format!("R{i}"), "block": "X"}))
        .collect();
    parts[0]["x_mm"] = json!(50.8);
    parts[0]["y_mm"] = json!(50.8);
    b.edit(json!({"add": parts})).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    let (w, h) = kicad_core::schematic::parse_sheet(&text).unwrap().size;
    assert!(h > w && w > 210.0, "{w} {h}");
    assert!(places(&text).values().all(|p| p.0 < w && p.1 < h));
}

#[test]
fn a_sheet_with_only_text_still_gets_larger_paper() {
    let b = Bench::new("note");
    b.edit(json!({"notes": [{"text": "Read me", "x_mm": 30, "y_mm": 30}]}))
        .unwrap();
    let parts: Vec<Value> = (1..=200)
        .map(|i| json!({"lib_id": "parts:R", "reference": format!("R{i}")}))
        .collect();
    let done = b.edit(json!({"add": parts})).unwrap();
    let text = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    assert!(!text.contains("(paper \"A4\")"), "{done}");
    let (w, h) = kicad_core::schematic::parse_sheet(&text).unwrap().size;
    assert!(places(&text).values().all(|p| p.0 < w && p.1 < h));
}

#[test]
fn a_block_of_positioned_parts_gets_a_title() {
    let b = Bench::new("positioned");
    b.edit(json!({
        "add": [
            {"lib_id": "parts:R", "reference": "R1", "block": "FILTER", "x_mm": 101.6, "y_mm": 101.6},
            {"lib_id": "parts:R", "reference": "R2", "block": "FILTER", "x_mm": 127.0, "y_mm": 101.6}
        ],
        "connect": [{"net": "A", "pins": ["R1.2", "R2.1"]}]
    }))
    .unwrap();
    let text = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    let sheet = kicad_core::schematic::parse_sheet(&text).unwrap();
    assert_eq!(sheet.texts.len(), 1);
    let at = kicad_core::schematic::iu_to_mm(sheet.texts[0].at.1);
    assert!(at < 97.0 && at > 70.0, "{at}");
    assert_eq!(places(&text)["R1"], (101.6, 101.6));
}

#[test]
fn refuses_shorts_and_unknown_things_without_writing() {
    let b = Bench::new("short");
    b.supply();
    let before = std::fs::read(b.file("t.kicad_sch")).unwrap();
    for (request, want) in [
        (json!({"connect": [{"pins": ["C1.1", "C1.2"]}]}), "GND"),
        (json!({"connect": [{"pins": ["U1.NOPE", "C1.2"]}]}), "NOPE"),
        (json!({"add": [{"lib_id": "parts:Nothing"}]}), "Nothing"),
        (json!({"remove": ["R9"]}), "R9"),
        (json!({"no_connect": ["U1.EN"]}), "U1.4"),
    ] {
        let e = b.edit(request.clone()).unwrap_err();
        assert!(e.contains(want), "{request}: {e}");
    }
    assert_eq!(std::fs::read(b.file("t.kicad_sch")).unwrap(), before);
}

#[test]
fn moving_a_part_keeps_its_nets() {
    let b = Bench::new("move");
    b.supply();
    let before = groups(&b.nets());
    for (x, y, turn) in [(200.0, 50.0, 90), (60.0, 150.0, 180)] {
        b.edit(json!({"update": [
            {"reference": "U1", "x_mm": x, "y_mm": y},
            {"reference": "R1", "rotation_deg": turn}
        ]}))
        .unwrap();
        assert_eq!(groups(&b.nets()), before);
    }
}

#[test]
fn removing_and_disconnecting_leave_the_rest_alone() {
    let b = Bench::new("remove");
    b.supply();
    b.edit(json!({"disconnect": ["C1.2"]})).unwrap();
    let n = b.nets();
    assert_eq!(n["GND"], set(&["U1.2", "C2.2"]));
    assert!(groups(&n).contains(&set(&["C1.2"])));
    b.edit(json!({"remove": ["R1"]})).unwrap();
    let n = b.nets();
    assert_eq!(n["/VIN"], set(&["U1.1", "C1.1"]));
    assert!(groups(&n).contains(&set(&["U1.4"])));
    b.edit(json!({"no_connect": ["U1"]})).unwrap();
}

#[test]
fn undo_steps_back_to_the_same_bytes() {
    let b = Bench::new("undo");
    let empty = std::fs::read(b.file("t.kicad_sch")).unwrap();
    b.supply();
    let first = std::fs::read(b.file("t.kicad_sch")).unwrap();
    b.edit(json!({"update": [{"reference": "R1", "value": "47k", "fields": {"MPN": "X \"1\""}}]}))
        .unwrap();
    assert!(b.ctx.read(None, &["R1".into()]).unwrap()["parts"][0]["value"] == "47k");
    b.ctx.undo(false).unwrap();
    assert_eq!(std::fs::read(b.file("t.kicad_sch")).unwrap(), first);
    b.ctx.undo(false).unwrap();
    assert_eq!(std::fs::read(b.file("t.kicad_sch")).unwrap(), empty);
}

/// Adds a sub-sheet that the root uses twice.
fn use_twice(b: &Bench) {
    let root = std::fs::read_to_string(b.file("t.kicad_sch")).unwrap();
    let uuid = |t: &str| t.split("(uuid \"").nth(1).unwrap()[..36].to_string();
    let id = uuid(&root);
    let sub = root.replace(&id, "aaaaaaaa-0000-4000-8000-000000000001");
    std::fs::write(b.file("sub.kicad_sch"), sub).unwrap();
    let mut sheets = String::new();
    for (i, name) in ["left", "right"].iter().enumerate() {
        let y = 40 + 40 * i;
        sheets += &format!(
            r#"
	(sheet (at 200.66 {y}) (size 25.4 20.32) (uuid "bbbbbbbb-0000-4000-8000-00000000000{i}")
		(property "Sheetname" "{name}" (at 200.66 {y} 0))
		(property "Sheetfile" "sub.kicad_sch" (at 200.66 {y} 0))
		(instances (project "t" (path "/{id}" (page "{}")))))"#,
            i + 2
        );
    }
    let at = root.find("(sheet_instances").unwrap();
    let text = format!("{}{sheets}\n\t{}", &root[..at], &root[at..]);
    std::fs::write(b.file("t.kicad_sch"), text).unwrap();
}

#[test]
fn a_sheet_used_twice_gets_its_own_references() {
    let b = Bench::new("twice");
    use_twice(&b);
    let done = b
        .edit(json!({
            "sheet": "/right/",
            "add": [
                {"lib_id": "parts:R", "reference": "R1"},
                {"lib_id": "parts:C", "reference": "C1"}
            ],
            "connect": [
                {"pins": ["R1.2", "C1.1"]},
                {"net": "GND", "pins": ["C1.2"]}
            ]
        }))
        .unwrap();
    assert!(done["file"].as_str().unwrap().ends_with("sub.kicad_sch"));
    let refs = |sheet: &str| -> BTreeSet<String> {
        b.ctx.read(Some(sheet), &[]).unwrap()["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["reference"].as_str().unwrap().to_string())
            .collect()
    };
    let (left, right) = (refs("/left/"), refs("/right/"));
    assert_eq!(right, set(&["R1", "C1"]));
    assert_eq!(left.len(), 2);
    assert!(left.is_disjoint(&right), "{left:?}");
    let before = groups(&b.nets());
    assert_eq!(b.nets()["GND"].len(), 2);
    // The same move on the shared sheet keeps the nets of both uses.
    b.edit(json!({"sheet": "/left/", "update": [
        {"reference": left.iter().next().unwrap(), "x_mm": 150.0, "y_mm": 120.0}
    ]}))
    .unwrap();
    assert_eq!(groups(&b.nets()), before);
}

#[test]
fn labels_that_match_a_power_symbol_are_its_net() {
    let b = Bench::new("names");
    b.edit(json!({
        "add": [
            {"lib_id": "parts:R", "reference": "R1"},
            {"lib_id": "parts:R", "reference": "R2"}
        ],
        "connect": [
            {"net": "GND", "pins": ["R1.1"]},
            {"net": "I2C_~{RST}", "pins": ["R1.2", "R2.2"]}
        ]
    }))
    .unwrap();
    b.edit(json!({"connect": [{"net": "GND", "pins": ["R2.1"], "style": "label"}]}))
        .unwrap();
    let n = b.nets();
    assert_eq!(n["GND"], set(&["R1.1", "R2.1"]));
    assert_eq!(n["/I2C_~{RST}"], set(&["R1.2", "R2.2"]));
}
