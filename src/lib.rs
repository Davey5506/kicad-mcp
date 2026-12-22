//! Rust core of the KiCad MCP server, exposed to Python as `kicad_mcp._core`.
//!
//! All decisions and computation live here. The Python layer only moves data
//! between Claude, KiCad and this module.

pub mod board;
pub mod bus;
pub mod checks;
pub mod compat;
pub mod design;
pub mod edit;
pub mod install;
pub mod netlist;
pub mod project;
pub mod schematic;
pub mod sexpr;
pub mod source;
pub mod status;
pub mod views;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use compat::Version;

type VersionTuple = (u32, u32, u32);

/// Builds a status report from the facts the Python layer collected.
#[pyfunction]
#[pyo3(signature = (
    *,
    error = None,
    kicad_version = None,
    kicad_version_text = None,
    client_api_version = None,
    project_name = None,
    project_path = None,
    boards = Vec::new(),
    schematics = Vec::new(),
))]
#[allow(clippy::too_many_arguments)]
fn build_status<'py>(
    py: Python<'py>,
    error: Option<String>,
    kicad_version: Option<VersionTuple>,
    kicad_version_text: Option<String>,
    client_api_version: Option<VersionTuple>,
    project_name: Option<String>,
    project_path: Option<String>,
    boards: Vec<String>,
    schematics: Vec<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let to_v = |(a, b, c): VersionTuple| Version::new(a, b, c);
    let facts = status::Facts {
        error,
        kicad_version: kicad_version.map(|t| {
            let v = to_v(t);
            (v, kicad_version_text.unwrap_or_else(|| v.to_string()))
        }),
        client_api_version: client_api_version.map(to_v),
        project_name,
        project_path,
        boards,
        schematics,
    };
    let s = status::build(facts);

    let out = PyDict::new(py);
    out.set_item("connected", s.connected)?;
    out.set_item("ready", s.ready)?;
    out.set_item("summary", s.summary)?;
    out.set_item("kicad_version", s.kicad_version)?;
    match s.compatibility {
        Some(c) => {
            let d = PyDict::new(py);
            d.set_item("supported", c.supported)?;
            d.set_item("live_board", c.live_board)?;
            d.set_item("schematic_source", c.schematic_source.as_str())?;
            d.set_item("notes", c.notes)?;
            out.set_item("compatibility", d)?;
        }
        None => out.set_item("compatibility", py.None())?,
    }
    out.set_item("project_name", s.project_name)?;
    out.set_item("project_path", s.project_path)?;
    out.set_item("boards", s.boards)?;
    out.set_item("schematics", s.schematics)?;
    out.set_item("issues", s.issues)?;
    out.set_item("core_version", env!("CARGO_PKG_VERSION"))?;
    Ok(out)
}

/// A design read from the schematic files and the board. Views come back as
/// JSON text for the Python layer to pass on unchanged.
#[pyclass(name = "Design", frozen)]
struct PyDesign {
    loaded: project::Loaded,
}

#[pymethods]
impl PyDesign {
    fn summary(&self) -> String {
        views::summary(&self.loaded).to_string()
    }

    fn component(&self, reference: &str) -> Option<String> {
        views::component(&self.loaded.design, reference).map(|v| v.to_string())
    }

    fn net(&self, name: &str) -> Option<String> {
        views::net(&self.loaded.design, name).map(|v| v.to_string())
    }

    #[pyo3(signature = (filter = "", limit = 200))]
    fn list_components(&self, filter: &str, limit: usize) -> String {
        views::list_components(&self.loaded.design, filter, limit).to_string()
    }

    #[pyo3(signature = (filter = "", limit = 200))]
    fn list_nets(&self, filter: &str, limit: usize) -> String {
        views::list_nets(&self.loaded.design, filter, limit).to_string()
    }

    /// Plans an edit against the board this design was read from. Takes and
    /// returns JSON; see `edit::plan`.
    fn plan_edit(&self, request: &str) -> String {
        match serde_json::from_str::<serde_json::Value>(request) {
            Ok(r) => edit::plan(&self.loaded.design.board, &r).to_json().to_string(),
            Err(e) => serde_json::json!({"ok": false, "errors": [format!("Bad request: {e}")], "ops": [], "warnings": []}).to_string(),
        }
    }

    #[pyo3(signature = (severity = None))]
    fn findings(&self, severity: Option<&str>) -> String {
        views::findings(&self.loaded.design, severity).to_string()
    }
}

/// Reads the schematic from disk and the board from `board_text` (sent by
/// KiCad) or else from disk. Releases the GIL while it works.
#[pyfunction]
#[pyo3(signature = (*, project_path = None, project_name = None, board_filename = None, board_text = None, schematic_texts = None))]
fn read_design(
    py: Python<'_>,
    project_path: Option<String>,
    project_name: Option<String>,
    board_filename: Option<String>,
    board_text: Option<String>,
    schematic_texts: Option<Vec<(String, String)>>,
) -> PyDesign {
    let inputs = project::Inputs {
        project_path,
        project_name,
        board_filename,
        board_text,
        schematic_texts,
    };
    let loaded = py.detach(|| project::load(&inputs));
    PyDesign { loaded }
}

/// Stages the board and returns the kicad-cli command for a check or export,
/// as JSON. Raises ValueError when the request cannot run.
#[pyfunction]
#[pyo3(signature = (*, kind, work_dir, cli, project_path = None, project_name = None, board_filename = None, board_text = None, schematic_texts = None, output_dir = None, schematic_parity = true))]
#[allow(clippy::too_many_arguments)]
fn prepare_check(
    py: Python<'_>,
    kind: String,
    work_dir: String,
    cli: String,
    project_path: Option<String>,
    project_name: Option<String>,
    board_filename: Option<String>,
    board_text: Option<String>,
    schematic_texts: Option<Vec<(String, String)>>,
    output_dir: Option<String>,
    schematic_parity: bool,
) -> PyResult<String> {
    let req = checks::Request {
        kind,
        inputs: project::Inputs {
            project_path,
            project_name,
            board_filename,
            board_text,
            schematic_texts,
        },
        work_dir: work_dir.into(),
        output_dir,
        schematic_parity,
        cli,
    };
    py.detach(|| checks::prepare(&req))
        .map(|p| p.to_json().to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

/// Reads the result of a kicad-cli run started from `prepare_check`.
#[pyfunction]
#[pyo3(signature = (prepared, *, exit_code, stdout = String::new(), stderr = String::new(), report_text = None))]
fn finish_check(
    prepared: &str,
    exit_code: i32,
    stdout: String,
    stderr: String,
    report_text: Option<String>,
) -> String {
    let v = serde_json::from_str(prepared).unwrap_or_default();
    checks::finish(
        &checks::Prepared::from_json(&v),
        exit_code,
        &stdout,
        &stderr,
        report_text.as_deref(),
    )
    .to_string()
}

/// Where Claude Desktop keeps its config on this machine.
#[pyfunction]
#[pyo3(signature = (*, platform, appdata = None, home = None, store_packages = Vec::new()))]
fn claude_config_path(
    platform: String,
    appdata: Option<String>,
    home: Option<String>,
    store_packages: Vec<String>,
) -> PyResult<String> {
    let m = install::Machine {
        platform,
        appdata,
        home,
        store_packages,
    };
    install::config_path(&m).map_err(pyo3::exceptions::PyValueError::new_err)
}

/// The Python that Claude Desktop should start the server with.
#[pyfunction]
fn server_python(executable: &str) -> String {
    install::server_python(executable)
}

/// Adds the server to Claude Desktop config text. Returns (new text, replaced).
#[pyfunction]
#[pyo3(signature = (existing, *, name, command, args))]
fn merge_claude_config(
    existing: Option<&str>,
    name: &str,
    command: &str,
    args: Vec<String>,
) -> PyResult<(String, bool)> {
    install::merge(existing, name, command, &args).map_err(pyo3::exceptions::PyValueError::new_err)
}

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(build_status, m)?)?;
    m.add_function(wrap_pyfunction!(read_design, m)?)?;
    m.add_function(wrap_pyfunction!(prepare_check, m)?)?;
    m.add_function(wrap_pyfunction!(finish_check, m)?)?;
    m.add_function(wrap_pyfunction!(claude_config_path, m)?)?;
    m.add_function(wrap_pyfunction!(server_python, m)?)?;
    m.add_function(wrap_pyfunction!(merge_claude_config, m)?)?;
    m.add_class::<PyDesign>()?;
    Ok(())
}
