//! Finds a project's files and reads the whole design.

use std::path::{Path, PathBuf};

use crate::board::{self, Board};
use crate::design::{self, Design};
use crate::netlist;
use crate::source::{self, SheetSource, SourceKind};

/// Where the board data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSource {
    /// Text KiCad sent over IPC, so unsaved edits are included.
    Live,
    /// The `.kicad_pcb` file on disk.
    File,
    None,
}

impl BoardSource {
    pub fn as_str(self) -> &'static str {
        match self {
            BoardSource::Live => "live",
            BoardSource::File => "file",
            BoardSource::None => "none",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// The project folder or its `.kicad_pro` file, as KiCad reports it.
    pub project_path: Option<String>,
    pub project_name: Option<String>,
    /// File name of the open board, such as `demo.kicad_pcb`.
    pub board_filename: Option<String>,
    /// The board in `.kicad_pcb` format, from KiCad over IPC.
    pub board_text: Option<String>,
    /// KiCad 11 and newer: each schematic sheet's text, keyed by its file name
    /// relative to the project folder. The root sheet comes first.
    pub schematic_texts: Option<Vec<(String, String)>>,
}

pub struct Loaded {
    pub design: Design,
    pub project_file: Option<PathBuf>,
    pub schematic_file: Option<PathBuf>,
    pub board_file: Option<PathBuf>,
    pub board_source: BoardSource,
    pub schematic_source: SourceKind,
    pub problems: Vec<String>,
}

pub fn project_dir(inputs: &Inputs) -> Option<PathBuf> {
    let p = PathBuf::from(inputs.project_path.as_deref()?);
    if is_project_file(&p) {
        p.parent().map(Path::to_path_buf)
    } else {
        Some(p)
    }
}

fn is_project_file(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e == "kicad_pro" || e == "kicad_pcb" || e == "kicad_sch")
}

/// Candidate stems for the root schematic, best first.
fn stems(inputs: &Inputs) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = inputs.project_path.as_deref().map(Path::new) {
        if is_project_file(p) {
            out.extend(p.file_stem().map(|s| s.to_string_lossy().into_owned()));
        } else if inputs.project_name.is_none() {
            // A folder names its project through its one .kicad_pro file.
            let mut found = std::fs::read_dir(p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|e| e == "kicad_pro"));
            if let (Some(only), None) = (found.next(), found.next()) {
                out.extend(only.file_stem().map(|s| s.to_string_lossy().into_owned()));
            }
        }
    }
    out.extend(inputs.project_name.clone());
    if let Some(b) = inputs.board_filename.as_deref() {
        out.extend(
            Path::new(b)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned()),
        );
    }
    out.retain(|s| !s.is_empty());
    out.dedup();
    out
}

/// The project's name, from its files or from KiCad.
pub fn name(inputs: &Inputs) -> Option<String> {
    stems(inputs).into_iter().next()
}

pub fn locate(inputs: &Inputs, ext: &str) -> Option<PathBuf> {
    let dir = project_dir(inputs)?;
    for stem in stems(inputs) {
        let candidate = dir.join(format!("{stem}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    // A folder with exactly one such file is unambiguous.
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    (found.len() == 1).then(|| found.remove(0))
}

pub fn load(inputs: &Inputs) -> Loaded {
    let mut problems = Vec::new();

    let mut live = inputs.schematic_texts.as_ref().filter(|t| !t.is_empty());
    // Schematic IPC is new in KiCad 11. If every sheet came back with the same
    // text, KiCad sent the whole document for each, so trust the files.
    if let Some(t) = live {
        if t.len() > 1 && t.iter().all(|(_, text)| *text == t[0].1) {
            problems.push(
                "KiCad sent the same text for every schematic sheet, so the saved files were read instead.".to_string(),
            );
            live = None;
        }
    }
    // KiCad names the root sheet first; it may not be saved to disk yet.
    let schematic_file = locate(inputs, "kicad_sch").or_else(|| {
        let (root, _) = live?.first()?;
        Some(project_dir(inputs)?.join(source::normalize(root)))
    });
    let live_source = live.map(|t| source::Live::new(t.iter().cloned().collect()));
    let mut schematic_source = SourceKind::Files;
    let netlist = match &schematic_file {
        Some(path) => {
            let src: &dyn SheetSource = match &live_source {
                Some(l) => l,
                None => &source::Files,
            };
            let loaded = netlist::load_with(path, src);
            schematic_source = src.used();
            if let Some(l) = &live_source {
                let from_files = l.sheets_from_files();
                if !from_files.is_empty() {
                    problems.push(format!(
                        "KiCad did not send {}, so the saved file was read instead.",
                        from_files.join(", ")
                    ));
                }
            }
            match loaded {
                Ok(project) => Some(netlist::build(&project)),
                Err(e) => {
                    problems.push(format!("Could not read the schematic: {e}"));
                    None
                }
            }
        }
        None => {
            problems
                .push("Could not find the project's root schematic next to the board.".to_string());
            None
        }
    };

    let mut board_file = locate(inputs, "kicad_pcb");
    let (board, board_source) = match inputs.board_text.as_deref().map(board::parse_board) {
        Some(Ok(b)) => (b, BoardSource::Live),
        other => {
            if let Some(Err(e)) = other {
                problems.push(format!("Could not read the board KiCad sent: {e}"));
            }
            match board_file
                .as_ref()
                .map(|p| std::fs::read_to_string(p).map_err(|e| e.to_string()))
            {
                Some(Ok(text)) => match board::parse_board(&text) {
                    Ok(b) => {
                        problems.push(
                            "Read the board from its saved file, so unsaved changes in KiCad are not included.".to_string(),
                        );
                        (b, BoardSource::File)
                    }
                    Err(e) => {
                        problems.push(format!("Could not read the board file: {e}"));
                        (Board::default(), BoardSource::None)
                    }
                },
                Some(Err(e)) => {
                    problems.push(format!("Could not read the board file: {e}"));
                    (Board::default(), BoardSource::None)
                }
                None => {
                    problems.push("No board was available.".to_string());
                    board_file = None;
                    (Board::default(), BoardSource::None)
                }
            }
        }
    };

    Loaded {
        design: design::build(netlist, board),
        project_file: locate(inputs, "kicad_pro"),
        schematic_file,
        board_file,
        board_source,
        schematic_source,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_by_project_name_or_single_file() {
        let dir = std::env::temp_dir().join(format!("kicad-core-locate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("demo.kicad_sch"), "(kicad_sch)").unwrap();
        std::fs::write(dir.join("other.kicad_sch"), "(kicad_sch)").unwrap();
        std::fs::write(dir.join("only.kicad_pcb"), "(kicad_pcb)").unwrap();
        let inputs = Inputs {
            project_path: Some(dir.to_string_lossy().into_owned()),
            project_name: Some("demo".into()),
            ..Default::default()
        };
        assert_eq!(
            locate(&inputs, "kicad_sch"),
            Some(dir.join("demo.kicad_sch"))
        );
        assert_eq!(
            locate(&inputs, "kicad_pcb"),
            Some(dir.join("only.kicad_pcb"))
        );
        let pro = Inputs {
            project_path: Some(dir.join("other.kicad_pro").to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert_eq!(locate(&pro, "kicad_sch"), Some(dir.join("other.kicad_sch")));
        // A folder with several sheets goes by its project file.
        std::fs::write(dir.join("other.kicad_pro"), "{}").unwrap();
        let folder = Inputs {
            project_path: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert_eq!(
            locate(&folder, "kicad_sch"),
            Some(dir.join("other.kicad_sch"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
