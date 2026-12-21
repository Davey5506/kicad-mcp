//! Where the schematic text comes from. KiCad 9 and 10 can only give us the
//! saved `.kicad_sch` files. KiCad 11 can send each sheet over IPC, unsaved
//! edits included. The netlist reader works through this trait and does not
//! care which.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

/// Gives the text of one schematic sheet file.
pub trait SheetSource {
    /// `name` is the file as the parent sheet names it, relative to the
    /// root schematic's folder `dir`.
    fn read(&self, dir: &Path, name: &str) -> Result<String, String>;

    /// Which source the sheets actually came from, once reading is done.
    fn used(&self) -> SourceKind;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Files,
    Live,
    /// Some sheets live, some from files (KiCad did not send them all).
    Mixed,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Files => "files",
            SourceKind::Live => "live",
            SourceKind::Mixed => "live and files",
        }
    }
}

/// The saved files on disk.
pub struct Files;

impl SheetSource for Files {
    fn read(&self, dir: &Path, name: &str) -> Result<String, String> {
        let path = dir.join(name);
        std::fs::read_to_string(&path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))
    }

    fn used(&self) -> SourceKind {
        SourceKind::Files
    }
}

/// Sheets KiCad sent over IPC, keyed by file name. Sheets it did not send
/// are read from disk, and `used` says so.
pub struct Live {
    texts: HashMap<String, String>,
    by_base: HashMap<String, Option<String>>,
    from_files: RefCell<Vec<String>>,
    from_live: RefCell<usize>,
}

/// Puts sheet file names in one form: forward slashes, no leading `./`.
pub fn normalize(name: &str) -> String {
    let mut n = name.replace('\\', "/");
    while let Some(rest) = n.strip_prefix("./") {
        n = rest.to_string();
    }
    n
}

fn base(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

impl Live {
    pub fn new(texts: HashMap<String, String>) -> Live {
        let texts: HashMap<String, String> =
            texts.into_iter().map(|(k, v)| (normalize(&k), v)).collect();
        // KiCad may name a sheet by a different relative path than its parent
        // does. A bare file name is safe to match when only one sheet has it.
        let mut by_base: HashMap<String, Option<String>> = HashMap::new();
        for k in texts.keys() {
            by_base
                .entry(base(k).to_string())
                .and_modify(|v| *v = None)
                .or_insert_with(|| Some(k.clone()));
        }
        Live {
            texts,
            by_base,
            from_files: RefCell::default(),
            from_live: RefCell::default(),
        }
    }

    fn find(&self, name: &str) -> Option<&String> {
        let n = normalize(name);
        self.texts.get(&n).or_else(|| {
            let key = self.by_base.get(base(&n))?.as_ref()?;
            self.texts.get(key)
        })
    }

    /// Sheets that had to come from disk.
    pub fn sheets_from_files(&self) -> Vec<String> {
        self.from_files.borrow().clone()
    }
}

impl SheetSource for Live {
    fn read(&self, dir: &Path, name: &str) -> Result<String, String> {
        if let Some(t) = self.find(name) {
            *self.from_live.borrow_mut() += 1;
            return Ok(t.clone());
        }
        self.from_files.borrow_mut().push(name.to_string());
        Files.read(dir, name)
    }

    fn used(&self) -> SourceKind {
        match (
            *self.from_live.borrow() > 0,
            self.from_files.borrow().is_empty(),
        ) {
            (true, true) => SourceKind::Live,
            (true, false) => SourceKind::Mixed,
            (false, _) => SourceKind::Files,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_matches_paths_and_falls_back_to_files() {
        let dir = std::env::temp_dir().join(format!("kicad-mcp-src-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("disk.kicad_sch"), "on disk").unwrap();
        let live = Live::new(HashMap::from([
            ("root.kicad_sch".to_string(), "root".to_string()),
            ("sub\\power.kicad_sch".to_string(), "power".to_string()),
        ]));
        assert_eq!(live.read(&dir, "./root.kicad_sch").unwrap(), "root");
        assert_eq!(live.read(&dir, "sub/power.kicad_sch").unwrap(), "power");
        assert_eq!(live.used(), SourceKind::Live);
        // Named by another relative path, found by its unique file name.
        assert_eq!(
            live.read(&dir, "../proj/sub/power.kicad_sch").unwrap(),
            "power"
        );
        assert_eq!(live.read(&dir, "disk.kicad_sch").unwrap(), "on disk");
        assert_eq!(live.used(), SourceKind::Mixed);
        assert_eq!(live.sheets_from_files(), vec!["disk.kicad_sch"]);
        assert!(live.read(&dir, "missing.kicad_sch").is_err());
    }

    #[test]
    fn ambiguous_file_names_are_not_guessed() {
        let live = Live::new(HashMap::from([
            ("a/x.kicad_sch".to_string(), "a".to_string()),
            ("b/x.kicad_sch".to_string(), "b".to_string()),
        ]));
        assert!(live.find("c/x.kicad_sch").is_none());
        assert_eq!(live.find("b/x.kicad_sch").unwrap(), "b");
    }
}
