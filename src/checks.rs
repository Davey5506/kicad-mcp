//! Runs KiCad's own checks and exports through kicad-cli. Rust decides what
//! to run, stages the live board where kicad-cli can read it, and reads the
//! reports back. Python only starts the process.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::project::{self, Inputs};
use crate::table::{num, table, Select};

/// How many items each section of a report lists unless asked for more.
pub const LIST_LIMIT: usize = 25;

pub const KINDS: &[&str] = &[
    "drc", "erc", "gerbers", "drill", "pos", "bom", "step", "svg",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub kind: String,
    pub argv: Vec<String>,
    /// The report kicad-cli writes, for DRC and ERC.
    pub report: Option<PathBuf>,
    /// Where exports land.
    pub output: Option<PathBuf>,
    pub notes: Vec<String>,
}

impl Prepared {
    pub fn from_json(v: &Value) -> Prepared {
        let st = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        let list = |k: &str| -> Vec<String> {
            v.get(k)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        };
        Prepared {
            kind: st("kind").unwrap_or_default(),
            argv: list("argv"),
            report: st("report").map(PathBuf::from),
            output: st("output").map(PathBuf::from),
            notes: list("notes"),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "argv": self.argv,
            "report": self.report.as_ref().map(|p| p.display().to_string()),
            "output": self.output.as_ref().map(|p| p.display().to_string()),
            "notes": self.notes,
        })
    }
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

/// Files next to the board that kicad-cli reads: the project settings, the
/// custom rules, the library tables and every schematic (for parity).
fn companions(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                // Sub-sheets often live in sub-folders; backups and outputs do not matter.
                let skip = name.starts_with('.') || name.ends_with("-backups") || out.len() > 2000;
                if !skip && p.strip_prefix(dir).map_or(0, |r| r.components().count()) < 3 {
                    stack.push(p);
                }
                continue;
            }
            let wanted = matches!(name.as_str(), "fp-lib-table" | "sym-lib-table")
                || [".kicad_pro", ".kicad_dru", ".kicad_sch"]
                    .iter()
                    .any(|x| name.ends_with(x));
            if wanted {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Copies the project into `work_dir` with the live board text in place of
/// the saved board, so checks see unsaved edits. Returns the staged board.
pub fn stage(
    work_dir: &Path,
    project_dir: &Path,
    board_name: &str,
    board_text: &str,
) -> std::io::Result<PathBuf> {
    for src in companions(project_dir) {
        let Ok(rel) = src.strip_prefix(project_dir) else {
            continue;
        };
        let dst = work_dir.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if src
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with("-lib-table"))
        {
            // The copy has no libraries in it, so point to the project's own.
            let table = std::fs::read_to_string(&src)?;
            let home = project_dir.to_string_lossy().replace('\\', "/");
            std::fs::write(&dst, table.replace("${KIPRJMOD}", &home))?;
            continue;
        }
        std::fs::copy(&src, &dst)?;
    }
    let board = work_dir.join(board_name);
    std::fs::write(&board, board_text)?;
    Ok(board)
}

#[derive(Debug, Default)]
pub struct Request {
    pub kind: String,
    pub inputs: Inputs,
    /// A fresh temporary folder the caller owns and removes afterwards.
    pub work_dir: PathBuf,
    /// Folder for exports, absolute or relative to the project folder.
    pub output_dir: Option<String>,
    pub schematic_parity: bool,
    pub cli: String,
    /// The schematic sheet to draw, for `svg`.
    pub sheet: Option<String>,
    /// Refill the copper zones before a rule check, if this KiCad version can (10 and newer).
    pub refill_zones_for: Option<(u32, u32, u32)>,
}

/// Works out the kicad-cli command for a request, staging the board first.
pub fn prepare(req: &Request) -> Result<Prepared, String> {
    let kind = req.kind.as_str();
    if !KINDS.contains(&kind) {
        return Err(format!(
            "Unknown check {kind:?}. Use one of: {}.",
            KINDS.join(", ")
        ));
    }
    let dir = project::project_dir(&req.inputs)
        .ok_or("KiCad did not say where the project is. Save the project first.")?;
    let mut notes = Vec::new();
    let out_dir = {
        let o = PathBuf::from(req.output_dir.as_deref().unwrap_or("fab"));
        if o.is_absolute() {
            o
        } else {
            dir.join(o)
        }
    };
    let mut argv = vec![req.cli.clone()];
    let schematic = || {
        project::locate(&req.inputs, "kicad_sch")
            .ok_or_else(|| format!("No root schematic found in {}.", dir.display()))
    };
    // Board commands read the live board, staged with its project files.
    let board = || -> Result<PathBuf, String> {
        let name = req
            .inputs
            .board_filename
            .as_deref()
            .and_then(|b| {
                Path::new(b)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .or_else(|| {
                project::locate(&req.inputs, "kicad_pcb")
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            })
            .ok_or("No board file name is known.")?;
        match req.inputs.board_text.as_deref() {
            Some(text) => stage(&req.work_dir, &dir, &name, text)
                .map_err(|e| format!("Could not stage the board: {e}")),
            None => Ok(dir.join(name)),
        }
    };
    if req.inputs.board_text.is_none() && !matches!(kind, "erc" | "bom" | "svg") {
        notes.push("Checked the saved board file, not the live board.".into());
    }
    let (report, output) = match kind {
        "drc" => {
            let b = board()?;
            let r = req.work_dir.join("drc.json");
            argv.extend(
                [
                    "pcb",
                    "drc",
                    "--format",
                    "json",
                    "--units",
                    "mm",
                    "--severity-all",
                ]
                .map(String::from),
            );
            if req.schematic_parity {
                argv.push("--schematic-parity".into());
            }
            if req.refill_zones_for.is_some_and(|v| v.0 >= 10) {
                argv.push("--refill-zones".into());
            }
            argv.extend(["--output".into(), s(&r), s(&b)]);
            (Some(r), None)
        }
        "erc" => {
            let sch = schematic()?;
            let r = req.work_dir.join("erc.json");
            argv.extend(
                [
                    "sch",
                    "erc",
                    "--format",
                    "json",
                    "--units",
                    "mm",
                    "--severity-all",
                ]
                .map(String::from),
            );
            argv.extend(["--output".into(), s(&r), s(&sch)]);
            notes.push("ERC reads the saved schematic files. Save the schematic first if it has unsaved edits.".into());
            (Some(r), None)
        }
        "gerbers" => {
            let b = board()?;
            let o = out_dir.join("gerbers");
            argv.extend(
                [
                    "pcb",
                    "export",
                    "gerbers",
                    "--board-plot-params",
                    "--output",
                ]
                .map(String::from),
            );
            argv.extend([format!("{}{}", s(&o), std::path::MAIN_SEPARATOR), s(&b)]);
            (None, Some(o))
        }
        "drill" => {
            let b = board()?;
            let o = out_dir.join("gerbers");
            argv.extend(
                [
                    "pcb",
                    "export",
                    "drill",
                    "--format",
                    "excellon",
                    "--excellon-units",
                    "mm",
                    "--generate-map",
                    "--map-format",
                    "gerberx2",
                    "--output",
                ]
                .map(String::from),
            );
            argv.extend([format!("{}{}", s(&o), std::path::MAIN_SEPARATOR), s(&b)]);
            (None, Some(o))
        }
        "pos" => {
            let b = board()?;
            let stem = b
                .file_stem()
                .map_or("board".into(), |x| x.to_string_lossy().to_string());
            let o = out_dir.join(format!("{stem}-pos.csv"));
            argv.extend(
                [
                    "pcb",
                    "export",
                    "pos",
                    "--format",
                    "csv",
                    "--units",
                    "mm",
                    "--side",
                    "both",
                    "--exclude-dnp",
                    "--output",
                ]
                .map(String::from),
            );
            argv.extend([s(&o), s(&b)]);
            (None, Some(o))
        }
        "step" => {
            let b = board()?;
            let stem = b
                .file_stem()
                .map_or("board".into(), |x| x.to_string_lossy().to_string());
            let o = out_dir.join(format!("{stem}.step"));
            argv.extend(
                [
                    "pcb",
                    "export",
                    "step",
                    "--force",
                    "--subst-models",
                    "--output",
                ]
                .map(String::from),
            );
            argv.extend([s(&o), s(&b)]);
            (None, Some(o))
        }
        "bom" => {
            let sch = schematic()?;
            let stem = sch
                .file_stem()
                .map_or("bom".into(), |x| x.to_string_lossy().to_string());
            let o = out_dir.join(format!("{stem}-bom.csv"));
            argv.extend(["sch", "export", "bom", "--output"].map(String::from));
            argv.extend([s(&o), s(&sch)]);
            (None, Some(o))
        }
        "svg" => {
            let sch = schematic()?;
            let o = req.work_dir.join("svg");
            argv.extend(
                [
                    "sch",
                    "export",
                    "svg",
                    "--exclude-drawing-sheet",
                    "--no-background-color",
                    "--output",
                ]
                .map(String::from),
            );
            argv.extend([s(&o), s(&sch)]);
            (None, Some(o.join(plot_name(&sch, req.sheet.as_deref())?)))
        }
        _ => unreachable!(),
    };
    // kicad-cli does not always make the folders it writes into.
    if let Some(o) = &output {
        let folder = if o.extension().is_some() {
            o.parent().map(Path::to_path_buf)
        } else {
            Some(o.clone())
        };
        if let Some(f) = folder {
            std::fs::create_dir_all(&f)
                .map_err(|e| format!("Could not create {}: {e}", f.display()))?;
        }
    }
    Ok(Prepared {
        kind: kind.into(),
        argv,
        report,
        output,
        notes,
    })
}

/// The file KiCad plots a sheet to: the root's name, then the sheet names below it.
fn plot_name(root: &Path, sheet: Option<&str>) -> Result<String, String> {
    let project = crate::netlist::load(root)?;
    let (_, paths) = crate::draw::find_sheet(&project, sheet)?;
    let mut name = root
        .file_stem()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some((_, _, readable)) = project.sheets().find(|x| x.1 == paths[0]) {
        for part in readable.split('/').filter(|p| !p.is_empty()) {
            name = format!("{name}-{part}");
        }
    }
    Ok(format!("{name}.svg"))
}

/// What a report should list. The counts always cover everything.
#[derive(Debug, Clone)]
pub struct Listing {
    /// Any of `errors`, `warnings`, `unconnected` and `parity`; empty lists all.
    pub show: Vec<String>,
    pub select: Select,
}

impl Default for Listing {
    fn default() -> Listing {
        Listing {
            show: Vec::new(),
            select: Select::new("", None, LIST_LIMIT),
        }
    }
}

impl Listing {
    fn shows(&self, what: &str) -> bool {
        self.show.is_empty() || self.show.iter().any(|s| s == what)
    }
}

#[derive(Default)]
struct Tally {
    errors: usize,
    warnings: usize,
    excluded: usize,
    by_type: std::collections::BTreeMap<String, usize>,
    listed: Vec<Vec<Value>>,
}

impl Tally {
    fn count(&self) -> usize {
        self.errors + self.warnings
    }

    fn add(&mut self, v: &Value, sheet: Option<&str>, listing: &Listing, part: Option<&str>) {
        if v.get("excluded").and_then(Value::as_bool).unwrap_or(false) {
            self.excluded += 1;
            return;
        }
        let st = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let error = st(v, "severity") == "error";
        if error {
            self.errors += 1;
        } else {
            self.warnings += 1;
        }
        let kind = match st(v, "type") {
            t if t.is_empty() => "unknown".into(),
            t => t,
        };
        *self.by_type.entry(kind.clone()).or_default() += 1;

        if !listing.shows(part.unwrap_or(if error { "errors" } else { "warnings" })) {
            return;
        }
        let mut points = Vec::new();
        let items: Vec<String> = v
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|i| {
                let what = st(i, "description");
                let at = |k: &str| i.get("pos")?.get(k)?.as_f64();
                match (at("x"), at("y")) {
                    (Some(x), Some(y)) => {
                        points.push((x, y));
                        format!("{what} @ {}, {}", num(x), num(y))
                    }
                    _ => what,
                }
            })
            .collect();
        let description = st(v, "description");
        let words = [kind.as_str(), &description, sheet.unwrap_or("")];
        let words = words.into_iter().chain(items.iter().map(String::as_str));
        if listing.select.matches(words) && listing.select.inside(points) {
            self.listed.push(vec![
                json!(items),
                json!(description),
                json!(if error { "error" } else { "warning" }),
                json!(kind),
                json!(sheet),
            ]);
        }
    }

    /// The listed rows, errors first.
    fn table(mut self, limit: usize) -> Value {
        self.listed.sort_by_key(|r| r[2] != "error");
        table(
            &["items", "description", "severity", "type", "sheet"],
            self.listed,
            limit,
        )
    }
}

/// Reads a kicad-cli DRC or ERC JSON report into a short summary.
pub fn parse_report(kind: &str, text: &str, listing: &Listing) -> Result<Value, String> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| format!("The {kind} report is not valid JSON: {e}"))?;
    let arr = |k: &str| {
        v.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut main = Tally::default();
    let mut out = json!({ "kind": kind, "kicad_version": v.get("kicad_version") });
    let limit = listing.select.limit;
    match kind {
        "drc" => {
            for x in arr("violations") {
                main.add(&x, None, listing, None);
            }
            let mut unconnected = Tally::default();
            for x in arr("unconnected_items") {
                unconnected.add(&x, None, listing, Some("unconnected"));
            }
            let mut parity = Tally::default();
            for x in arr("schematic_parity") {
                parity.add(&x, None, listing, Some("parity"));
            }
            let total_errors = main.errors + unconnected.errors + parity.errors;
            out["passed"] = json!(total_errors == 0);
            out["summary"] = json!(format!(
                "DRC: {} errors and {} warnings, {} unconnected items, {} schematic parity issues{}.",
                main.errors,
                main.warnings,
                unconnected.count(),
                parity.count(),
                excluded_note(main.excluded + unconnected.excluded + parity.excluded)
            ));
            for (key, name, tally) in [
                ("unconnected", "unconnected", unconnected),
                ("schematic_parity", "parity", parity),
            ] {
                let count = tally.count();
                out[key] = json!({ "count": count });
                if count > 0 && listing.shows(name) {
                    out[key]["list"] = tally.table(limit);
                }
            }
        }
        "erc" => {
            for sheet in arr("sheets") {
                let path = sheet
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("/")
                    .to_string();
                for x in sheet
                    .get("violations")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    main.add(x, Some(&path), listing, None);
                }
            }
            out["passed"] = json!(main.errors == 0);
            out["summary"] = json!(format!(
                "ERC: {} errors and {} warnings{}.",
                main.errors,
                main.warnings,
                excluded_note(main.excluded)
            ));
        }
        _ => return Err(format!("{kind} has no report to read.")),
    }
    out["errors"] = json!(main.errors);
    out["warnings"] = json!(main.warnings);
    out["by_type"] = json!(main.by_type);
    if main.count() > 0 && (listing.shows("errors") || listing.shows("warnings")) {
        out["violations"] = main.table(limit);
    }
    Ok(out)
}

fn excluded_note(n: usize) -> String {
    if n == 0 {
        String::new()
    } else {
        format!(" ({n} excluded by the designer were skipped)")
    }
}

/// Turns a finished kicad-cli run into the result for Claude.
pub fn finish(
    p: &Prepared,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    report_text: Option<&str>,
    listing: &Listing,
) -> Value {
    let tail = |t: &str| {
        t.lines()
            .rev()
            .take(15)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut out = match (&p.report, report_text) {
        (Some(_), Some(text)) => parse_report(&p.kind, text, listing)
            .unwrap_or_else(|e| json!({ "kind": p.kind, "passed": false, "summary": e })),
        (Some(_), None) => json!({
            "kind": p.kind, "passed": false,
            "summary": format!("kicad-cli exited with code {exit_code} and wrote no report."),
            "stderr": tail(stderr), "stdout": tail(stdout),
        }),
        (None, _) => {
            let ok = exit_code == 0;
            json!({
                "kind": p.kind, "passed": ok,
                "summary": if ok {
                    format!("Exported {} to {}.", p.kind, p.output.as_ref().map(|o| s(o)).unwrap_or_default())
                } else {
                    format!("kicad-cli {} export failed with code {exit_code}.", p.kind)
                },
                "output": p.output.as_ref().map(|o| s(o)),
                "log": tail(if ok || stderr.trim().is_empty() { stdout } else { stderr }),
            })
        }
    };
    if !p.notes.is_empty() {
        out["notes"] = json!(p.notes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kicad-mcp-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn project(name: &str) -> (PathBuf, PathBuf) {
        let root = tmp(name);
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("sheets")).unwrap();
        std::fs::create_dir_all(proj.join("proj-backups")).unwrap();
        for f in [
            "demo.kicad_pro",
            "demo.kicad_sch",
            "sheets/sub.kicad_sch",
            "demo.kicad_dru",
            "fp-lib-table",
            "demo.kicad_pcb",
            "proj-backups/old.kicad_sch",
            "notes.txt",
        ] {
            std::fs::write(proj.join(f), "x").unwrap();
        }
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        (proj, work)
    }

    fn request(kind: &str, proj: &Path, work: &Path) -> Request {
        Request {
            kind: kind.into(),
            inputs: Inputs {
                project_path: Some(s(proj)),
                project_name: Some("demo".into()),
                board_filename: Some("demo.kicad_pcb".into()),
                board_text: Some("(kicad_pcb live)".into()),
                ..Default::default()
            },
            work_dir: work.to_path_buf(),
            output_dir: None,
            schematic_parity: true,
            cli: "kicad-cli".into(),
            sheet: None,
            refill_zones_for: None,
        }
    }

    #[test]
    fn drc_stages_live_board_with_project_files() {
        let (proj, work) = project("drc");
        let p = prepare(&request("drc", &proj, &work)).unwrap();
        assert_eq!(&p.argv[..3], &["kicad-cli", "pcb", "drc"]);
        assert!(p.argv.contains(&"--schematic-parity".to_string()));
        assert_eq!(p.argv.last().unwrap(), &s(&work.join("demo.kicad_pcb")));
        assert_eq!(
            std::fs::read_to_string(work.join("demo.kicad_pcb")).unwrap(),
            "(kicad_pcb live)"
        );
        assert!(work.join("sheets/sub.kicad_sch").is_file());
        assert!(work.join("demo.kicad_dru").is_file() && work.join("fp-lib-table").is_file());
        // Its libraries are not copied, so the table points to the project.
        let table = std::fs::read_to_string(work.join("fp-lib-table")).unwrap();
        assert!(!table.contains("KIPRJMOD"), "{table}");
        assert!(!work.join("proj-backups").exists() && !work.join("notes.txt").exists());
    }

    #[test]
    fn zones_are_refilled_from_kicad_10_on() {
        let (proj, work) = project("refill");
        for (version, refill) in [
            (None, false),
            (Some((9, 0, 5)), false),
            (Some((10, 0, 0)), true),
        ] {
            let mut r = request("drc", &proj, &work);
            r.refill_zones_for = version;
            let argv = prepare(&r).unwrap().argv;
            assert_eq!(argv.contains(&"--refill-zones".to_string()), refill);
        }
    }

    #[test]
    fn exports_go_to_fab_folder_and_erc_uses_saved_schematic() {
        let (proj, work) = project("exp");
        let g = prepare(&request("gerbers", &proj, &work)).unwrap();
        assert!(g.output.unwrap().ends_with("fab/gerbers"));
        let e = prepare(&request("erc", &proj, &work)).unwrap();
        assert_eq!(e.argv.last().unwrap(), &s(&proj.join("demo.kicad_sch")));
        let mut r = request("pos", &proj, &work);
        r.output_dir = Some("out".into());
        assert!(prepare(&r)
            .unwrap()
            .output
            .unwrap()
            .ends_with("out/demo-pos.csv"));
        r.kind = "spice".into();
        assert!(prepare(&r).is_err());
    }

    #[test]
    fn drc_report_is_summarised() {
        let text = r#"{"kicad_version":"10.0.0","coordinate_units":"mm",
          "violations":[
            {"type":"clearance","severity":"error","description":"Clearance violation","items":[{"uuid":"a","description":"Track [GND]","pos":{"x":1,"y":2}}]},
            {"type":"silk_overlap","severity":"warning","description":"Silk","items":[]},
            {"type":"clearance","severity":"error","description":"x","items":[],"excluded":true}],
          "unconnected_items":[{"type":"unconnected_items","severity":"error","description":"Missing connection","items":[]}],
          "schematic_parity":[]}"#;
        let r = parse_report("drc", text, &Listing::default()).unwrap();
        assert_eq!(r["errors"], 1);
        assert_eq!(r["warnings"], 1);
        assert_eq!(r["unconnected"]["count"], 1);
        assert_eq!(r["passed"], false);
        assert_eq!(
            r["violations"]["rows"][0],
            json!([
                ["Track [GND] @ 1, 2"],
                "Clearance violation",
                "error",
                "clearance"
            ])
        );
        assert!(r["summary"].as_str().unwrap().contains("1 excluded"));
    }

    #[test]
    fn report_lists_only_what_was_asked_for() {
        let item = |severity: &str, net: &str, x: i32| {
            json!({ "type": "clearance", "severity": severity, "description": "Too close",
                "items": [{ "description": format!("Track [{net}]"), "pos": { "x": x, "y": 1 } }] })
        };
        let text = json!({
            "violations": [item("warning", "A", 1), item("error", "A", 2), item("error", "B", 30)],
            "unconnected_items": [item("error", "A", 5), item("error", "B", 40)],
        })
        .to_string();
        let run = |show: &[&str], text_filter: &str, area, limit| {
            let listing = Listing {
                show: show.iter().map(|s| s.to_string()).collect(),
                select: Select::new(text_filter, area, limit),
            };
            let r = parse_report("drc", &text, &listing).unwrap();
            // The counts do not depend on what is listed.
            assert_eq!(
                (r["errors"].as_u64(), r["warnings"].as_u64()),
                (Some(2), Some(1))
            );
            assert_eq!(r["unconnected"]["count"], 2);
            r
        };
        let open = run(&["unconnected"], "", None, 1);
        assert!(open.get("violations").is_none());
        assert_eq!(open["unconnected"]["list"]["total"], 2);
        assert_eq!(open["unconnected"]["list"]["shown"], 1);
        // Errors come before warnings, so a short list keeps what matters.
        let first = run(&[], "", None, 1);
        assert_eq!(first["violations"]["rows"][0][2], "error");
        let errors = run(&["errors"], "[b]", None, 9);
        assert_eq!(errors["violations"]["total"], 1);
        assert!(errors["unconnected"].get("list").is_none());
        let near = run(&[], "", Some((0.0, 0.0, 10.0, 10.0)), 9);
        assert_eq!(near["violations"]["total"], 2);
        assert_eq!(near["unconnected"]["list"]["total"], 1);
    }

    #[test]
    fn erc_report_keeps_sheet_paths() {
        let text = r#"{"sheets":[{"path":"/","uuid_path":"/","violations":[]},
          {"path":"/Power/","uuid_path":"/a","violations":[{"type":"pin_not_connected","severity":"error","description":"Pin not connected","items":[]}]}]}"#;
        let r = parse_report("erc", text, &Listing::default()).unwrap();
        assert_eq!(r["errors"], 1);
        assert_eq!(r["violations"]["rows"][0][4], "/Power/");
    }

    #[test]
    fn missing_report_shows_stderr() {
        let p = Prepared {
            kind: "drc".into(),
            argv: vec![],
            report: Some("r".into()),
            output: None,
            notes: vec![],
        };
        let r = finish(&p, 3, "", "Failed to load board", None, &Listing::default());
        assert_eq!(r["passed"], false);
        assert_eq!(r["stderr"], "Failed to load board");
    }
}
