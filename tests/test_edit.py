"""Edit and check tools, against the divider fixture with KiCad faked out."""

import asyncio
import json
import shutil
import subprocess
from pathlib import Path

import pytest
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp import server as server_module
from kicad_mcp.link import KiCadLink, _zone, apply_ops
from kicad_mcp.server import create_server
from test_design import FIXTURE, FixtureLink, rows


class EditLink(FixtureLink):
    def __init__(self, fail: bool = False) -> None:
        super().__init__()
        self.applied: list[tuple[list, str]] = []
        self.fail = fail
        self.saved = False

    def apply_plan(self, ops, message, session):
        assert session == self.session()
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
    assert [o["uuids"] for o in link.applied[-1][0]] == [["40000000-0000-0000-0000-000000000002"]]
    out = call(server, "add_tracks", net="/MID", points=[[110, 99.2], [116, 99.2], [116, 104.8], [114, 104.8]])
    assert out["summary"] == "Add 3 track segments on /MID"
    assert out["warnings"] == []


def test_routes_with_vias_and_delete_by_point():
    link = EditLink()
    server = create_server(link, preload=False)
    routes = [
        {"net": "/MID", "points": [[110, 99.2], [116, 99.2, "B.Cu"], [116, 104.8, "F.Cu"], [114, 104.8]]},
        {"net": "GND", "points": [[104, 104, "B.Cu"]]},
    ]
    out = call(server, "add_routes", routes=routes)
    assert out["summary"] == "Add 3 track segments and 3 vias on 2 nets"
    assert [o["op"] for o in link.applied[-1][0]] == ["track", "via", "track", "via", "track", "via"]
    with pytest.raises(ToolError, match="short"):
        call(server, "add_routes", routes=[{"net": "GND", "points": [[108, 100.8], [112, 100.8]]}])
    with pytest.raises(ToolError, match="a net, an area or points"):
        call(server, "delete_routing")
    out = call(server, "delete_routing", area=[0, 0, 300, 300], dry_run=True)
    assert out["planned"] and all(p.startswith("delete the ") for p in out["planned"])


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


@pytest.mark.parametrize(("turn", "end"), [(180.0, (-237_258, -522_500)), (270.0, (-522_500, 237_258))])
def test_turned_footprints_keep_exact_points(turn, end):
    from kipy.board_types import BoardSegment
    from kipy.geometry import Vector2

    fp = _footprint("u1")
    line = BoardSegment()
    line.start, line.end = Vector2.from_xy(0, 0), Vector2.from_xy(237_258, 522_500)
    fp.definition.add_item(line)
    op = {"op": "move", "uuid": "u1", "x_nm": 1_000_000, "y_nm": 2_000_000, "rotation_deg": turn, "flip": False}
    apply_ops(FakeBoard({"u1": fp}), [op])
    (line,) = fp.definition.shapes
    assert (line.end.x - 1_000_000, line.end.y - 2_000_000) == end


def test_label_op_moves_only_the_reference_text():
    fp = _footprint("u1")
    op = {"op": "label", "uuid": "u1", "reference": "R1", "x_nm": 3_000_000, "y_nm": 4_000_000, "rotation_deg": 90.0}
    done = apply_ops(FakeBoard({"u1": fp}), [{**op, "size_nm": 800_000, "thickness_nm": 120_000}])
    text = fp.reference_field.text
    assert done == {"labels": 1}
    assert (text.position.x, text.position.y, text.attributes.angle) == (3_000_000, 4_000_000, 90)
    assert (text.attributes.size.y, text.attributes.stroke_width) == (800_000, 120_000)
    assert (fp.position.x, fp.position.y) == (0, 0)


def test_apply_ops_uses_kipy_types():
    from kipy.proto.board.board_types_pb2 import BoardLayer

    fp = _footprint("u1")
    board = FakeBoard({"u1": fp, "t1": _footprint("t1")})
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
        ("get", ["t1"]),
        ("remove", ["t1"]),  # before the new copper, so a replaced track never overlaps
        ("create", ["Track", "Via"]),
    ]


def test_apply_ops_stops_when_an_item_to_delete_is_gone():
    board = FakeBoard({})
    with pytest.raises(RuntimeError, match="no longer on the board"):
        apply_ops(board, [{"op": "delete", "uuids": ["x"]}])
    assert board.calls == [("get", ["x"])]


def test_apply_ops_deletes_without_the_check_on_kicad_9():
    from kipy.errors import ApiError
    from kipy.proto.common.envelope_pb2 import ApiStatusCode

    board = FakeBoard({})

    def unsupported(ids):
        raise ApiError("no handler", code=ApiStatusCode.AS_UNHANDLED)

    board.get_items_by_id = unsupported
    assert apply_ops(board, [{"op": "delete", "uuids": ["x"]}]) == {"deleted": 1}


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


def board_server(tmp_path, board=lambda text: text, schematic=lambda text: text):
    """A server on a copy of the fixture project, with the board and root schematic changed."""
    project = tmp_path / "divider"
    shutil.copytree(FIXTURE, project)
    root = project / "divider.kicad_sch"
    root.write_text(schematic(root.read_text()))
    link = EditLink()
    link.opened = 0

    def opened():
        link.opened += 1

    link.open_board_update = opened
    inputs = link.design_inputs()
    inputs.project_path = str(project)
    inputs.board_text = board(inputs.board_text)
    link.design_inputs = lambda: inputs
    return link, create_server(link, preload=False), project, inputs


def same_values(text):
    head, tail = text.split('"R2"', 1)
    return head + '"R2"' + tail.replace('"10k"', '"4.7k"', 1)


def kinds(out):
    return {row["kind"] for row in rows(out["changes"])}


def test_update_board_waits_for_an_open_schematic_editor(tmp_path):
    link, server, project, _ = board_server(tmp_path, same_values)
    (project / "~divider.kicad_sch.lck").write_text("{}")
    out = call(server, "update_board_from_schematic", even_if_same=True)
    assert out["dialog_opened"] is False and link.opened == 0
    assert "saved_in_kicad=true" in out["hold"] and "Revert" in out["hold"]
    # Unsaved changes are not compared, and the result says so even when nothing differs.
    assert out["up_to_date"] is True and "unsaved" in " ".join(out["notes"])
    out = call(server, "update_board_from_schematic", even_if_same=True, saved_in_kicad=True)
    assert out["dialog_opened"] is True and link.opened == 1


def test_update_board_does_not_promise_to_add_a_part_without_a_footprint(tmp_path):
    def no_r2(text):
        start = text.index('\t(footprint', text.index('"R1"'))
        return text[:start] + text[text.index('\t(footprint', text.index('"R2"')):]

    def unassigned(text):
        at = text.index('"R2"')
        return text[:at] + text[at:].replace('"Resistor_SMD:R_0603_1608Metric"', '""', 1)

    link, server, _, _ = board_server(tmp_path, no_r2, unassigned)
    out = call(server, "update_board_from_schematic")
    assert out["up_to_date"] is False and "missing_on_board" not in kinds(out)
    assert any("R2" in n and "Assign one" in n for n in out["notes"]) and link.opened == 0
    assert "cursor" not in " ".join(out["notes"])


def test_update_board_names_parts_that_are_not_linked(tmp_path):
    def unlink(text):
        return same_values(text).replace('(path "/20000000-0000-0000-0000-000000000001")', "")

    link, server, _, _ = board_server(tmp_path, unlink)
    out = call(server, "update_board_from_schematic")
    assert kinds(out) == {"not_linked"} and out["dialog_opened"] is True
    assert "R1" in json.dumps(out["changes"]) and "Re-link" in " ".join(out["notes"])


def test_update_board_accepts_a_footprint_name_without_a_library(tmp_path):
    def bare(text):
        return text.replace('"Resistor_SMD:R_0603_1608Metric"', '"R_0603_1608Metric"')

    link, server, _, _ = board_server(tmp_path, same_values, bare)
    assert call(server, "update_board_from_schematic")["up_to_date"] is True


def footprint(text, reference):
    """The text of one footprint on the fixture board."""
    start = text.rindex("\t(footprint", 0, text.index(f'"{reference}"'))
    return text[start:text.index("\n\t)\n", start) + 4]


def symbol(text, reference, change):
    """The schematic text with one symbol changed."""
    start = text.rindex("\t(symbol\n", 0, text.index(f'"Reference" "{reference}"'))
    end = text.index("\n\t)\n", start) + 4
    return text[:start] + change(text[start:end]) + text[end:]


def test_update_board_lists_parts_that_are_only_on_the_board_apart(tmp_path):
    def extra(text):
        r1 = footprint(text, "R1")
        r9 = r1.replace('"R1"', '"R9"').replace("-000000000001", "-000000000099")
        return same_values(text).replace(r1, r1 + r9.replace("(at 110 100 90)", "(locked yes) (at 120 100 90)"))

    link, server, _, _ = board_server(tmp_path, extra)
    out = call(server, "update_board_from_schematic")
    # KiCad keeps such parts, so a mounting hole must not make the board look out of date for ever.
    assert out["up_to_date"] is True and [x["reference"] for x in rows(out["not_in_schematic"])] == ["R9"] and link.opened == 0
    notes = " ".join(out["notes"])
    assert "Delete footprints" in notes and "even_if_same" in notes and "Override locks" in notes


def test_update_board_follows_links_after_renumbering(tmp_path):
    def renumber(text):
        old = {}

        def rename(s):
            old["r1"] = s
            return s.replace('"R1"', '"R5"')

        text = symbol(text, "R1", rename)
        new = old["r1"].replace("20000000-0000-0000-0000-000000000001", "20000000-0000-0000-0000-000000000077")
        return text.replace("\t(symbol\n", new.replace("(at 100 50 0)", "(at 150 50 0)") + "\t(symbol\n", 1)

    link, server, _, _ = board_server(tmp_path, same_values, renumber)
    text = json.dumps(call(server, "update_board_from_schematic", open_dialog=False))
    assert "Schematic R5 is R1 on the board" in text
    assert "R1 (10k) is in the schematic but not on the board" in text
    assert "not_linked" not in text and "e-link" not in text
    assert "nets_joined_on_board" not in text


def test_update_board_lists_a_placed_part_whose_symbol_is_excluded(tmp_path):
    def exclude(text):
        return symbol(text, "R2", lambda s: s.replace("(on_board yes)", "(on_board no)"))

    link, server, _, _ = board_server(tmp_path, schematic=exclude)
    out = call(server, "update_board_from_schematic")
    # R2's value differs too, but KiCad skips excluded symbols, so the update would not change it.
    assert [x["reference"] for x in rows(out["not_in_schematic"])] == ["R2"]
    assert out["up_to_date"] is True and link.opened == 0


def test_update_board_keeps_long_lists_short(tmp_path):
    def many(text):
        copies = []
        symbol(text, "R1", lambda s: copies.append(s) or s)
        new = "".join(
            copies[0].replace("-000000000001\")\n", f"-0000000001{i:02}\")\n", 1)
            .replace('"R1"', f'"R{i}"').replace('"Resistor_SMD:R_0603_1608Metric"', '""')
            .replace("(at 100 50 0)", f"(at {150 + 10 * i} 50 0)")
            for i in range(20, 60)
        )
        return text.replace("\t(symbol\n", new + "\t(symbol\n", 1)

    link, server, _, _ = board_server(tmp_path, same_values, many)
    out = call(server, "update_board_from_schematic", limit=5)
    assert out["up_to_date"] is False and any("and 25 more" in n for n in out["notes"])
    assert len(json.dumps(out)) < 2500


def test_update_board_warns_about_relinking_renumbered_parts(tmp_path):
    def unlink_r2(text):
        return same_values(text).replace('(path "/20000000-0000-0000-0000-000000000002")', "")

    def rename_r1(text):
        return symbol(text, "R1", lambda s: s.replace('"R1"', '"R5"'))

    link, server, _, _ = board_server(tmp_path, unlink_r2, rename_r1)
    out = call(server, "update_board_from_schematic", open_dialog=False)
    assert kinds(out) >= {"not_linked", "reference_mismatch"}
    assert any("Do not tick" in n and "R1 (now R5)" in n for n in out["notes"])
    assert not any(n.startswith("Tick") for n in out["notes"])


def test_update_board_accepts_a_placed_part_without_an_assigned_footprint(tmp_path):
    def unassigned(text):
        return symbol(text, "R1", lambda s: s.replace('"Resistor_SMD:R_0603_1608Metric"', '""'))

    link, server, _, _ = board_server(tmp_path, same_values, unassigned)
    out = call(server, "update_board_from_schematic")
    assert out["up_to_date"] is True and any("R1" in n for n in out["notes"]) and link.opened == 0


def test_update_board_accepts_the_footprint_of_a_design_variant(tmp_path):
    def variant(text):
        r1 = footprint(text, "R1")
        other = r1.replace("R_0603_1608Metric", "R_0805_2012Metric").replace("30000000-", "31000000-")
        return same_values(text).replace(r1, other + r1)

    link, server, _, _ = board_server(tmp_path, variant)
    out = call(server, "update_board_from_schematic")
    assert out["up_to_date"] is True and out["not_in_schematic"]["total"] == 0
    assert any("more than one footprint" in n for n in out["notes"])
    assert "R_0805_2012Metric" in json.dumps(call(server, "design_findings"))


def test_update_board_holds_when_a_reference_is_used_twice(tmp_path):
    def twice(text):
        copies = []
        symbol(text, "R1", lambda s: copies.append(s) or s)
        new = copies[0].replace("-000000000001\")\n", "-000000000077\")\n", 1).replace("(at 100 50 0)", "(at 150 50 0)")
        assert new != copies[0]
        return text.replace("\t(symbol\n", new + "\t(symbol\n", 1)

    link, server, _, _ = board_server(tmp_path, same_values, twice)
    out = call(server, "update_board_from_schematic", even_if_same=True)
    assert out["up_to_date"] is None and out["hold"] and link.opened == 0
    assert "R1 is used by more than one symbol" in json.dumps(out["problems"])


def test_update_board_names_locked_parts_whose_footprint_changed(tmp_path):
    def locked(text):
        return same_values(text).replace("(at 110 100 90)", "(locked yes) (at 110 100 90)")

    def other(text):
        at = text.index('"R1"')
        return text[:at] + text[at:].replace("R_0603_1608Metric", "R_0805_2012Metric", 1)

    link, server, _, _ = board_server(tmp_path, locked, other)
    out = call(server, "update_board_from_schematic")
    assert kinds(out) == {"footprint_mismatch"}
    assert any("Override locks" in n and "R1" in n for n in out["notes"])


def test_update_board_does_not_trust_what_it_could_not_read(tmp_path):
    link, server, project, inputs = board_server(tmp_path, same_values)
    live = inputs.board_text
    inputs.board_text = None
    (project / "divider.kicad_pcb").write_text(live)
    out = call(server, "update_board_from_schematic", even_if_same=True)
    assert out["up_to_date"] is None and out["board_source"] == "file" and out["problems"]["total"]
    assert "live board" in out["hold"] and "F8" in out["hold"] and link.opened == 0
    inputs.board_text = live
    for sheet in project.glob("*.kicad_sch"):
        if sheet.name != "divider.kicad_sch":
            sheet.unlink()
    out = call(server, "update_board_from_schematic")
    assert out["up_to_date"] is None and "could not be read" in out["hold"] and link.opened == 0
    assert out["problems"]["total"] and "Do not delete" in " ".join(out["notes"])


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


def test_apply_ops_draws_the_outline():
    from kipy.proto.board.board_types_pb2 import BoardLayer

    board = FakeBoard({})
    made = []
    board.create_items = made.extend
    ops = [
        {"op": "edge", "shape": "rect", "points": [[0, 0], [9, 5]], "width_nm": 50_000},
        {"op": "edge", "shape": "line", "points": [[0, 0], [9, 0]], "width_nm": 50_000},
        {"op": "edge", "shape": "arc", "points": [[0, 0], [1, 2], [3, 3]], "width_nm": 50_000},
    ]
    assert apply_ops(board, ops) == {"outline": 3}
    rect, line, arc = (m.proto for m in made)
    assert (rect.shape.rectangle.bottom_right.x_nm, rect.shape.rectangle.bottom_right.y_nm) == (9, 5)
    assert (line.shape.segment.end.x_nm, arc.shape.arc.mid.y_nm) == (9, 2)
    for p in (rect, line, arc):
        assert BoardLayer.Name(p.layer) == "BL_Edge_Cuts"
        assert p.shape.attributes.stroke.width.value_nm == 50_000


def test_set_board_outline_replaces_warns_and_refills():
    link = EditLink()
    refills = []
    link.refill_zones = lambda: refills.append(1)
    server = create_server(link, preload=False)
    with pytest.raises(ToolError, match="replace=true"):
        call(server, "set_board_outline", width_mm=30, height_mm=20)
    plan = call(server, "set_board_outline", width_mm=12, height_mm=20, replace=True, dry_run=True)
    assert plan["applied"] is False and link.applied == [] and refills == []
    assert "R3" in " ".join(plan["warnings"])
    out = call(server, "set_board_outline", width_mm=30, height_mm=20, replace=True, corner_radius_mm=2)
    (ops, _), = link.applied
    assert [op["op"] for op in ops] == ["delete"] + ["edge"] * 8
    assert out["applied"] is True and refills == [1]


def test_design_rules_come_from_the_project_and_kicad(tmp_path):
    link, _, project, _ = board_server(tmp_path)
    pro = {
        "board": {"design_settings": {"rules": {"min_track_width": 0.15, "min_copper_edge_clearance": 7}}},
        "net_settings": {"classes": [{"name": "Default", "clearance": 0.2, "track_width": 0.25}]},
    }
    (project / "divider.kicad_pro").write_text(json.dumps(pro))
    (project / "divider.kicad_dru").write_text('(version 1)\n(rule "wide" (constraint track_width (min 1mm)))')
    link.net_classes = lambda nets: {"GND": {"class": "Default", "clearance_nm": 200_000}}
    server = create_server(link, preload=False)
    out = call(server, "get_design_rules", nets=["GND", "NOPE"])
    assert out["minimums"] == {"copper_edge_clearance_mm": 7, "track_width_mm": 0.15}
    assert rows(out["net_classes"])[0]["track_width_mm"] == 0.25
    assert rows(out["custom_rules"])[0]["constraints"] == "track_width min 1mm"
    assert rows(out["nets"]) == [{"net": "GND", "class": "Default", "clearance_mm": 0.2}]
    assert "NOPE" in " ".join(out["notes"])

    def down(nets):
        raise ConnectionError("no")

    link.net_classes = down
    out = call(server, "get_design_rules", nets=["GND"])
    assert out["nets"]["total"] == 0 and "did not answer" in " ".join(out["notes"])
    # The outline check uses the project's own edge rule.
    plan = call(server, "set_board_outline", width_mm=25, height_mm=15, replace=True, dry_run=True)
    assert "7 mm rule" in " ".join(plan["warnings"])
