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
    assert {p["net"] for p in r3["pins"]} == {"/MID", "GND"}
    assert r3["board"]["x_mm"] == 114
    mid = call(server, "get_net", name="/MID").structured_content
    assert [p["ref"] for p in mid["schematic"]["pins"]] == ["R1", "R2", "R3"]
    assert mid["board"]["tracks"] == 1
    gnd = call(server, "get_net", name="GND").structured_content
    assert gnd["board"]["zone_layers"] == ["B.Cu"]


def test_lists_and_findings():
    server = create_server(FixtureLink(), preload=False)
    comps = call(server, "list_components", filter="10k").structured_content
    assert [c["reference"] for c in comps["components"]] == ["R1"]
    nets = call(server, "list_nets", filter="mid").structured_content
    assert nets["total"] == 1
    warnings = call(server, "design_findings", severity="warning").structured_content
    assert warnings["findings"][0]["kind"] == "value_mismatch"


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
