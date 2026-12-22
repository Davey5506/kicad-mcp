"""Edit and check tools, against the divider fixture with KiCad faked out."""

import asyncio
import json
import subprocess
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp import server as server_module
from kicad_mcp.link import apply_ops
from kicad_mcp.server import create_server
from test_design import FixtureLink


class EditLink(FixtureLink):
    def __init__(self, fail: bool = False) -> None:
        super().__init__()
        self.applied: list[tuple[list, str]] = []
        self.fail = fail
        self.saved = False

    def apply_plan(self, ops, message):
        if self.fail:
            raise RuntimeError("item is locked")
        self.applied.append((ops, message))
        return {"moved": len(ops)}

    def refill_zones(self):
        pass

    def save_board(self):
        self.saved = True

    def kicad_cli(self):
        return "kicad-cli"


def call(server, tool, **args):
    return asyncio.run(server.call_tool(tool, args)).structured_content


def test_move_is_planned_in_nanometres_and_applied_once():
    link = EditLink()
    server = create_server(link, preload=False)
    out = call(server, "move_footprints", moves=[{"reference": "R3", "x_mm": 118.5, "y_mm": 100}])
    assert out["applied"] is True
    (ops, message), = link.applied
    assert ops == [
        {
            "op": "move",
            "uuid": "30000000-0000-0000-0000-000000000003",
            "reference": "R3",
            "x_nm": 118_500_000,
            "y_nm": 100_000_000,
            "rotation_deg": 90.0,
            "flip": False,
        }
    ]
    assert message == "Move 1 footprint"
    assert out["warnings"] == []


def test_dry_run_reports_overlap_without_applying():
    link = EditLink()
    server = create_server(link, preload=False)
    out = call(server, "move_footprints", moves=[{"reference": "R3", "dx_mm": -3.5}], dry_run=True)
    assert out["applied"] is False
    assert link.applied == []
    assert any("overlap the courtyard of R2" in w for w in out["warnings"])


def test_unknown_part_and_short_are_refused():
    server = create_server(EditLink(), preload=False)
    with pytest.raises(ToolError, match="no footprint R9"):
        call(server, "move_footprints", moves=[{"reference": "R9", "x_mm": 1, "y_mm": 1}])
    # R1 pad 1 (VCC) sits at (110, 100.8): routing GND into it is a short.
    with pytest.raises(ToolError, match="short"):
        call(server, "add_tracks", net="GND", points=[[112, 106], [110, 100.8]])


def test_kicad_refusal_is_reported():
    server = create_server(EditLink(fail=True), preload=False)
    with pytest.raises(ToolError, match="nothing was changed: item is locked"):
        call(server, "set_locked", references=["R1"])


def test_delete_routing_and_tracks():
    link = EditLink()
    server = create_server(link, preload=False)
    call(server, "delete_routing", net="GND")
    assert link.applied[-1][0] == [{"op": "delete", "uuids": ["40000000-0000-0000-0000-000000000002"]}]
    out = call(server, "add_tracks", net="/MID", points=[[110, 99.2], [116, 99.2], [116, 104.8], [114, 104.8]])
    assert out["summary"] == "Add 3 track segments on /MID"
    assert out["warnings"] == []


class FakeBoard:
    """Records what apply_ops asks of a kipy board."""

    def __init__(self, items):
        self.items = items
        self.calls = []

    def get_items_by_id(self, ids):
        self.calls.append(("get", [i.value for i in ids]))
        return [self.items[i.value] for i in ids if i.value in self.items]

    def update_items(self, items):
        self.calls.append(("update", len(items)))

    def create_items(self, items):
        self.calls.append(("create", [type(i).__name__ for i in items]))

    def remove_items_by_id(self, ids):
        self.calls.append(("remove", [i.value for i in ids]))


def _footprint(uuid):
    from kipy.board_types import FootprintInstance

    fp = FootprintInstance()
    fp.proto.id.value = uuid
    return fp


def test_apply_ops_uses_kipy_types():
    from kipy.proto.board.board_types_pb2 import BoardLayer

    fp = _footprint("u1")
    board = FakeBoard({"u1": fp})
    done = apply_ops(
        board,
        [
            {"op": "move", "uuid": "u1", "x_nm": 1_000_000, "y_nm": 2_000_000, "rotation_deg": 90.0, "flip": False},
            {"op": "track", "net": "GND", "layer": "B.Cu", "width_nm": 250_000, "start": [0, 0], "end": [1, 1]},
            {"op": "via", "net": "GND", "x_nm": 5, "y_nm": 6, "diameter_nm": 600_000, "drill_nm": 300_000},
            {"op": "delete", "uuids": ["t1"]},
        ],
    )
    assert done == {"moved": 1, "tracks": 1, "vias": 1, "deleted": 1}
    assert fp.position.x == 1_000_000 and fp.position.y == 2_000_000
    assert round(fp.orientation.degrees) == 90
    assert board.calls == [
        ("get", ["u1"]),
        ("update", 1),
        ("remove", ["t1"]),  # before the new copper, so a replaced track never overlaps
        ("create", ["Track", "Via"]),
    ]


def test_apply_ops_stops_when_a_part_is_gone():
    with pytest.raises(RuntimeError, match="no longer has R5"):
        apply_ops(FakeBoard({}), [{"op": "lock", "uuid": "x", "reference": "R5", "locked": True}])


def test_drc_runs_cli_on_staged_live_board(monkeypatch):
    seen = {}

    def fake_run(argv, **kwargs):
        seen["argv"] = argv
        board = Path(argv[-1])
        seen["board_text"] = board.read_text()
        seen["staged"] = sorted(p.name for p in board.parent.iterdir())
        report = argv[argv.index("--output") + 1]
        Path(report).write_text(
            json.dumps(
                {
                    "violations": [
                        {"type": "clearance", "severity": "error", "description": "Clearance", "items": []}
                    ],
                    "unconnected_items": [],
                    "schematic_parity": [],
                }
            )
        )
        return subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(server_module.subprocess, "run", fake_run)
    out = call(create_server(EditLink(), preload=False), "run_drc")
    assert seen["argv"][:3] == ["kicad-cli", "pcb", "drc"]
    assert "--schematic-parity" in seen["argv"]
    assert "30000000-0000-0000-0000-000000000003" in seen["board_text"]
    assert "divider.kicad_sch" in seen["staged"] and "sub.kicad_sch" in seen["staged"]
    assert out["errors"] == 1 and out["passed"] is False


def test_export_reports_each_output(monkeypatch, tmp_path):
    monkeypatch.setattr(
        server_module.subprocess,
        "run",
        lambda argv, **kw: subprocess.CompletedProcess(argv, 0 if "pos" in argv else 2, "", "boom"),
    )
    out = call(
        create_server(EditLink(), preload=False),
        "export_fabrication",
        outputs=["pos", "gerbers"],
        output_dir=str(tmp_path),
    )
    assert out["passed"] is False
    assert out["results"][0]["passed"] is True
    assert out["results"][1]["log"] == "boom"
