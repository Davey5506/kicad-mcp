//! Rust core of the KiCad MCP server, exposed to Python as `kicad_mcp._core`.
//!
//! All decisions and computation live here. The Python layer only moves data
//! between Claude, KiCad and this module.

pub mod blocks;
pub mod board;
pub mod bus;
pub mod checks;
pub mod compat;
pub mod courtyard;
pub mod design;
pub mod draw;
pub mod edit;
pub mod footlib;
pub mod install;
pub mod labels;
pub mod netlist;
pub mod outline;
pub mod place;
pub mod project;
pub mod route;
pub mod router;
pub mod rules;
pub mod scene;
pub mod schematic;
pub mod schfile;
pub mod schtools;
pub mod sexpr;
pub mod shape;
pub mod source;
pub mod status;
pub mod symlib;
pub mod table;
pub mod tracks;
pub mod views;
pub mod zone;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use compat::Version;
use table::Select;

type VersionTuple = (u32, u32, u32);
/// Two corners of a part of the board, in mm.
type Area = (f64, f64, f64, f64);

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
    running = None,
    installed = None,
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
    running: Option<String>,
    installed: Option<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let connector = running.clone();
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
        running,
        installed,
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
    out.set_item("connector_version", connector)?;
    out.set_item("core_version", env!("CARGO_PKG_VERSION"))?;
    Ok(out)
}

/// What to tell the user when the running server is not the installed one.
#[pyfunction]
#[pyo3(signature = (running, installed))]
fn outdated(running: Option<String>, installed: Option<String>) -> Option<String> {
    status::outdated(running.as_deref(), installed.as_deref())
}

#[pyfunction]
fn turn_nm(x: i64, y: i64, center_x: i64, center_y: i64, degrees: f64) -> (i64, i64) {
    board::turn_nm((x, y), (center_x, center_y), degrees)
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

    #[pyo3(signature = (reference, filter = "", limit = 200))]
    fn component(&self, reference: &str, filter: &str, limit: usize) -> Option<String> {
        let pins = Select::new(filter, None, limit);
        views::component(&self.loaded.design, reference, &pins).map(|v| v.to_string())
    }

    #[pyo3(signature = (name, filter = "", area = None, limit = 100))]
    fn net(&self, name: &str, filter: &str, area: Option<Area>, limit: usize) -> Option<String> {
        let pads = Select::new(filter, area, limit);
        views::net(&self.loaded.design, name, &pads).map(|v| v.to_string())
    }

    #[pyo3(signature = (filter = "", area = None, limit = 100))]
    fn list_components(&self, filter: &str, area: Option<Area>, limit: usize) -> String {
        let select = Select::new(filter, area, limit);
        views::list_components(&self.loaded.design, &select).to_string()
    }

    #[pyo3(signature = (filter = "", area = None, unrouted = false, limit = 100))]
    fn list_nets(&self, filter: &str, area: Option<Area>, unrouted: bool, limit: usize) -> String {
        let select = Select::new(filter, area, limit);
        views::list_nets(&self.loaded.design, &select, unrouted).to_string()
    }

    #[pyo3(signature = (saved_in_kicad = false, limit = 50))]
    fn board_updates(&self, saved_in_kicad: bool, limit: usize) -> Option<String> {
        views::board_updates(&self.loaded, saved_in_kicad, limit).map(|v| v.to_string())
    }

    #[pyo3(signature = (net = None, area = None, limit = 50))]
    fn list_zones(&self, net: Option<&str>, area: Option<Area>, limit: usize) -> String {
        let select = Select::new("", area, limit);
        zone::list(&self.loaded.design.board, net, &select).to_string()
    }

    /// The project's design rules. `live` is what KiCad says about `nets`, as JSON.
    #[pyo3(signature = (nets = Vec::new(), live = None, filter = "", limit = 50))]
    fn design_rules(
        &self,
        nets: Vec<String>,
        live: Option<&str>,
        filter: &str,
        limit: usize,
    ) -> String {
        let live = live.and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        let select = Select::new(filter, None, limit);
        rules::Rules::load(self.loaded.project_file.as_deref())
            .view(&nets, live.as_ref(), &select)
            .to_string()
    }

    /// Plans an edit against the board this design was read from. Takes and
    /// returns JSON; see `edit::plan`.
    fn plan_edit(&self, request: &str) -> String {
        match serde_json::from_str::<serde_json::Value>(request) {
            Ok(r) if r["kind"] == "outline" => {
                let rules = rules::Rules::load(self.loaded.project_file.as_deref());
                outline::plan(
                    &self.loaded.design.board,
                    &rules,
                    self.loaded.board_source == project::BoardSource::Live,
                    &r,
                )
                    .to_json()
                    .to_string()
            }
            Ok(r) => edit::plan(&self.loaded.design.board, &r).to_json().to_string(),
            Err(e) => serde_json::json!({"ok": false, "errors": [format!("Bad request: {e}")], "ops": [], "warnings": []}).to_string(),
        }
    }

    #[pyo3(signature = (severity = None, filter = "", limit = 50))]
    fn findings(&self, severity: Option<&str>, filter: &str, limit: usize) -> String {
        let select = Select::new(filter, None, limit);
        views::findings(&self.loaded.design, severity, &select).to_string()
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
#[pyo3(signature = (*, kind, work_dir, cli, project_path = None, project_name = None, board_filename = None, board_text = None, schematic_texts = None, output_dir = None, schematic_parity = true, sheet = None, refill_zones_for = None))]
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
    sheet: Option<String>,
    refill_zones_for: Option<VersionTuple>,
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
        sheet,
        refill_zones_for,
    };
    py.detach(|| checks::prepare(&req))
        .map(|p| p.to_json().to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

/// Reads the result of a kicad-cli run started from `prepare_check`.
#[pyfunction]
#[pyo3(signature = (prepared, *, exit_code, stdout = String::new(), stderr = String::new(), report_text = None, show = Vec::new(), filter = "", area = None, limit = None))]
#[allow(clippy::too_many_arguments)]
fn finish_check(
    prepared: &str,
    exit_code: i32,
    stdout: String,
    stderr: String,
    report_text: Option<String>,
    show: Vec<String>,
    filter: &str,
    area: Option<Area>,
    limit: Option<usize>,
) -> String {
    let v = serde_json::from_str(prepared).unwrap_or_default();
    let limit = limit.unwrap_or(checks::LIST_LIMIT);
    let listing = checks::Listing {
        show,
        select: Select::new(filter, area, limit),
    };
    checks::finish(
        &checks::Prepared::from_json(&v),
        exit_code,
        &stdout,
        &stderr,
        report_text.as_deref(),
        &listing,
    )
    .to_string()
}

/// The schematic tools for one project. Requests and answers are JSON text;
/// ValueError carries what to tell the user.
#[pyclass(name = "Schematic", frozen)]
struct PySchematic {
    context: schtools::Context,
}

fn answer(r: Result<serde_json::Value, String>) -> PyResult<String> {
    r.map(|v| v.to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

#[pymethods]
impl PySchematic {
    #[new]
    #[pyo3(signature = (*, project_path = None, project_name = None, board_filename = None, cli = None, kicad_version = None))]
    fn new(
        project_path: Option<String>,
        project_name: Option<String>,
        board_filename: Option<String>,
        cli: Option<String>,
        kicad_version: Option<VersionTuple>,
    ) -> PySchematic {
        PySchematic {
            context: schtools::Context {
                machine: symlib::Machine::current(cli, kicad_version.map(|v| (v.0, v.1))),
                inputs: project::Inputs {
                    project_path,
                    project_name,
                    board_filename,
                    ..Default::default()
                },
            },
        }
    }

    fn search(&self, py: Python<'_>, query: &str, limit: usize) -> String {
        py.detach(|| self.context.search(query, limit)).to_string()
    }

    fn symbol(&self, py: Python<'_>, lib_id: &str) -> PyResult<String> {
        answer(py.detach(|| self.context.symbol(lib_id)))
    }

    fn search_footprints(&self, py: Python<'_>, query: &str, limit: usize) -> String {
        py.detach(|| self.context.search_footprints(query, limit))
            .to_string()
    }

    fn footprint(&self, py: Python<'_>, footprint: &str, limit: usize) -> PyResult<String> {
        answer(py.detach(|| self.context.footprint(footprint, limit)))
    }

    fn copy_footprint(&self, py: Python<'_>, request: &str, dry_run: bool) -> PyResult<String> {
        let request = serde_json::from_str(request)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(format!("Bad request: {e}")))?;
        answer(py.detach(|| self.context.copy_footprint(&request, dry_run)))
    }

    #[pyo3(signature = (*, name = None, folder = None, title = None, paper = "A4"))]
    fn create(
        &self,
        name: Option<&str>,
        folder: Option<&str>,
        title: Option<&str>,
        paper: &str,
    ) -> PyResult<String> {
        answer(self.context.create(name, folder, title, paper))
    }

    fn edit(&self, py: Python<'_>, request: &str, dry_run: bool, saved: bool) -> PyResult<String> {
        let request = serde_json::from_str(request)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(format!("Bad request: {e}")))?;
        answer(py.detach(|| self.context.edit(&request, dry_run, saved)))
    }

    fn undo(&self, saved: bool) -> PyResult<String> {
        answer(self.context.undo(saved))
    }

    #[pyo3(signature = (sheet = None, references = Vec::new()))]
    fn read(
        &self,
        py: Python<'_>,
        sheet: Option<&str>,
        references: Vec<String>,
    ) -> PyResult<String> {
        answer(py.detach(|| self.context.read(sheet, &references)))
    }
}

/// A kicad-cli that exists: `named`, or one in KiCad's usual places.
#[pyfunction]
#[pyo3(signature = (named = None))]
fn find_kicad_cli(named: Option<String>) -> Option<String> {
    symlib::Machine::current(named, None)
        .find_cli()
        .map(|p| p.display().to_string())
}

/// Draws the SVG that `prepare_check(kind="svg")` made KiCad write, as PNG.
#[pyfunction]
fn svg_to_png(py: Python<'_>, svg: &str, width: u32) -> PyResult<Vec<u8>> {
    py.detach(|| schtools::picture(svg, width))
        .map_err(pyo3::exceptions::PyValueError::new_err)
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

/// Runs the autorouter's logic. Requests and answers are JSON text; ValueError
/// carries what to tell the user.
#[pyfunction]
fn router_install_plan(home: &str, platform: &str, machine: &str) -> PyResult<String> {
    router::install_plan(home, platform, machine)
        .map(|v| v.to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

/// Stages a copy of the live board and returns the router's command as JSON.
#[pyfunction]
#[pyo3(signature = (*, work_dir, home, platform, replace_existing, project_path = None, project_name = None, board_filename = None, board_text = None, schematic_texts = None))]
#[allow(clippy::too_many_arguments)]
fn router_prepare(
    py: Python<'_>,
    work_dir: String,
    home: String,
    platform: String,
    replace_existing: bool,
    project_path: Option<String>,
    project_name: Option<String>,
    board_filename: Option<String>,
    board_text: Option<String>,
    schematic_texts: Option<Vec<(String, String)>>,
) -> PyResult<String> {
    let inputs = project::Inputs {
        project_path,
        project_name,
        board_filename,
        board_text,
        schematic_texts,
    };
    py.detach(|| {
        router::prepare(
            &inputs,
            work_dir.as_ref(),
            &home,
            &platform,
            replace_existing,
        )
    })
    .map(|v| v.to_string())
    .map_err(pyo3::exceptions::PyValueError::new_err)
}

#[pyfunction]
fn router_progress(log: &str) -> String {
    router::progress(log).to_string()
}

/// Plans the edit that brings the routed copy's copper to the live board.
#[pyfunction]
fn router_plan(py: Python<'_>, started: &str, live: &str, routed: &str) -> PyResult<String> {
    py.detach(|| router::plan(started, live, routed))
        .map(|p| p.to_json().to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

/// Compares two `finish_check` results, from before and after routing.
#[pyfunction]
fn router_verdict(before: &str, after: &str) -> String {
    let read = |t: &str| serde_json::from_str(t).unwrap_or_default();
    router::verdict(&read(before), &read(after)).to_string()
}

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(outdated, m)?)?;
    m.add_function(wrap_pyfunction!(build_status, m)?)?;
    m.add_function(wrap_pyfunction!(read_design, m)?)?;
    m.add_function(wrap_pyfunction!(prepare_check, m)?)?;
    m.add_function(wrap_pyfunction!(finish_check, m)?)?;
    m.add_function(wrap_pyfunction!(claude_config_path, m)?)?;
    m.add_function(wrap_pyfunction!(server_python, m)?)?;
    m.add_function(wrap_pyfunction!(merge_claude_config, m)?)?;
    m.add_function(wrap_pyfunction!(find_kicad_cli, m)?)?;
    m.add_function(wrap_pyfunction!(svg_to_png, m)?)?;
    m.add_function(wrap_pyfunction!(router_install_plan, m)?)?;
    m.add_function(wrap_pyfunction!(router_prepare, m)?)?;
    m.add_function(wrap_pyfunction!(router_progress, m)?)?;
    m.add_function(wrap_pyfunction!(router_plan, m)?)?;
    m.add_function(wrap_pyfunction!(router_verdict, m)?)?;
    m.add_function(wrap_pyfunction!(turn_nm, m)?)?;
    m.add_class::<PyDesign>()?;
    m.add_class::<PySchematic>()?;
    Ok(())
}
