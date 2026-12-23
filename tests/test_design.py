import asyncio
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp.link import DesignInputs, Facts
from kicad_mcp.server import create_server

FIXTURE = Path(__file__).parent / "fixtures" / "divider"


class FixtureLink:
    """Stands in for KiCad: the board text comes from the fixture file, as KiCad would send it."""

    def __init__(self, live: bool = True) -> None:
        self.live = live
        self.calls = 0

    def collect(self) -> Facts:
        return Facts(kicad_version=(10, 0, 4), boards=["divider.kicad_pcb"])

    def design_inputs(self) -> DesignInputs:
        self.calls += 1
        return DesignInputs(
            project_path=str(FIXTURE),
            project_name="divider",
            board_filename="divider.kicad_pcb",
            board_text=(FIXTURE / "divider.kicad_pcb").read_text() if self.live else None,
        )


class DownLink(FixtureLink):
    def design_inputs(self) -> DesignInputs:
        raise ConnectionError("Connection refused")


def call(server, tool, **args):
    result = asyncio.run(server.call_tool(tool, args))
    return result


def rows(table):
    """The rows as dicts, with what every row shares filled back in."""
    shared = table.get("every_row", {})
    return [shared | dict(zip(table["columns"], row)) for row in table.get("rows", [])]


def test_snapshot_summarizes_schematic_and_live_board():
    server = create_server(FixtureLink(), preload=False)
    out = call(server, "design_snapshot").structured_content
    assert out["files"]["board_source"] == "live"
    assert out["schematic"]["components"] == 3
    assert out["schematic"]["sheets"] == 2
    assert out["board"]["outline_mm"]["width"] == 25
    assert out["board"]["copper_layers"] == ["F.Cu", "B.Cu"]
    assert out["parts_by_kind"] == {"R": 3}
    assert out["checks"]["warnings"] == 1
    assert "R2" in out["checks"]["top"][0]["message"]


def test_snapshot_is_cached_until_refresh():
    link = FixtureLink()
    server = create_server(link, preload=False)
    call(server, "design_snapshot")
    call(server, "list_nets")
    assert link.calls == 1
    call(server, "design_snapshot", refresh=True)
    assert link.calls == 2


def test_falls_back_to_saved_board():
    server = create_server(FixtureLink(live=False), preload=False)
    out = call(server, "design_snapshot").structured_content
    assert out["files"]["board_source"] == "file"
    assert any("unsaved" in p for p in out["problems"])


def test_component_and_net_details():
    server = create_server(FixtureLink(), preload=False)
    r3 = call(server, "get_component", reference="r3").structured_content
    assert r3["schematic"]["sheet"] == "/sub/"
    assert r3["board"]["x_mm"] == 114
    # Pads sit 0.8 mm either side of a part turned by 90 degrees; sizes follow the board's axes.
    assert [(p["pin"], p["net"], p["x_mm"], p["y_mm"]) for p in rows(r3["pins"])] == [
        ("1", "/MID", 114, 104.8),
        ("2", "GND", 114, 103.2),
    ]
    assert r3["pins"]["every_row"]["width_mm"] == 0.95
    assert r3["pins"]["every_row"]["layers"] == "F.Cu"
    only = call(server, "get_component", reference="R3", filter="gnd").structured_content
    assert [p["pin"] for p in rows(only["pins"])] == ["2"]
    mid = call(server, "get_net", name="/MID").structured_content
    assert [(p["pad"], p["x_mm"], p["y_mm"]) for p in rows(mid["pads"])] == [
        ("R1.2", 110, 99.2),
        ("R2.1", 110, 104.8),
        ("R3.1", 114, 104.8),
    ]
    assert mid["tracks"] == 1
    near = call(server, "get_net", name="/MID", area=[116, 110, 112, 100]).structured_content
    assert [p["pad"] for p in rows(near["pads"])] == ["R3.1"]
    gnd = call(server, "get_net", name="GND").structured_content
    assert gnd["zone_layers"] == ["B.Cu"]


def test_reported_pad_position_takes_a_track():
    server = create_server(FixtureLink(), preload=False)
    r2, r3 = rows(call(server, "get_net", name="/MID").structured_content["pads"])[1:]
    points = [[p["x_mm"], p["y_mm"]] for p in (r2, r3)]
    out = call(server, "add_tracks", net="/MID", points=points, dry_run=True).structured_content
    assert out["warnings"] == []
    assert out["planned"] == ["track 110, 104.8 to 114, 104.8 on F.Cu, 0.25 wide"]


def test_lists_and_findings():
    server = create_server(FixtureLink(), preload=False)
    comps = call(server, "list_components", filter="10k").structured_content
    assert [c["reference"] for c in rows(comps)] == ["R1"]
    near = call(server, "list_components", area=[109, 99, 111, 105]).structured_content
    assert [c["reference"] for c in rows(near)] == ["R1", "R2"]
    first = call(server, "list_components", limit=1).structured_content
    assert (first["total"], first["shown"]) == (3, 1)
    nets = call(server, "list_nets", filter="mid").structured_content
    assert nets["total"] == 1
    top = call(server, "list_nets", area=[109, 98, 111, 100]).structured_content
    assert [n["net"] for n in rows(top)] == ["/MID"]
    warnings = call(server, "design_findings", severity="warning").structured_content
    assert rows(warnings)[0]["kind"] == "value_mismatch"
    assert warnings["by_kind"] == {"value_mismatch": 1}


def test_unknown_part_is_an_error():
    server = create_server(FixtureLink(), preload=False)
    with pytest.raises(ToolError, match="list_components"):
        call(server, "get_component", reference="U99")


def test_kicad_down_is_an_error():
    server = create_server(DownLink(), preload=False)
    with pytest.raises(ToolError, match="Connection refused.*status"):
        call(server, "design_snapshot")


class LiveSchematicLink(FixtureLink):
    """KiCad 11: sheets arrive over IPC, here with R2 changed to match the board."""

    def design_inputs(self) -> DesignInputs:
        inputs = super().design_inputs()
        root = (FIXTURE / "divider.kicad_sch").read_text().replace('"4.7k"', '"10k"')
        inputs.schematic_texts = [
            ("divider.kicad_sch", root),
            ("sub.kicad_sch", (FIXTURE / "sub.kicad_sch").read_text()),
        ]
        return inputs


def test_live_schematic_sheets_are_used_when_kicad_sends_them():
    out = call(create_server(LiveSchematicLink(), preload=False), "design_snapshot").structured_content
    assert out["files"]["schematic_source"] == "live"
    assert out["checks"]["warnings"] == 0
