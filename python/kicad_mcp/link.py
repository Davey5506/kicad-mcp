"""Collects raw facts from a running KiCad over the IPC API.

This module only talks to KiCad. It makes no decisions: every fact goes to
the Rust core, which interprets it.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Protocol


@dataclass
class Facts:
    """What the server learned from KiCad, in the shape `_core.build_status` takes."""

    error: str | None = None
    kicad_version: tuple[int, int, int] | None = None
    kicad_version_text: str | None = None
    client_api_version: tuple[int, int, int] | None = None
    project_name: str | None = None
    project_path: str | None = None
    boards: list[str] = field(default_factory=list)
    schematics: list[str] = field(default_factory=list)

    def as_kwargs(self) -> dict[str, Any]:
        return dict(self.__dict__)


@dataclass
class DesignInputs:
    """What the Rust core needs to read the design, in the shape `_core.read_design` takes."""

    project_path: str | None = None
    project_name: str | None = None
    board_filename: str | None = None
    board_text: str | None = None
    # KiCad 11 and newer: (sheet file, text) for every sheet, root first.
    schematic_texts: list[tuple[str, str]] | None = None

    def as_kwargs(self) -> dict[str, Any]:
        return dict(self.__dict__)


class Link(Protocol):
    def collect(self) -> Facts: ...

    def design_inputs(self) -> DesignInputs: ...

    def apply_plan(self, ops: list[dict[str, Any]], message: str) -> dict[str, int]: ...

    def refill_zones(self) -> None: ...

    def save_board(self) -> None: ...

    def kicad_cli(self) -> str: ...


def _layer(name: str) -> int:
    from kipy.proto.board.board_types_pb2 import BoardLayer

    return BoardLayer.Value("BL_" + name.replace(".", "_"))


def _zone(op: dict[str, Any]) -> Any:
    from kipy.board_types import Zone
    from kipy.geometry import PolygonWithHoles, PolyLineNode
    from kipy.proto.board.board_types_pb2 import ZoneConnectionStyle, ZoneType

    z = Zone()
    z.name = op["name"]
    z.layers = [_layer(name) for name in op["layers"]]
    outline = PolygonWithHoles()
    for x, y in op["points"]:
        outline.outline.append(PolyLineNode.from_xy(x, y))
    outline.outline.closed = True
    z.outline = outline
    if op["keepout"] is not None:
        z.type = ZoneType.ZT_RULE_AREA
        z.proto.rule_area_settings.SetInParent()  # replaces the copper settings
        for name in op["keepout"]:
            setattr(z.proto.rule_area_settings, name, True)
        return z
    z.proto.copper_settings.net.name = op["net"]
    z.proto.copper_settings.connection.zone_connection = ZoneConnectionStyle.Value(op["connection"])
    z.priority = op["priority"]
    if op["clearance_nm"] is not None:
        z.clearance = op["clearance_nm"]
    if op["min_thickness_nm"] is not None:
        z.min_thickness = op["min_thickness_nm"]
    spokes = z.proto.copper_settings.connection.thermal_spokes
    if op["thermal_gap_nm"] is not None:
        spokes.gap.value_nm = op["thermal_gap_nm"]
    if op["thermal_width_nm"] is not None:
        spokes.width.value_nm = op["thermal_width_nm"]
    return z


def _flip(board: Any, fp: Any, op: dict[str, Any]) -> Any:
    """Flips a footprint and returns it as KiCad has it now. Do not go on with `fp`: kipy
    keeps its old pads and graphics, and the next update would write them back."""
    name = op.get("reference", op["uuid"])
    try:
        flipped = board.flip_items(fp)
    except Exception as exc:
        # Changing fp.layer instead leaves the pads on the old copper layer.
        raise RuntimeError(f"could not flip {name} (flipping needs KiCad 10.0.6 or newer): {exc}") from exc
    if not flipped:
        raise RuntimeError(f"KiCad did not flip {name}")
    return flipped[0]


def apply_ops(board: Any, ops: list[dict[str, Any]]) -> dict[str, int]:
    """Carries out a plan from the Rust core on a kipy board, inside a commit
    the caller opened. Each op already holds KiCad's units and ids."""
    from kipy.board_types import Net, Track, Via
    from kipy.geometry import Angle, Vector2
    from kipy.proto.common.types import KIID

    done = {"moved": 0, "flipped": 0, "tracks": 0, "vias": 0, "zones": 0, "deleted": 0, "locked": 0}
    by_id = {
        op["uuid"]: op for op in ops if op["op"] in ("move", "lock")
    }
    items = {}
    if by_id:
        found = board.get_items_by_id([KIID(value=u) for u in by_id])
        items = {item.id.value: item for item in found}
        missing = sorted(set(by_id) - set(items))
        if missing:
            refs = ", ".join(by_id[u].get("reference", u) for u in missing)
            raise RuntimeError(f"KiCad no longer has {refs}. Refresh the snapshot and plan again.")

    updated = []
    for op in ops:
        kind = op["op"]
        if kind == "move":
            fp = items[op["uuid"]]
            if op.get("flip"):
                fp = _flip(board, fp, op)
                done["flipped"] += 1
            fp.position = Vector2.from_xy(op["x_nm"], op["y_nm"])
            fp.orientation = Angle.from_degrees(op["rotation_deg"])
            updated.append(fp)
            done["moved"] += 1
        elif kind == "lock":
            item = items[op["uuid"]]
            item.locked = op["locked"]
            updated.append(item)
            done["locked"] += 1
    if updated:
        board.update_items(updated)

    for op in ops:
        if op["op"] == "delete":
            board.remove_items_by_id([KIID(value=u) for u in op["uuids"]])
            done["deleted"] += len(op["uuids"])

    new = []
    for op in ops:
        if op["op"] == "track":
            t = Track()
            t.start = Vector2.from_xy(*op["start"])
            t.end = Vector2.from_xy(*op["end"])
            t.width = op["width_nm"]
            t.layer = _layer(op["layer"])
            t.net = Net(name=op["net"])
            new.append(t)
            done["tracks"] += 1
        elif op["op"] == "via":
            v = Via()
            v.position = Vector2.from_xy(op["x_nm"], op["y_nm"])
            v.diameter = op["diameter_nm"]
            v.drill_diameter = op["drill_nm"]
            v.net = Net(name=op["net"])
            new.append(v)
            done["vias"] += 1
        elif op["op"] == "zone":
            new.append(_zone(op))
            done["zones"] += 1
    if new:
        board.create_items(new)
    return {k: v for k, v in done.items() if v}


class KiCadLink:
    """Connection to the KiCad IPC API through kicad-python."""

    def __init__(self, socket_path: str | None = None, timeout_ms: int = 2000) -> None:
        # Load kipy now, on one thread. The server reads the design in the
        # background while it answers tools, and kipy's circular imports fail
        # when two threads load it at the same time.
        import kipy.proto.common.types  # noqa: F401

        self._socket_path = socket_path
        self._timeout_ms = timeout_ms
        self._kicad: Any = None

    def _connect(self) -> Any:
        if self._kicad is None:
            from kipy import KiCad

            self._kicad = KiCad(
                socket_path=self._socket_path,
                client_name="kicad-mcp",
                timeout_ms=self._timeout_ms,
            )
        return self._kicad

    def collect(self) -> Facts:
        from kipy.proto.common.types import DocumentType

        try:
            kicad = self._connect()
            version = kicad.get_version()
            api = kicad.get_api_version()
            boards = kicad.get_open_documents(DocumentType.DOCTYPE_PCB)
            # KiCad 9 and 10 answer this with an error or an empty list.
            try:
                schematics = kicad.get_open_documents(DocumentType.DOCTYPE_SCHEMATIC)
            except Exception:
                schematics = []
        except Exception as exc:  # kipy raises its own ConnectionError and ApiError
            self._kicad = None  # reconnect next time
            return Facts(error=str(exc) or type(exc).__name__)

        project = boards[0].project if boards else None
        return Facts(
            kicad_version=(version.major, version.minor, version.patch),
            kicad_version_text=version.full_version or None,
            client_api_version=(api.major, api.minor, api.patch),
            project_name=(project.name or None) if project else None,
            project_path=(project.path or None) if project else None,
            boards=[d.board_filename for d in boards],
            schematics=[d.sheet_path.path_human_readable or "/" for d in schematics],
        )

    def design_inputs(self) -> DesignInputs:
        """Fetches the open board as text, which includes unsaved edits, and the project location."""
        try:
            board = self._connect().get_board()
        except Exception:
            self._kicad = None
            raise
        doc = board.document
        inputs = DesignInputs(
            project_path=doc.project.path or None,
            project_name=doc.project.name or None,
            board_filename=doc.board_filename or None,
        )
        try:
            inputs.board_text = board.get_as_string()
        except Exception:
            # Older KiCad builds lack this call; the core falls back to the saved file.
            inputs.board_text = None
        inputs.schematic_texts = self._schematic_texts()
        return inputs

    def _schematic_texts(self) -> list[tuple[str, str]] | None:
        """Each open schematic sheet as text, unsaved edits included. Only KiCad 11
        and newer answer; older versions raise or return nothing, and the core then
        reads the saved files."""
        try:
            from kipy.proto.common.types import DocumentType
            from kipy.schematic import Schematic

            kicad = self._connect()
            docs = kicad.get_open_documents(DocumentType.DOCTYPE_SCHEMATIC)
            if not docs:
                return None
            schematic = Schematic(kicad._client, docs[0])
            texts: dict[str, str] = {}
            for sheet in schematic.get_hierarchy():
                if sheet.filename and sheet.filename not in texts:
                    texts[sheet.filename] = schematic.for_sheet(sheet).get_as_string()
            return list(texts.items()) or None
        except Exception:
            return None

    def _board(self) -> Any:
        try:
            return self._connect().get_board()
        except Exception:
            self._kicad = None
            raise

    def apply_plan(self, ops: list[dict[str, Any]], message: str) -> dict[str, int]:
        """Applies the plan as one commit, so one undo in KiCad reverts all of it."""
        board = self._board()
        commit = board.begin_commit()
        try:
            done = apply_ops(board, ops)
        except Exception:
            board.drop_commit(commit)
            raise
        board.push_commit(commit, message)
        return done

    def refill_zones(self) -> None:
        self._board().refill_zones(block=True, max_poll_seconds=120.0)

    def save_board(self) -> None:
        self._board().save()

    def kicad_cli(self) -> str:
        """Path to the kicad-cli that belongs to the running KiCad."""
        try:
            return str(self._connect().get_kicad_binary_path("kicad-cli"))
        except Exception:
            import shutil

            from kicad_mcp import _core

            return shutil.which("kicad-cli") or _core.find_kicad_cli() or "kicad-cli"
