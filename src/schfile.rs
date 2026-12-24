//! Creates schematic projects and saves sheets safely: it notices when KiCad
//! has the schematic open, keeps a copy of what it replaces and can undo.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::sexpr::quote;

/// How many undo steps to keep per project.
const KEEP: usize = 50;

/// The schematic file format each KiCad version writes.
fn format_version(kicad: Option<(u32, u32)>) -> (u32, &'static str) {
    match kicad {
        Some((9, _)) => (20250114, "9.0"),
        _ => (20260306, "10.0"),
    }
}

/// Makes `name.kicad_pro` and an empty `name.kicad_sch` in `dir`.
/// Never replaces a schematic.
pub fn create(
    dir: &Path,
    name: &str,
    title: Option<&str>,
    paper: &str,
    kicad: Option<(u32, u32)>,
) -> Result<PathBuf, String> {
    let bad = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    if name.is_empty() || name.starts_with('.') || name.ends_with(['.', ' ']) || name.contains(bad)
    {
        return Err(format!("{name:?} cannot be used as a file name."));
    }
    if !["A5", "A4", "A3", "A2", "A1", "A0", "A", "B", "C", "D", "E"].contains(&paper) {
        return Err(format!(
            "Unknown paper size {paper:?}. Use A4, A3 or similar."
        ));
    }
    let sch = dir.join(format!("{name}.kicad_sch"));
    let pro = dir.join(format!("{name}.kicad_pro"));
    if sch.exists() {
        return Err(format!(
            "{} already exists. Use edit_schematic to change it.",
            sch.display()
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let id = uuid::Uuid::new_v4().to_string();
    let (version, generator_version) = format_version(kicad);
    let title = title
        .filter(|t| !t.is_empty())
        .map(|t| format!("\t(title_block\n\t\t(title {})\n\t)\n", quote(t)))
        .unwrap_or_default();
    let text = format!(
        "(kicad_sch\n\t(version {version})\n\t(generator \"kicad_mcp\")\n\t(generator_version {})\n\t(uuid {})\n\t(paper {})\n{title}\t(lib_symbols)\n\t(sheet_instances\n\t\t(path \"/\"\n\t\t\t(page \"1\")\n\t\t)\n\t)\n)\n",
        quote(generator_version),
        quote(&id),
        quote(paper),
    );
    write(&sch, &text)?;
    if !pro.exists() {
        // KiCad fills in every setting that is missing.
        let settings = json!({
            "meta": { "filename": format!("{name}.kicad_pro"), "version": 1 },
            "sheets": [[id, "Root"]],
        });
        write(&pro, &format!("{settings:#}\n"))?;
    }
    Ok(sch)
}

/// Replaces a file in one step, so a crash never leaves half a file.
pub(crate) fn write(path: &Path, text: &str) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".mcp-tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Could not write {}: {e}", path.display())
        })
}

/// True when KiCad's Schematic Editor has this schematic open. KiCad locks
/// the root sheet; a crash can leave the lock behind.
pub fn is_open(root: &Path) -> bool {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    root.with_file_name(format!("~{name}.lck")).exists()
}

fn undo_dir(root: &Path) -> PathBuf {
    let stem = root.file_stem().unwrap_or_default().to_string_lossy();
    // KiCad and this server both skip folders that end in -backups.
    root.with_file_name(format!("{stem}-backups"))
        .join("kicad-mcp")
}

fn steps(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut out: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let n = p
                .file_name()?
                .to_str()?
                .strip_suffix(".json")?
                .parse()
                .ok()?;
            Some((n, p))
        })
        .collect();
    out.sort();
    out
}

/// Saves a changed sheet and keeps the old text for `undo`.
pub fn save(
    root: &Path,
    sheet: &Path,
    before: &str,
    after: &str,
    what: &str,
) -> Result<(), String> {
    let now = std::fs::read_to_string(sheet)
        .map_err(|e| format!("Could not read {}: {e}", sheet.display()))?;
    if now != before {
        return Err(
            "The schematic file changed while the edit was being worked out. Try again.".into(),
        );
    }
    let dir = undo_dir(root);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let old = steps(&dir);
    let n = old.last().map_or(1, |s| s.0 + 1);
    let step = json!({
        "sheet": sheet.strip_prefix(root.parent().unwrap_or(Path::new(""))).unwrap_or(sheet),
        "summary": what,
        "before": before,
        "after": after,
    });
    write(&dir.join(format!("{n}.json")), &step.to_string())?;
    for (_, p) in old.iter().rev().skip(KEEP - 1) {
        let _ = std::fs::remove_file(p);
    }
    write(sheet, after)
}

/// Puts back the sheet from before the last edit, if it has not changed since.
pub fn undo(root: &Path) -> Result<Value, String> {
    let dir = undo_dir(root);
    let (_, path) = steps(&dir)
        .pop()
        .ok_or("There is no schematic edit to undo in this project.")?;
    let step: Value = std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
        .map_err(|e| format!("Could not read the undo copy {}: {e}", path.display()))?;
    let get = |k: &str| step[k].as_str().unwrap_or("").to_string();
    let sheet = root.parent().unwrap_or(Path::new("")).join(get("sheet"));
    let now = std::fs::read_to_string(&sheet)
        .map_err(|e| format!("Could not read {}: {e}", sheet.display()))?;
    if now != get("after") {
        return Err(format!(
            "{} was saved again after the last edit, so undoing would lose that work. The older text is in {}.",
            sheet.display(),
            path.display()
        ));
    }
    write(&sheet, &get("before"))?;
    let _ = std::fs::remove_file(&path);
    Ok(json!({
        "summary": format!("Undid: {}", get("summary")),
        "sheet": get("sheet"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kicad-schfile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn creates_once_and_never_replaces() {
        let d = tmp("create");
        let p = create(&d, "amp", Some("An \"amp\""), "A4", Some((10, 0))).unwrap();
        let s = crate::schematic::parse_sheet(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(
            (s.version.as_str(), s.title.as_str()),
            ("20260306", "An \"amp\"")
        );
        assert!(d.join("amp.kicad_pro").is_file());
        assert!(create(&d, "amp", None, "A4", None)
            .unwrap_err()
            .contains("already exists"));
        assert!(create(&d, "a/b", None, "A4", None).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn undo_goes_back_step_by_step_and_protects_later_work() {
        let d = tmp("undo");
        let p = create(&d, "x", None, "A4", None).unwrap();
        let t0 = std::fs::read_to_string(&p).unwrap();
        save(&p, &p, &t0, "one", "first").unwrap();
        save(&p, &p, "one", "two", "second").unwrap();
        assert!(save(&p, &p, "one", "three", "late").is_err());
        assert_eq!(undo(&p).unwrap()["summary"], "Undid: second");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one");
        std::fs::write(&p, "saved in KiCad").unwrap();
        assert!(undo(&p).unwrap_err().contains("lose that work"));
        std::fs::write(&p, "one").unwrap();
        undo(&p).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), t0);
        assert!(undo(&p).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sees_kicads_lock_file() {
        let d = tmp("lock");
        let p = create(&d, "x", None, "A4", None).unwrap();
        assert!(!is_open(&p));
        std::fs::write(d.join("~x.kicad_sch.lck"), "{}").unwrap();
        assert!(is_open(&p));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
