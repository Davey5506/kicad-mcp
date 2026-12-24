//! Reads and copies KiCad's own footprints. Set KICAD_FOOTPRINT_DIR to the folder
//! that holds the `.pretty` folders, then run
//! `cargo test --release --test stock_footprints -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Mutex;

use kicad_core::rules::Rules;
use kicad_core::symlib::{Libraries, Library};
use kicad_core::{footlib, sexpr};
use serde_json::json;

#[test]
#[ignore]
fn stock_footprints_copy_with_only_the_holes_changed() {
    let dir = std::env::var("KICAD_FOOTPRINT_DIR").expect("set KICAD_FOOTPRINT_DIR");
    let mut folders: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "pretty"))
        .collect();
    folders.sort();
    let out = std::env::temp_dir().join(format!("kicad-stock-{}", std::process::id()));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (seen, refused) = (Mutex::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(path) = folders.get(i) else { break };
                let lib = path.file_stem().unwrap().to_str().unwrap().to_string();
                let libs = Libraries {
                    list: vec![Library {
                        name: lib.clone(),
                        path: path.clone(),
                    }],
                    missing: vec![],
                };
                let project = out.join(&lib);
                std::fs::create_dir_all(&project).unwrap();
                for file in std::fs::read_dir(path).unwrap().flatten() {
                    let file = file.path();
                    let name = file.file_stem().unwrap().to_str().unwrap().to_string();
                    let id = format!("{lib}:{name}");
                    let text = std::fs::read_to_string(&file).unwrap();
                    let shown = footlib::describe(&libs, &Rules::default(), &id, 1).unwrap();
                    let node = sexpr::parse(&text).unwrap();
                    assert_eq!(shown["pads"]["total"], node.children("pad").count(), "{id}");
                    // The search reads only the top of the file.
                    let found = footlib::search(&libs, &name.replace(' ', "_"), 500);
                    if let Some(d) = node.value("descr").filter(|_| !name.contains(' ')) {
                        assert!(found.to_string().contains(&json!(d).to_string()), "{id}");
                    }
                    *seen.lock().unwrap() += 1;
                    let round = shown["holes_mm"].as_object().unwrap();
                    let round = round.keys().find(|k| !k.contains('x'));
                    let hole: Option<f64> = round.map(|k| k.parse().unwrap());
                    let changes: Vec<_> = hole
                        .iter()
                        .map(|h| json!({"hole_mm": h, "new_hole_mm": 0.0123}))
                        .collect();
                    let r = json!({"source": id, "name": "copy", "changes": changes});
                    if let Err(e) =
                        footlib::copy(&libs, &Rules::default(), &project, "own", &r, false)
                    {
                        refused.lock().unwrap().push(format!("{id}: {e}"));
                        continue;
                    }
                    let to = project.join("own.pretty/copy.kicad_mod");
                    let new = std::fs::read_to_string(&to).unwrap();
                    std::fs::remove_file(&to).unwrap();
                    assert_eq!(new.lines().count(), text.lines().count(), "{id}");
                    for (a, b) in text.lines().zip(new.lines()).filter(|(a, b)| a != b) {
                        let named = a.starts_with("(footprint") || a.starts_with("(module");
                        // A bare hole's size follows its drill.
                        let drilled = b.contains("(drill 0.0123") || b.contains("(size 0.0123");
                        assert!(named || drilled, "{id}: {a} became {b}");
                    }
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&out);
    let refused = refused.into_inner().unwrap();
    println!(
        "{} footprints, {} refused",
        seen.into_inner().unwrap(),
        refused.len()
    );
    for r in refused.iter().take(20) {
        println!("  {r}");
    }
    assert!(refused.is_empty());
}
