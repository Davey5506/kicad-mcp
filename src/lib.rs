//! Rust core of the KiCad MCP server, exposed to Python as `kicad_mcp._core`.
//!
//! All decisions and computation live here. The Python layer only moves data
//! between Claude, KiCad and this module.

pub mod compat;
pub mod status;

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

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(build_status, m)?)?;
    Ok(())
}
