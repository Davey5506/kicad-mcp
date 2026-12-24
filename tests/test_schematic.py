"""Schematic tools through the server, with small libraries and no KiCad."""

import asyncio
import json
import shutil
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp import server as server_module
from kicad_mcp.link import Facts
from kicad_mcp.server import create_server

LIBRARIES = Path(__file__).parent / "fixtures" / "drawing"


class ClosedLink:
    """KiCad is installed but not running."""

    def collect(self):
        return Facts()

    def design_inputs(self):
        raise ConnectionError("Connection refused")

    def kicad_cli(self):
        return "kicad-cli"


def call(server, tool, **args):
    return asyncio.run(server.call_tool(tool, args))


@pytest.fixture
def server():
    return create_server(ClosedLink(), preload=False)


@pytest.fixture
def project(server, tmp_path):
    made = call(server, "create_schematic", name="amp", folder=str(tmp_path)).structured_content
    for f in LIBRARIES.iterdir():
        shutil.copy(f, tmp_path / "amp" / f.name)
    return made["project"]


DIVIDER = {
    "add": [
        {"lib_id": "parts:R", "reference": "R1", "value": "10k"},
        {"lib_id": "parts:R", "reference": "R2", "value": "10k"},
    ],
    "connect": [
        {"net": "+3V3", "pins": ["R1.1"], "power_flag": True},
        {"net": "OUT", "pins": ["R1.2", "R2.1"]},
        {"net": "GND", "pins": ["R2.2"], "power_flag": True},
    ],
}


def nets(server, project):
    out = call(server, "read_schematic", project=project).structured_content
    return {f"{p['reference']}.{number}": net for p in out["parts"] for number, _name, net in p["pins"]}


def test_symbols_are_found_and_described(server, project):
    found = call(server, "search_symbols", query="fixture regulator", project=project).structured_content
    assert "parts:Reg" in str(found)
    pins = call(server, "get_symbol", lib_id="parts:Reg", project=project).structured_content
    assert "VOUT" in str(pins) and "power_out" in str(pins)


def test_draw_read_and_undo(server, project):
    out = call(server, "edit_schematic", project=project, **DIVIDER).structured_content
    assert out["applied"] is True
    assert nets(server, project) == {"R1.1": "+3V3", "R1.2": "/OUT", "R2.1": "/OUT", "R2.2": "GND"}
    call(server, "undo_schematic_edit", project=project)
    assert nets(server, project) == {}


def test_dry_run_writes_nothing(server, project):
    before = Path(project).with_suffix(".kicad_sch").read_bytes()
    out = call(server, "edit_schematic", project=project, dry_run=True, **DIVIDER).structured_content
    assert out["applied"] is False
    assert Path(project).with_suffix(".kicad_sch").read_bytes() == before


def test_open_editor_and_existing_project_are_protected(server, project):
    sheet = Path(project).with_suffix(".kicad_sch")
    lock = sheet.with_name(f"~{sheet.name}.lck")
    lock.write_text("{}")
    with pytest.raises(ToolError, match="save it there"):
        call(server, "edit_schematic", project=project, **DIVIDER)
    out = call(server, "edit_schematic", project=project, saved_in_kicad=True, **DIVIDER)
    assert "Revert" in out.structured_content["next"]
    with pytest.raises(ToolError):
        call(server, "create_schematic", name="amp", folder=str(sheet.parent.parent))


def test_no_project_is_explained(server):
    with pytest.raises(ToolError, match="project"):
        call(server, "read_schematic")


def test_view_returns_a_picture(server, project, monkeypatch):
    def fake_run(argv, **kwargs):
        folder = Path(argv[argv.index("--output") + 1])
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "amp.svg").write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="297mm" height="210mm" viewBox="0 0 297 210">'
            '<rect x="50" y="50" width="60" height="30" fill="#000"/></svg>'
        )
        return server_module.subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(server_module.subprocess, "run", fake_run)
    out = call(server, "view_schematic", project=project)
    (picture,) = out.content
    assert picture.mime_type == "image/png" and len(picture.data) > 100


MODULE = """(footprint "MOD"
	(version 20260206)
	(layer "F.Cu")
	(descr "Radio module")
	(pad "1" smd rect (at -2 0) (size 1 0.5) (layers "F.Cu"))
	(pad "9" thru_hole circle (at 0 0) (size 0.6 0.6) (drill 0.2) (layers "*.Cu"))
)
"""


def test_footprint_tools_copy_into_the_project(server, project):
    folder = Path(project).parent
    source = folder.parent / "rf.pretty"
    source.mkdir()
    (source / "MOD.kicad_mod").write_text(MODULE)
    (folder / "fp-lib-table").write_text(
        f'(fp_lib_table (version 7) (lib (name "rf")(type "KiCad")(uri "{source.as_posix()}")(options "")(descr "")))'
    )
    rules = {"board": {"design_settings": {"rules": {"min_through_hole_diameter": 0.3}}}}
    Path(project).write_text(json.dumps(rules))

    found = call(server, "search_footprints", query="radio rf:mod", project=project).structured_content
    assert found["rows"][0][0] == "rf:MOD"
    shown = call(server, "get_footprint", footprint="rf:MOD", project=project).structured_content
    assert shown["holes_mm"] == {"0.2": 1} and "0.3 mm minimum" in shown["notes"][0]

    changes = [{"hole_mm": 0.2, "new_hole_mm": 0.3}]
    args = {"source": "rf:MOD", "name": "MOD_big", "changes": changes, "project": project}
    assert call(server, "copy_footprint", dry_run=True, **args).structured_content["applied"] is False
    assert not (folder / "amp.pretty").exists()
    made = call(server, "copy_footprint", **args).structured_content
    assert made["footprint"] == "amp:MOD_big" and made["notes"] == []
    assert "(drill 0.3)" in (folder / "amp.pretty" / "MOD_big.kicad_mod").read_text()
    with pytest.raises(ToolError, match="already has"):
        call(server, "copy_footprint", **args)

    # A part can use it, and a name that does not exist is pointed out.
    def add(reference, footprint):
        part = {"lib_id": "parts:R", "reference": reference, "footprint": footprint}
        return call(server, "edit_schematic", add=[part], project=project).structured_content

    assert not any("footprint" in w for w in add("R1", "amp:MOD_big")["warnings"])
    assert any("Close names: MOD_big" in w for w in add("R2", "amp:MOD")["warnings"])
