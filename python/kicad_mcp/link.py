"""Collects raw facts from a running KiCad over the IPC API.

This module only talks to KiCad. It makes no decisions: every fact goes to
the Rust core, which interprets it.
"""

from __future__ import annotations

import functools
import threading
from collections.abc import Iterator
from contextlib import contextmanager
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


class KiCadBusy(Exception):
    """KiCad runs but does not answer now, for example because a dialog is open."""

    def __init__(self) -> None:
        super().__init__("KiCad is busy, for example with an open dialog")


class Link(Protocol):
    def collect(self) -> Facts: ...

    def session(self) -> tuple[str, ...]: ...

    def design_inputs(self) -> DesignInputs: ...

    def apply_plan(
        self, ops: list[dict[str, Any]], message: str, session: tuple[str, ...]
    ) -> dict[str, int]: ...

    def refill_zones(self) -> None: ...

    def net_classes(self, nets: list[str]) -> dict[str, dict[str, Any]]: ...

    def open_board_update(self) -> None: ...

    def save_board(self) -> None: ...

    def kicad_cli(self) -> str: ...


def _layer(name: str) -> int:
    from kipy.proto.board.board_types_pb2 import BoardLayer

    return BoardLayer.Value("BL_" + name.replace(".", "_"))


def _set_zone(z: Any, op: dict[str, Any]) -> None:
    """Puts the settings an op holds into a zone and leaves the rest as they are."""
    from kipy.geometry import PolygonWithHoles, PolyLineNode
    from kipy.proto.board.board_types_pb2 import ZoneConnectionStyle

    given = {key: value for key, value in op.items() if value is not None}
    if "name" in given:
        z.name = given["name"]
    if "layers" in given:
        z.layers = [_layer(name) for name in given["layers"]]
    if "points" in given:
        outline = PolygonWithHoles()
        for x, y in given["points"]:
            outline.outline.append(PolyLineNode.from_xy(x, y))
        outline.outline.closed = True
        z.outline = outline
    if z.is_rule_area():
        return
    copper = z.proto.copper_settings
    if "net" in given:
        copper.net.Clear()  # an old net code must not outlive its name
        copper.net.name = given["net"]
    if "connection" in given:
        copper.connection.zone_connection = ZoneConnectionStyle.Value(given["connection"])
    if "priority" in given:
        z.priority = given["priority"]
    if "clearance_nm" in given:
        z.clearance = given["clearance_nm"]
    if "min_thickness_nm" in given:
        z.min_thickness = given["min_thickness_nm"]
    if "thermal_gap_nm" in given:
        copper.connection.thermal_spokes.gap.value_nm = given["thermal_gap_nm"]
    if "thermal_width_nm" in given:
        copper.connection.thermal_spokes.width.value_nm = given["thermal_width_nm"]


def _zone(op: dict[str, Any]) -> Any:
    from kipy.board_types import Zone
    from kipy.proto.board.board_types_pb2 import ZoneType

    z = Zone()
    if op["keepout"] is not None:
        z.type = ZoneType.ZT_RULE_AREA
        z.proto.rule_area_settings.SetInParent()  # replaces the copper settings
        for name in op["keepout"]:
            setattr(z.proto.rule_area_settings, name, True)
    _set_zone(z, op)
    return z


def _edge(op: dict[str, Any]) -> Any:
    """A line, arc or rectangle on Edge.Cuts."""
    from kipy.board_types import BoardArc, BoardRectangle, BoardSegment
    from kipy.geometry import Vector2
    from kipy.proto.common.types import GraphicFillType, StrokeLineStyle

    points = [Vector2.from_xy(x, y) for x, y in op["points"]]
    item: Any
    if op["shape"] == "rect":
        item = BoardRectangle()
        item.top_left, item.bottom_right = points
    elif op["shape"] == "arc":
        item = BoardArc()
        item.start, item.mid, item.end = points
    else:
        item = BoardSegment()
        item.start, item.end = points
    item.layer = _layer("Edge.Cuts")
    look = item.proto.shape.attributes
    look.stroke.width.value_nm = op["width_nm"]
    look.stroke.style = StrokeLineStyle.SLS_SOLID
    look.fill.fill_type = GraphicFillType.GFT_UNFILLED
    return item


def _turn_exactly() -> None:
    """Replaces kipy's point rotation, which cuts off decimals. Points then end up 1 nm off,
    and KiCad 10.0.9 reports the footprint as different from its library copy."""
    from kipy.geometry import Vector2

    from kicad_mcp import _core

    def rotate(self: Any, angle: Any, center: Any) -> Any:
        self.x, self.y = _core.turn_nm(self.x, self.y, center.x, center.y, angle.degrees)
        return self

    Vector2.rotate = rotate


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


def _check_present(board: Any, uuids: list[str]) -> None:
    """Fails when an item to delete is gone: KiCad skips ids it does not know without saying so."""
    from kipy.errors import ApiError
    from kipy.proto.common.envelope_pb2 import ApiStatusCode
    from kipy.proto.common.types import KIID

    try:
        found = {i.id.value for i in board.get_items_by_id([KIID(value=u) for u in uuids])}
    except ApiError as exc:
        if exc.code == ApiStatusCode.AS_UNHANDLED:
            return  # KiCad 9 cannot look items up by id
        raise
    if not found.issuperset(uuids):
        raise RuntimeError("the items to delete are no longer on the board. Read it again and retry.")


def apply_ops(board: Any, ops: list[dict[str, Any]]) -> dict[str, int]:
    """Carries out a plan from the Rust core on a kipy board, inside a commit
    the caller opened. Each op already holds KiCad's units and ids."""
    from kipy.board_types import Net, Track, Via
    from kipy.geometry import Angle, Vector2
    from kipy.proto.common.types import KIID

    _turn_exactly()
    done = {"moved": 0, "flipped": 0, "tracks": 0, "vias": 0, "zones": 0, "outline": 0, "deleted": 0, "locked": 0, "labels": 0}
    by_id = {
        op["uuid"]: op for op in ops if op["op"] in ("move", "lock", "edit_zone", "label")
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
        elif kind == "label":
            fp = items[op["uuid"]]
            text = fp.reference_field.text
            text.position = Vector2.from_xy(op["x_nm"], op["y_nm"])
            text.attributes.angle = op["rotation_deg"]
            if "size_nm" in op:
                text.attributes.size = Vector2.from_xy(op["size_nm"], op["size_nm"])
                text.attributes.stroke_width = op["thickness_nm"]
            updated.append(fp)
            done["labels"] += 1
        elif kind == "edit_zone":
            item = items[op["uuid"]]
            _set_zone(item, op)
            updated.append(item)
            done["zones"] += 1
    if updated:
        board.update_items(updated)

    for op in ops:
        if op["op"] == "delete":
            _check_present(board, op["uuids"])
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
        elif op["op"] == "edge":
            new.append(_edge(op))
            done["outline"] += 1
    if new:
        board.create_items(new)
    return {k: v for k, v in done.items() if v}


def _is_busy(exc: Exception) -> bool:
    """Whether KiCad got the request but could not answer it now."""
    from kipy.proto.common import ApiStatusCode

    return (
        isinstance(exc, KiCadBusy)
        or getattr(exc, "code", None) in (ApiStatusCode.AS_BUSY, ApiStatusCode.AS_NOT_READY)
        or ("receiving reply" in str(exc) and "Timed out" in str(exc))
    )


def _alone(method: Any) -> Any:
    """One use of the connection at a time: tools run on several threads, and a second
    request on the connection would cancel the one that waits for its answer."""

    @functools.wraps(method)
    def run(self: KiCadLink, *args: Any, **kwargs: Any) -> Any:
        with self._in_use:
            return method(self, *args, **kwargs)

    return run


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
        self._in_use = threading.RLock()

    def _connect(self) -> Any:
        if self._kicad is None:
            from kipy import KiCad

            self._kicad = KiCad(
                socket_path=self._socket_path,
                client_name="kicad-mcp",
                timeout_ms=self._timeout_ms,
            )
        return self._kicad

    def _boards(self) -> list[Any]:
        """The boards open in KiCad. Every use of the connection starts here: a KiCad that
        was restarted refuses the old connection, so this makes a new one and asks again.
        It only reads, so asking twice is safe."""
        from kipy.proto.common.types import DocumentType

        reused = self._kicad is not None
        try:
            return list(self._connect().get_open_documents(DocumentType.DOCTYPE_PCB))
        except Exception as exc:
            self._kicad = None  # a late answer must not reach the next request
            if _is_busy(exc):
                raise KiCadBusy from exc
            if not reused:
                raise
        return self._boards()

    def session(self) -> tuple[str, ...]:
        """Differs once KiCad was restarted or another board was opened."""
        with self._soon():
            boards = self._boards()
            # KiCad makes a new token each time it starts.
            token = self._connect()._client._kicad_token
            return (token, *(p for b in boards[:1] for p in (b.project.path, b.board_filename)))

    @contextmanager
    def _soon(self) -> Iterator[None]:
        """The connection, unless a long step such as a zone refill has it."""
        if not self._in_use.acquire(timeout=self._timeout_ms / 1000):
            raise KiCadBusy
        try:
            yield
        finally:
            self._in_use.release()

    def collect(self) -> Facts:
        try:
            with self._soon():
                return self._collect()
        except KiCadBusy as exc:
            return Facts(error=str(exc))

    def _collect(self) -> Facts:
        from kipy.proto.common.types import DocumentType

        try:
            boards = self._boards()
            kicad = self._connect()
            version = kicad.get_version()
            api = kicad.get_api_version()
            # KiCad 9 and 10 answer this with an error or an empty list.
            try:
                schematics = kicad.get_open_documents(DocumentType.DOCTYPE_SCHEMATIC)
            except Exception:
                schematics = []
        except Exception as exc:  # kipy raises its own ConnectionError and ApiError
            self._kicad = None  # reconnect next time
            if _is_busy(exc):
                raise KiCadBusy from exc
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

    @_alone
    def design_inputs(self) -> DesignInputs:
        """Fetches the open board as text, which includes unsaved edits, and the project location."""
        board = self._board()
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
        if not self._boards():
            raise RuntimeError("no board is open in the PCB editor")
        try:
            return self._connect().get_board()
        except Exception:
            self._kicad = None
            raise

    @_alone
    def apply_plan(
        self, ops: list[dict[str, Any]], message: str, session: tuple[str, ...]
    ) -> dict[str, int]:
        """Applies the plan as one commit, so one undo in KiCad reverts all of it.
        session: what `session` gave when the board was read for this plan."""
        if self.session() != session:
            raise RuntimeError("it was restarted or another board was opened meanwhile, so call this again")
        board = self._board()
        commit = board.begin_commit()
        try:
            done = apply_ops(board, ops)
        except Exception:
            board.drop_commit(commit)
            raise
        board.push_commit(commit, message)
        return done

    @_alone
    def refill_zones(self) -> None:
        self._board().refill_zones(block=True, max_poll_seconds=120.0)

    @_alone
    def net_classes(self, nets: list[str]) -> dict[str, dict[str, Any]]:
        """The class KiCad applies to each net, with its values. Leaves out unknown nets."""
        from kipy.board_types import Net

        found = self._board().get_netclass_for_nets([Net(name=n) for n in nets])
        out: dict[str, dict[str, Any]] = {}
        for net, net_class in found.items():
            p = net_class.proto
            row = {"class": ", ".join(p.constituents) or p.name}
            for key, field in (
                ("clearance_nm", "clearance"),
                ("track_width_nm", "track_width"),
                ("diff_pair_width_nm", "diff_pair_track_width"),
                ("diff_pair_gap_nm", "diff_pair_gap"),
            ):
                if p.board.HasField(field):
                    row[key] = getattr(p.board, field).value_nm
            if p.board.HasField("via_stack"):
                via = p.board.via_stack
                row["via_drill_nm"] = via.drill.diameter.x_nm
                if via.copper_layers:
                    row["via_diameter_nm"] = via.copper_layers[0].size.x_nm
            out[net] = row
        return out

    @_alone
    def open_board_update(self) -> None:
        """Opens KiCad's Update PCB from Schematic dialog. KiCad does not answer until the
        user closes it, so running out of time means that it is open."""
        from kipy.errors import ConnectionError as NoReply
        from kipy.proto.common.commands.editor_commands_pb2 import RunActionStatus

        try:
            reply = self._connect().run_action("common.Control.updatePcbFromSchematic")
        except NoReply as exc:
            self._kicad = None  # the late answer must not reach the next request
            if "receiving reply" in str(exc) and "Timed out" in str(exc):
                return
            raise
        if reply.status != RunActionStatus.RAS_OK:
            raise RuntimeError("this KiCad has no such command")

    @_alone
    def save_board(self) -> None:
        self._board().save()

    @_alone
    def kicad_cli(self) -> str:
        """Path to the kicad-cli that belongs to the running KiCad."""
        try:
            return str(self._connect().get_kicad_binary_path("kicad-cli"))
        except Exception:
            import shutil

            from kicad_mcp import _core

            return shutil.which("kicad-cli") or _core.find_kicad_cli() or "kicad-cli"
