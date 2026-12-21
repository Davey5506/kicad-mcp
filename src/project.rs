//! Finds a project's files and reads the whole design.

use std::path::{Path, PathBuf};

use crate::board::{self, Board};
use crate::design::{self, Design};
use crate::netlist;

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
}

pub struct Loaded {
    pub design: Design,
    pub schematic_file: Option<PathBuf>,
    pub board_file: Option<PathBuf>,
    pub board_source: BoardSource,
    pub problems: Vec<String>,
}

pub fn project_dir(inputs: &Inputs) -> Option<PathBuf> {
    let p = PathBuf::from(inputs.project_path.as_deref()?);
    if p.extension()
        .is_some_and(|e| e == "kicad_pro" || e == "kicad_pcb" || e == "kicad_sch")
    {
        p.parent().map(Path::to_path_buf)
    } else {
        Some(p)
    }
}

/// Candidate stems for the root schematic, best first.
fn stems(inputs: &Inputs) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = inputs.project_path.as_deref().map(Path::new) {
        if p.extension().is_some() {
            out.extend(p.file_stem().map(|s| s.to_string_lossy().into_owned()));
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

    let schematic_file = locate(inputs, "kicad_sch");
    let netlist = match &schematic_file {
        Some(path) => match netlist::load(path) {
            Ok(project) => Some(netlist::build(&project)),
            Err(e) => {
                problems.push(format!("Could not read the schematic: {e}"));
                None
            }
        },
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
        schematic_file,
        board_file,
        board_source,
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
