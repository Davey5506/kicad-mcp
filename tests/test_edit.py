"""Edit and check tools, against the divider fixture with KiCad faked out."""

import asyncio
import json
import subprocess
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp import server as server_module
from kicad_mcp.link import KiCadLink, _zone, apply_ops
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


def test_edit_zone_changes_only_the_given_settings():
    from kipy.board_types import Zone
    from kipy.proto.board.board_types_pb2 import BoardLayer, ZoneConnectionStyle

    zone = _zone({
        "op": "zone", "net": "GND", "layers": ["F.Cu"], "points": [[0, 0], [9, 0], [9, 9]], "priority": 2,
        "clearance_nm": 500_000, "min_thickness_nm": 250_000, "thermal_gap_nm": 500_000, "thermal_width_nm": 500_000,
        "connection": "ZCS_THERMAL", "keepout": None, "name": "pour",
    })  # fmt: skip
    zone.proto.id.value = "z1"
    before = Zone(zone.proto)
    board = FakeBoard({"z1": zone})
    op = {"op": "edit_zone", "uuid": "z1", "reference": "the GND zone", "layers": ["F.Cu", "B.Cu"], "clearance_nm": 200_000}
    assert apply_ops(board, [op]) == {"zones": 1}
    assert board.calls == [("get", ["z1"]), ("update", 1)]
    assert list(zone.layers) == [BoardLayer.BL_F_Cu, BoardLayer.BL_B_Cu] and zone.clearance == 200_000
    # Undo the two changes: nothing else may differ.
    zone.layers, zone.clearance = before.layers, before.clearance
    assert zone.proto == before.proto
    assert zone.proto.copper_settings.connection.zone_connection == ZoneConnectionStyle.ZCS_THERMAL
    with pytest.raises(RuntimeError, match="no longer has the GND zone"):
        apply_ops(FakeBoard({}), [op])


def test_zone_tools_edit_and_refill():
    link = EditLink()
    link.refills = 0

    def refill():
        link.refills += 1

    link.refill_zones = refill
    server = create_server(link, preload=False)
    out = call(server, "add_zone", net="GND", layers=["F.Cu"], points=[[110, 95], [120, 95], [120, 110]], dry_run=True)
    assert out["applied"] is False and link.applied == [] and link.refills == 0
    out = call(server, "add_zone", net="GND", layers=["F.Cu"], points=[[110, 95], [120, 95], [120, 110]])
    (op,), _ = link.applied[-1]
    assert (op["op"], op["layers"], op["clearance_nm"], op["connection"]) == ("zone", ["F.Cu"], 200_000, "ZCS_THERMAL")
    assert out["applied"] is True and link.refills == 1

    zone = call(server, "list_zones", net="GND")
    assert zone["total"] == 1
    zone_id = zone["every_row"]["id"] if "id" in zone.get("every_row", {}) else zone["rows"][0][zone["columns"].index("id")]
    call(server, "edit_zone", zone=zone_id, clearance_mm=0.3)
    (op,), _ = link.applied[-1]
    assert {k for k in op} == {"op", "uuid", "reference", "clearance_nm"} and op["uuid"] == zone_id
    call(server, "delete_zone", zone=zone_id)
    assert link.applied[-1][0] == [{"op": "delete", "uuids": [zone_id]}]
    with pytest.raises(ToolError, match="no zone"):
        call(server, "delete_zone", zone="nope")

    def busy():
        raise RuntimeError("busy")

    # GND copper on B.Cu already covers the area.
    assert "already has a zone" in call(server, "add_zone", net="GND", layers=["B.Cu"], dry_run=True)["warnings"][0]
    link.refill_zones = busy
    out = call(server, "edit_zone", zone=zone_id, layers=["F.Cu"])
    assert out["applied"] is True and "could not refill the zones: busy" in out["warnings"][-1]


class FlipClient:
    """Answers FlipItems the way KiCad does: with the part as it is after the flip."""

    def __init__(self, flipped=None):
        self.flipped = flipped
        self.sent = []

    def send(self, command, response_type):
        from google.protobuf.any_pb2 import Any
        from kipy.proto.common.commands import editor_commands_pb2 as editor

        self.sent.append(command)
        response = response_type()
        if type(command).__name__ == "FlipItems":
            result = response.flipped_items.add()
            if self.flipped is None:
                result.status.code = editor.ItemStatusCode.ISC_NONEXISTENT
            else:
                result.status.code = editor.ItemStatusCode.ISC_OK
                packed = Any()
                packed.Pack(self.flipped.proto)
                result.item.CopyFrom(packed)
        return response


def _part(layer, pad_x):
    from kipy.board_types import Pad
    from kipy.geometry import Vector2

    fp = _footprint("u1")
    fp.layer = layer
    pad = Pad()
    pad.position = Vector2.from_xy(pad_x, 0)
    fp.definition.items = [pad]
    return fp


def _flip_board(monkeypatch, flipped):
    from kipy.board import Board
    from kipy.proto.board.board_types_pb2 import BoardLayer
    from kipy.proto.common.types import DocumentSpecifier

    client = FlipClient(flipped)
    board = Board(client, DocumentSpecifier())
    monkeypatch.setattr(board, "get_items_by_id", lambda ids: [_part(BoardLayer.BL_F_Cu, 1_000_000)])
    return board, client


FLIP = {"op": "move", "uuid": "u1", "reference": "R1", "x_nm": 5_000_000, "y_nm": 0, "rotation_deg": 0.0, "flip": True}


def test_flip_and_move_carries_the_flipped_pads(monkeypatch):
    from kipy.board_types import FootprintInstance
    from kipy.proto.board.board_types_pb2 import BoardLayer, FootprintInstance as Proto

    # The flip mirrors the pad from x = 1 mm to x = -1 mm; the move then adds 5 mm.
    board, client = _flip_board(monkeypatch, _part(BoardLayer.BL_B_Cu, -1_000_000))
    assert apply_ops(board, [FLIP]) == {"moved": 1, "flipped": 1}
    sent = Proto()
    client.sent[-1].items[0].Unpack(sent)
    fp = FootprintInstance(sent)
    assert fp.layer == BoardLayer.BL_B_Cu and fp.position.x == 5_000_000
    assert [pad.position.x for pad in fp.definition.items] == [4_000_000]


def test_flip_that_kicad_refuses_is_an_error(monkeypatch):
    board, client = _flip_board(monkeypatch, None)
    with pytest.raises(RuntimeError, match="did not flip R1"):
        apply_ops(board, [FLIP])
    assert [type(c).__name__ for c in client.sent] == ["FlipItems"]


def test_flip_without_kicad_support_is_an_error(monkeypatch):
    from kipy.errors import ApiError

    board, client = _flip_board(monkeypatch, None)

    def no_handler(command, response_type):
        client.sent.append(command)
        raise ApiError("no handler available")

    monkeypatch.setattr(client, "send", no_handler)
    with pytest.raises(RuntimeError, match="needs KiCad 10.0.6 or newer"):
        apply_ops(board, [FLIP])
    assert [type(c).__name__ for c in client.sent] == ["FlipItems"]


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


def test_update_board_lists_changes_and_opens_the_dialog():
    link = EditLink()
    opened = []
    link.open_board_update = lambda: opened.append(1)
    server = create_server(link, preload=False)
    out = call(server, "update_board_from_schematic", open_dialog=False)
    assert out["up_to_date"] is False and out["dialog_opened"] is False and opened == []
    assert "R2" in json.dumps(out["changes"])
    reads = link.calls
    out = call(server, "update_board_from_schematic")
    assert out["dialog_opened"] is True and opened == [1] and "open_dialog=false" in out["next"]
    call(server, "list_nets")  # the copy from before the update is not used again
    assert link.calls == reads + 2

    def broken():
        raise RuntimeError("no such command")

    link.open_board_update = broken
    with pytest.raises(ToolError, match="F8"):
        call(server, "update_board_from_schematic")


def test_update_board_does_not_open_the_dialog_when_nothing_differs():
    link = EditLink()
    opened = []
    link.open_board_update = lambda: opened.append(1)
    inputs = link.design_inputs()
    assert '"10k"' in inputs.board_text
    head, tail = inputs.board_text.split('"R2"', 1)  # the one part whose value differs
    inputs.board_text = head + '"R2"' + tail.replace('"10k"', '"4.7k"', 1)
    link.design_inputs = lambda: inputs
    server = create_server(link, preload=False)
    out = call(server, "update_board_from_schematic")
    assert out["up_to_date"] is True and out["dialog_opened"] is False and opened == []
    assert call(server, "update_board_from_schematic", even_if_same=True)["dialog_opened"] is True


class ActionKiCad:
    def __init__(self, answer):
        self.answer = answer

    def run_action(self, name):
        assert name == "common.Control.updatePcbFromSchematic"
        if isinstance(self.answer, Exception):
            raise self.answer
        from kipy.proto.common.commands.editor_commands_pb2 import RunActionResponse

        return RunActionResponse(status=self.answer)


def test_open_board_update_takes_a_timeout_for_an_open_dialog():
    from kipy.errors import ConnectionError as NoReply
    from kipy.proto.common.commands.editor_commands_pb2 import RunActionStatus

    def run(answer):
        link = KiCadLink()
        link._kicad = ActionKiCad(answer)
        link.open_board_update()
        return link

    assert run(NoReply("Error receiving reply from KiCad: Timed out"))._kicad is None
    assert run(RunActionStatus.RAS_OK)._kicad is not None
    with pytest.raises(RuntimeError, match="no such command"):
        run(RunActionStatus.RAS_INVALID)
    with pytest.raises(NoReply):
        run(NoReply("Failed to connect to KiCad: Connection refused"))
