//! Checks the netlist builder against real KiCad projects: the pad nets that
//! KiCad wrote into each board are the expected answer.
//!
//! Set KICAD_DEMO_DIR to a folder that holds project folders (or project
//! files) with `NAME.kicad_sch` next to `NAME.kicad_pcb`, then run
//! `cargo test --test demo_projects -- --ignored --nocapture`.
//! KiCad's own demos at gitlab.com/kicad/code/kicad/-/tree/master/demos work well.

use std::path::{Path, PathBuf};

use kicad_core::{board, design, netlist};

fn pairs(dir: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            pairs(&path, out);
        } else if path.extension().is_some_and(|e| e == "kicad_pcb") {
            let sch = path.with_extension("kicad_sch");
            if sch.exists() {
                out.push((sch, path));
            }
        }
    }
}

#[test]
#[ignore]
fn demo_projects_match_their_boards() {
    let dir = std::env::var("KICAD_DEMO_DIR").expect("set KICAD_DEMO_DIR");
    let mut found = Vec::new();
    pairs(Path::new(&dir), &mut found);
    found.sort();
    assert!(!found.is_empty(), "no project pairs in {dir}");
    let mut failed = Vec::new();
    for (sch, pcb) in &found {
        let project = netlist::load(sch).unwrap();
        let nl = netlist::build(&project);
        let b = board::parse_board(&std::fs::read_to_string(pcb).unwrap()).unwrap();
        let d = design::build(Some(nl), b);
        let (mut same, mut total) = (0, 0);
        for v in d.nets.values() {
            if v.schematic.is_some() && !v.board_pads.is_empty() {
                total += 1;
                same += 1;
            } else if v.schematic.is_some() || !v.board_pads.is_empty() {
                total += 1;
            }
        }
        println!(
            "{}: {} parts, {same} of {total} net names agree",
            pcb.display(),
            d.parts.len()
        );
        for f in &d.findings {
            println!(
                "  {} {}: {}",
                f.severity.as_str(),
                f.kind,
                f.message.chars().take(300).collect::<String>()
            );
        }
        if d.findings
            .iter()
            .any(|f| f.severity == design::Severity::Error)
        {
            failed.push(pcb.display().to_string());
        }
    }
    assert!(
        failed.is_empty(),
        "these boards disagree with their schematics: {failed:?}"
    );
}

#[test]
fn divider_fixture_reads_cleanly() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/divider");
    let nl = netlist::build(&netlist::load(&dir.join("divider.kicad_sch")).unwrap());
    let names: Vec<&str> = nl.nets.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["/MID", "GND", "VCC"]);
    let mid = &nl.nets[0];
    let pins: Vec<String> = mid
        .nodes
        .iter()
        .map(|n| format!("{}.{}", n.reference, n.pin))
        .collect();
    assert_eq!(pins, ["R1.2", "R2.1", "R3.1"]);
    assert_eq!(nl.sheet_count, 2);
    let b = board::parse_board(&std::fs::read_to_string(dir.join("divider.kicad_pcb")).unwrap())
        .unwrap();
    let d = design::build(Some(nl), b);
    let kinds: Vec<&str> = d.findings.iter().map(|f| f.kind).collect();
    // The board copy of R2 still says 10k.
    assert_eq!(kinds, ["value_mismatch"]);
}
