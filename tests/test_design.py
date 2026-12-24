import asyncio
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp.link import DesignInputs, Facts, KiCadBusy
from kicad_mcp.server import create_server

FIXTURE = Path(__file__).parent / "fixtures" / "divider"


class FixtureLink:
    """Stands in for KiCad: the board text comes from the fixture file, as KiCad would send it."""

    def __init__(self, live: bool = True) -> None:
        self.live = live
        self.calls = 0

    def collect(self) -> Facts:
        return Facts(kicad_version=(10, 0, 4), boards=["divider.kicad_pcb"])

    def session(self) -> tuple[str, ...]:
        return ("token", str(FIXTURE), "divider.kicad_pcb")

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


def test_a_restarted_kicad_is_read_again():
    link = FixtureLink()
    server = create_server(link, preload=False)
    call(server, "get_component", reference="R1")
    call(server, "get_component", reference="R1")
    assert link.calls == 1
    link.session = lambda: ("another token", str(FIXTURE), "divider.kicad_pcb")
    call(server, "get_component", reference="R1")
    call(server, "get_component", reference="R1")
    assert link.calls == 2

    def busy():
        raise KiCadBusy

    # A dialog in KiCad does not stop the read tools.
    good, link.session = link.session, busy
    for tool in ("list_nets", "list_components", "design_findings", "design_snapshot", "list_zones"):
        assert "may be old" in call(server, tool).structured_content["notice"]
    for tool, args in (("get_component", {"reference": "R1"}), ("get_net", {"name": "GND"})):
        assert "may be old" in call(server, tool, **args).structured_content["notice"]
    with pytest.raises(ToolError, match="busy"):
        call(server, "design_snapshot", refresh=True)
    link.session = good
    assert "notice" not in call(server, "list_nets").structured_content
    assert link.calls == 2

    def closed():
        raise ConnectionError("Timed out")

    # No old data once KiCad is closed.
    link.session = closed
    with pytest.raises(ToolError, match="Could not reach KiCad"):
        call(server, "get_component", reference="R1")


def test_the_snapshot_says_when_another_build_is_installed(monkeypatch):
    server = create_server(FixtureLink(), preload=False)
    assert "notice" not in call(server, "design_snapshot").structured_content
    monkeypatch.setattr("kicad_mcp.build._installed", lambda: "9.9.9+gnew")
    out = call(server, "design_snapshot").structured_content
    assert "9.9.9+gnew" in out["notice"]


class ChangedBoardLink(FixtureLink):
    """The fixture board with some text replaced."""

    def __init__(self, *changes: tuple[str, str]) -> None:
        super().__init__()
        self.changes = changes

    def design_inputs(self) -> DesignInputs:
        inputs = super().design_inputs()
        for old, new in self.changes:
            assert old in inputs.board_text
            inputs.board_text = inputs.board_text.replace(old, new)
        return inputs


class UnlabelledLink(ChangedBoardLink):
    """The fixture schematic without the MID label and sheet pin, so KiCad makes up the net's name."""

    def design_inputs(self) -> DesignInputs:
        inputs = super().design_inputs()
        lines = (FIXTURE / "divider.kicad_sch").read_text().splitlines()
        kept = [x for x in lines if '(label "MID"' not in x and '(pin "MID"' not in x]
        assert len(kept) == len(lines) - 2
        inputs.schematic_texts = [
            ("divider.kicad_sch", "\n".join(kept)),
            ("sub.kicad_sch", (FIXTURE / "sub.kicad_sch").read_text()),
        ]
        return inputs


def test_made_up_net_names_that_differ_are_shown():
    server = create_server(UnlabelledLink(('(net "/MID")', '(net "Net-(U1-OUT)")')), preload=False)
    r1 = rows(call(server, "get_component", reference="R1").structured_content["pins"])
    name = r1[1]["schematic_net"]
    assert name.startswith("Net-(") and r1[1]["net"] == "Net-(U1-OUT)"
    pads = rows(call(server, "get_net", name=name).structured_content["pads"])
    assert [(p["pad"], p["board_net"]) for p in pads] == [
        ("R1.2", "Net-(U1-OUT)"),
        ("R2.1", "Net-(U1-OUT)"),
    ]


def test_part_with_another_reference_on_the_board_says_so():
    server = create_server(ChangedBoardLink(('"Reference" "R1"', '"Reference" "R5"')), preload=False)
    r1 = call(server, "get_component", reference="R1").structured_content
    assert r1["board"]["reference"] == "R5"
    assert r1["findings"][0]["kind"] == "reference_mismatch"
    mid = call(server, "get_net", name="/MID").structured_content
    assert [p["pad"] for p in rows(mid["pads"])] == ["R2.1", "R3.1", "R5.2"]


def test_pin_whose_pad_has_no_copper_is_still_listed():
    old = '(pad "2" smd roundrect (at 0.8 0 90) (size 0.9 0.95) (layers "F.Cu") (net "/MID"))'
    server = create_server(ChangedBoardLink((old, old.replace("F.Cu", "F.Paste"))), preload=False)
    pins = rows(call(server, "get_component", reference="R1").structured_content["pins"])
    assert [(p["pin"], p["x_mm"]) for p in pins] == [("1", 110), ("2", None)]
