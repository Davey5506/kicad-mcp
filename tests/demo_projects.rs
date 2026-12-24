//! Checks the netlist builder against real KiCad projects: the pad nets that
//! KiCad wrote into each board are the expected answer.
//!
//! Set KICAD_DEMO_DIR to a folder that holds project folders (or project
//! files) with `NAME.kicad_sch` next to `NAME.kicad_pcb`, then run
//! `cargo test --test demo_projects -- --ignored --nocapture`.
//! KiCad's own demos at gitlab.com/kicad/code/kicad/-/tree/master/demos work well.

use std::path::{Path, PathBuf};

use kicad_core::{board, design, edit, netlist, project};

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
        // One-Air-Max's board really differs here: KiCad's own parity check reports it too.
        let real = |f: &design::Finding| f.message.contains("I2C3.6 on unconnected-(I2C3-Pad6)");
        if d.findings
            .iter()
            .any(|f| f.severity == design::Severity::Error && !real(f))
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

/// Track ends land on pad centres, which checks how pads are placed on rotated footprints.
#[test]
#[ignore]
fn demo_track_ends_meet_pads() {
    let dir = std::env::var("KICAD_DEMO_DIR").expect("set KICAD_DEMO_DIR");
    let mut found = Vec::new();
    pairs(Path::new(&dir), &mut found);
    for (_, pcb) in &found {
        let b = board::parse_board(&std::fs::read_to_string(pcb).unwrap()).unwrap();
        let mut pads = std::collections::HashMap::new();
        let mut rotated = 0;
        for f in &b.footprints {
            for p in &f.pads {
                pads.insert(
                    (
                        (p.at.0 * 1000.0).round() as i64,
                        (p.at.1 * 1000.0).round() as i64,
                    ),
                    (p.net.clone(), f.rotation),
                );
            }
        }
        let (mut hits, mut wrong_net) = (0, 0);
        for t in &b.tracks {
            for e in [t.start, t.end] {
                if let Some((net, rot)) =
                    pads.get(&((e.0 * 1000.0).round() as i64, (e.1 * 1000.0).round() as i64))
                {
                    if *net == t.net {
                        hits += 1;
                        if rot % 180.0 != 0.0 {
                            rotated += 1;
                        }
                    } else {
                        wrong_net += 1;
                    }
                }
            }
        }
        println!("{}: {hits} track ends on same-net pads ({rotated} on rotated parts), {wrong_net} on other nets", pcb.display());
        // Stacked pads of different parts can share a centre, so allow a few.
        assert!(hits > 10 * wrong_net, "pads look misplaced");
    }
}

/// Replays every track of the demo boards through the track planner. Real
/// routing touches only its own net, so any short it reports is a false alarm.
#[test]
#[ignore]
fn demo_existing_tracks_plan_without_shorts() {
    let dir = std::env::var("KICAD_DEMO_DIR").expect("set KICAD_DEMO_DIR");
    let mut found = Vec::new();
    pairs(Path::new(&dir), &mut found);
    let (mut total, mut flagged) = (0usize, 0usize);
    for (_, pcb) in &found {
        let b = board::parse_board(&std::fs::read_to_string(pcb).unwrap()).unwrap();
        // The planner draws straight tracks only, so arcs cannot be replayed.
        let straight = |t: &&board::Track| !t.net.is_empty() && t.mid.is_none();
        let tracks: Vec<_> = b.tracks.iter().filter(straight).collect();
        let replay = |part: &[&board::Track]| {
            let mut wrong = Vec::new();
            for t in part {
                let req = serde_json::json!({
                    "kind": "tracks", "net": t.net, "layer": t.layer, "width_mm": t.width,
                    "points": [[t.start.0, t.start.1], [t.end.0, t.end.1]],
                });
                let p = edit::plan(&b, &req);
                if p.errors.iter().any(|e| e.contains("short")) {
                    wrong.push(p.errors);
                }
            }
            wrong
        };
        let wrong: Vec<_> = std::thread::scope(|s| {
            let size = tracks.len().div_ceil(6).max(1);
            let parts: Vec<_> = tracks.chunks(size).map(|c| s.spawn(|| replay(c))).collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        });
        total += tracks.len();
        flagged += wrong.len();
        println!(
            "{}: {} of {} tracks flagged",
            pcb.display(),
            wrong.len(),
            tracks.len()
        );
        for w in wrong.iter().take(3) {
            println!("  {w:?}");
        }
    }
    println!("total: {flagged} of {total} flagged");
    assert!(
        flagged * 5000 <= total,
        "too many false shorts: {flagged} of {total}"
    );
}

/// KiCad 11 sends sheets over IPC. A live edit (R2 changed back to 10k, not
/// yet saved) must win over the file, and a sheet KiCad did not send is read
/// from disk with a note.
#[test]
fn live_schematic_text_wins_over_files() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/divider");
    let root = std::fs::read_to_string(dir.join("divider.kicad_sch"))
        .unwrap()
        .replace("\"4.7k\"", "\"10k\"");
    let board = std::fs::read_to_string(dir.join("divider.kicad_pcb")).unwrap();
    let inputs = |texts: Vec<(String, String)>| project::Inputs {
        project_path: Some(dir.display().to_string()),
        project_name: Some("divider".into()),
        board_filename: Some("divider.kicad_pcb".into()),
        board_text: Some(board.clone()),
        schematic_texts: Some(texts),
    };
    let sub = std::fs::read_to_string(dir.join("sub.kicad_sch")).unwrap();
    let all = project::load(&inputs(vec![
        ("divider.kicad_sch".into(), root.clone()),
        ("sub.kicad_sch".into(), sub),
    ]));
    assert_eq!(all.schematic_source.as_str(), "live");
    assert!(all.design.findings.is_empty(), "{:?}", all.design.findings);
    assert!(all.problems.is_empty(), "{:?}", all.problems);

    let partial = project::load(&inputs(vec![("divider.kicad_sch".into(), root)]));
    assert_eq!(partial.schematic_source.as_str(), "live and files");
    assert!(partial.problems.iter().any(|p| p.contains("sub.kicad_sch")));
    assert_eq!(partial.design.parts.len(), 3);
}
