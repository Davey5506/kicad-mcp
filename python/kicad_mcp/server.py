"""The MCP server. Tools here pass data between Claude, KiCad and the Rust core."""

from __future__ import annotations

import asyncio
import json
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager
from typing import Annotated, Any, Literal

from mcp.server.mcpserver import Image, MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp.types import ToolAnnotations
from pydantic import BaseModel, Field

from kicad_mcp import _core, autoroute as router
from kicad_mcp.build import versions
from kicad_mcp.link import DesignInputs, KiCadBusy, KiCadLink, Link

INSTRUCTIONS = """\
Works with a running KiCad project: the live board in the PCB editor and the
schematic read from its files.

Before acting on any request about the design, call `design_snapshot` and read
it: it gives the board size and layers, the parts, the nets and any places where
the schematic and board disagree. Use `get_component`, `get_net`,
`list_components`, `list_nets` and `design_findings` for detail. Call
`design_snapshot` with refresh=true after the user changes the design in KiCad.
If anything fails, call `status` to see whether KiCad is reachable. Tell the user
about any `notice` in a result.

Lists come as `columns` and `rows`. `every_row` holds what all shown rows share,
and a column that would be empty is left out. `total` above `shown` means there
is more: narrow the call with filter or area before raising limit. Ask for the
part of a large board you are working on, not all of it.

Edits (`move_footprints`, `arrange_footprints`, `add_tracks`, `add_routes`, `add_via`,
`delete_routing`, `set_locked`, `add_zone`, `edit_zone`, `delete_zone`, `move_labels`) work in
millimetres on the live board. Each one
is checked first and applied as a single step the user can undo with Ctrl+Z in
KiCad. Use dry_run=true to show the user a plan and its warnings before a large
change. Edits are not saved until `save_board` is called; ask the user first.
`add_zone` pours copper such as a ground plane over the whole board unless points
are given; look at `list_zones` first and change a zone that is already there.
`set_board_outline` draws the board's edge. `get_design_rules` gives the track widths,
via sizes and clearances to route with; changing the rules is up to the user in Board Setup.
After a schematic change, `update_board_from_schematic` shows what the board lacks
and opens KiCad's update dialog, where the user confirms it.
After edits, `run_drc` checks the board with KiCad's own rules. `run_erc` checks
the schematic and `export_fabrication` writes Gerbers, drill, placement, BOM and
STEP files.

`autoroute` routes the whole board with KiCadRoutingTools on a copy. It takes
minutes: call `autoroute_status` until it is done, tell the user what KiCad's
rule check says about the result, then `apply_autoroute` puts it on the live
board. Place the parts and draw the outline first. It follows the rules in the
saved project, so have the user save after changing design rules.

Schematics are made and changed in their files, so KiCad need not be running.
To draw one: `create_schematic` for a new project, `search_symbols` and
`get_symbol` to pick parts and learn their pins, then one `edit_schematic` call
with all parts and all nets together, because parts are placed by what they
connect to. Give every part a `block`, named after what that part of the circuit does, with
each chip's capacitors and resistors in the chip's block. `search_footprints` and `get_footprint` find the footprint for a part, and
`copy_footprint` makes a version with other holes or pads. Leave positions out unless the user cares about them. Look at the
result with `view_schematic`, check it with `run_erc` and fix what either shows.
Give every net that matters a name, supply each power net from somewhere
(power_flag=true where power enters through a connector) and mark unused pins
with no_connect. Pass `project` for any project that is not open in KiCad. Work
out component values and pinouts from datasheets, not from memory, and tell the
user what you assumed.
"""

READ_ONLY = ToolAnnotations(readOnlyHint=True, openWorldHint=False)
EDIT = ToolAnnotations(readOnlyHint=False, destructiveHint=False, idempotentHint=False, openWorldHint=False)
DOWNLOAD = ToolAnnotations(readOnlyHint=False, destructiveHint=False, idempotentHint=True, openWorldHint=True)
DELETE = ToolAnnotations(readOnlyHint=False, destructiveHint=True, idempotentHint=False, openWorldHint=False)
WRITE_FILES = ToolAnnotations(readOnlyHint=False, destructiveHint=False, idempotentHint=True, openWorldHint=False)

CHECK_TIMEOUT_S = 900
ZONE_SETTINGS = {
    "zone", "net", "layers", "points", "clearance_mm", "min_thickness_mm", "thermal_gap_mm",
    "thermal_width_mm", "pads", "priority", "name",
}  # fmt: skip
OUTLINE_SETTINGS = {
    "width_mm", "height_mm", "x_mm", "y_mm", "points", "corner_radius_mm", "replace",
}  # fmt: skip
PICTURE_WIDTH = 1500

Pads = Literal["thermal", "solid", "none", "thermal_for_through_hole"]
Area = Annotated[
    tuple[float, float, float, float],
    Field(description="Only this rectangle of the board: [x1, y1, x2, y2] in mm"),
]


class Move(BaseModel):
    """Where one footprint should go. Leave out what should stay the same."""

    reference: str = Field(description="Reference designator, such as R12")
    x_mm: float | None = Field(None, description="New X position in mm")
    y_mm: float | None = Field(None, description="New Y position in mm")
    dx_mm: float | None = Field(None, description="Shift in X, in mm")
    dy_mm: float | None = Field(None, description="Shift in Y, in mm (positive is down)")
    rotation_deg: float | None = Field(None, description="New rotation in degrees, counterclockwise")
    rotate_by_deg: float | None = Field(None, description="Turn by this many degrees")
    side: Literal["top", "bottom"] | None = Field(None, description="Board side")


class LabelMove(BaseModel):
    """A part's reference text. Without a position, it goes to the nearest clear place."""

    reference: str = Field(description="The part whose label to move, such as R12")
    x_mm: float | None = Field(None, description="Centre of the text on the board")
    y_mm: float | None = Field(None, description="Centre of the text on the board")
    rotation_deg: float | None = Field(None, description="Only with a position")
    size_mm: float | None = Field(None, description="New letter height and width")


class Route(BaseModel):
    """One path of a net."""

    net: str
    points: list[tuple[float, float] | tuple[float, float, str]] = Field(
        description="The path as [x_mm, y_mm]. [x_mm, y_mm, layer] puts a via there and goes on "
        "on that layer. A single point with a layer is a via alone"
    )
    layer: str = Field("F.Cu", description="Layer the path starts on")
    width_mm: float = 0.25
    via_diameter_mm: float = 0.6
    via_drill_mm: float = 0.3


class NewPart(BaseModel):
    """A symbol to add."""

    lib_id: str = Field(description="Library and symbol, such as Device:R, from search_symbols")
    reference: str | None = Field(None, description="Such as R1. Needed to connect it in the same call; numbered automatically if left out")
    value: str | None = Field(None, description="Such as 10k. Default: the symbol's own value")
    footprint: str | None = Field(None, description="Such as Resistor_SMD:R_0603_1608Metric")
    fields: dict[str, str] | None = Field(None, description="Other fields, such as MPN")
    unit: int | None = Field(None, description="Only this unit of a multi-unit part. Default: all of them")
    x_mm: float | None = Field(None, description="Position on the sheet. Default: placed next to what it connects to")
    y_mm: float | None = Field(None, description="Position on the sheet, positive is down")
    rotation_deg: Literal[0, 90, 180, 270] | None = Field(None, description="Counterclockwise")
    mirror: Literal["x", "y"] | None = Field(None, description="y swaps left and right, x swaps top and bottom")
    dnp: bool | None = Field(None, description="Do not populate")
    block: str | None = Field(
        None,
        description="Title of the block to draw it in, such as POWER: USB 5 V TO 3.3 V. Parts of a block sit together under its title; labels join blocks",
    )


class PartUpdate(BaseModel):
    """Changes to a part on the sheet. Leave out what should stay the same. A moved part keeps its connections."""

    reference: str = Field(description="The part to change, such as R1")
    new_reference: str | None = None
    value: str | None = None
    footprint: str | None = None
    fields: dict[str, str] | None = None
    dnp: bool | None = None
    unit: int | None = Field(None, description="Which unit to move. Default: 1")
    x_mm: float | None = None
    y_mm: float | None = None
    rotation_deg: Literal[0, 90, 180, 270] | None = None
    mirror: Literal["x", "y"] | None = None


class PadChange(BaseModel):
    """New holes or sizes for the pads that fit both pads and hole_mm. Without either, for all pads."""

    pads: list[str] = Field([], description="Pad numbers, such as 1 or 19. Every pad with that number is changed")
    hole_mm: float | None = Field(None, description="Only pads whose round hole has this diameter now")
    new_hole_mm: float | None = Field(None, description="New hole diameter. Pads without a hole are skipped")
    new_size_mm: tuple[float, float] | None = Field(None, description="New width and height of the copper")


class NetPins(BaseModel):
    """Pins to join into one net."""

    pins: list[str] = Field(description="Pins as part.number or part.name, such as R1.2 or U1.VOUT. A name covers every pin with it, such as U1.GND")
    net: str | None = Field(None, description="Net name. Joins the net of that name if there is one. Left out: KiCad names it")
    style: Literal["auto", "wire", "label", "global", "power"] = Field(
        "auto",
        description="auto: power symbols for names like GND or +3V3, else short wires, else labels. global: labels that reach other sheets",
    )
    power_flag: bool = Field(False, description="Add a PWR_FLAG, for a supply that enters through a connector or passive part")


class Note(BaseModel):
    """Text on the sheet."""

    text: str
    x_mm: float | None = None
    y_mm: float | None = None


class DesignCache:
    """Holds the last design the Rust core read. Thread safe."""

    def __init__(self, link: Link) -> None:
        self._link = link
        self._lock = threading.Lock()
        self._design: Any = None
        self._session: tuple[str, ...] = ()
        self.last_error: str | None = None
        self.unsure = False  # KiCad was too busy to say whether the design is current

    def load(self) -> Any:
        return self.fresh()[0]

    def fresh(self) -> tuple[Any, tuple[str, ...]]:
        """The design as it is now, and the KiCad session it came from."""
        with self._lock:
            # Taken first: a restart in between is then noticed by the next call.
            session = self._ask(self._link.session)
            inputs = self._ask(self._link.design_inputs)
            self._design = _core.read_design(**inputs.as_kwargs())
            self._session = session
            self.unsure = False
            self.last_error = None
            return self._design, session

    def _ask(self, question: Callable[[], Any]) -> Any:
        try:
            return question()
        except Exception as exc:
            self.last_error = f"Could not reach KiCad: {exc or type(exc).__name__}"
            raise ToolError(self.last_error + ". Call `status` for help.") from exc

    def forget(self) -> None:
        with self._lock:
            self._design = None

    def get(self, refresh: bool = False) -> Any:
        """The design, read again if KiCad was restarted or has another board open."""
        with self._lock:
            design = self._design
            if design is not None and not refresh and self._current():
                return design
        return self.load()

    def _current(self) -> bool:
        try:
            same = self._link.session() == self._session
            self.unsure = False
            return same
        except KiCadBusy:
            self.unsure = True  # `shown` says so
            return True
        except Exception as exc:
            self.last_error = f"Could not reach KiCad: {exc or type(exc).__name__}"
            raise ToolError(self.last_error + ". Call `status` for help.") from exc


def create_server(link: Link | None = None, preload: bool = True) -> MCPServer:
    link = link or KiCadLink()
    cache = DesignCache(link)
    jobs: list[router.Job] = []  # the autorouter run, if there is one

    @asynccontextmanager
    async def lifespan(_server: MCPServer) -> AsyncIterator[None]:
        # Read the design as soon as the server starts, without holding up the
        # handshake. A failure here is fine: the first tool call tries again.
        task = None
        if preload:
            task = asyncio.create_task(asyncio.to_thread(_try_load, cache))
        try:
            yield
        finally:
            if task is not None:
                task.cancel()
            if jobs:
                jobs.pop().close()

    server = MCPServer(
        name="kicad", instructions=INSTRUCTIONS, version=_core.__version__, lifespan=lifespan
    )

    @server.tool(title="KiCad status", annotations=READ_ONLY)
    def status() -> dict[str, Any]:
        """Report whether KiCad is reachable, what is open and what this version supports."""
        return _core.build_status(**link.collect().as_kwargs(), **versions())

    def shown(text: str, notice: str | None = None) -> dict[str, Any]:
        """What a read tool returns, with a notice when there is something to know about it."""
        busy = (
            "KiCad is busy, for example with an open dialog. This was read earlier and may be "
            "old, or from another board if the user opened one since."
        )
        notices = [n for n in (notice, busy if cache.unsure else None) if n]
        return {**({"notice": " ".join(notices)} if notices else {}), **json.loads(text)}

    @server.tool(title="Design snapshot", annotations=READ_ONLY)
    def design_snapshot(refresh: bool = False) -> dict[str, Any]:
        """Summarize the schematic and the live board: size, layers, parts, nets and the
        places where the schematic and board disagree. Read this before acting on a request.

        refresh: read KiCad again instead of using the copy taken earlier.
        """
        return shown(cache.get(refresh).summary(), _core.outdated(**versions()))

    @server.tool(title="Component details", annotations=READ_ONLY)
    def get_component(reference: str, filter: str = "", limit: int = 200) -> dict[str, Any]:
        """Show one part as the schematic and the board see it: value, footprint, position,
        findings, and each pin's name, net and pad position on the board in mm, ready for
        add_tracks. A pin without a position has no pad on the board. schematic_net appears where
        the schematic names the net differently, and board.reference where the board names the
        part differently; edits use the board's names. reference: such as R12 or U3.
        filter: only pins with this text in the number, name or net. limit: most pins to return."""
        found = cache.get().component(reference, filter, max(1, limit))
        if found is None:
            raise ToolError(f"No part {reference}. Use list_components to see what exists.")
        return shown(found)

    @server.tool(title="Net details", annotations=READ_ONLY)
    def get_net(name: str, filter: str = "", area: Area | None = None, limit: int = 100) -> dict[str, Any]:
        """Show one net: its tracks, vias and zones, and each pad's position in mm, size and copper
        layers, ready for add_tracks. A pad without a position is only in the schematic.
        board_net appears where the board has the pad on another net. name: the exact net name,
        such as GND or /SDA. filter: only pads with this text in the part or pin name.
        limit: most pads to return."""
        found = cache.get().net(name, filter, area, max(1, limit))
        if found is None:
            raise ToolError(f"No net named {name!r}. Use list_nets to search.")
        return shown(found)

    @server.tool(title="List components", annotations=READ_ONLY)
    def list_components(filter: str = "", area: Area | None = None, limit: int = 100) -> dict[str, Any]:
        """List parts with value, footprint and board position; a part without a position is not on
        the board. filter: text to match in the reference, value or footprint.
        limit: most rows to return."""
        return shown(cache.get().list_components(filter, area, max(1, limit)))

    @server.tool(title="List nets", annotations=READ_ONLY)
    def list_nets(
        filter: str = "", area: Area | None = None, unrouted: bool = False, limit: int = 100
    ) -> dict[str, Any]:
        """List nets with their pin count and copper. filter: text to match in the name.
        area: nets with a pad there. unrouted: only nets with several pads and no copper at all;
        for partly routed nets use run_drc with show=["unconnected"]. limit: most rows to return."""
        return shown(cache.get().list_nets(filter, area, unrouted, max(1, limit)))

    @server.tool(title="Design findings", annotations=READ_ONLY)
    def design_findings(
        severity: Literal["error", "warning", "info"] | None = None, filter: str = "", limit: int = 50
    ) -> dict[str, Any]:
        """List the places where the schematic and board disagree, and other notes, with a count
        by kind. severity: only this level. filter: text to match, such as a reference or a kind.
        limit: most rows to return."""
        return shown(cache.get().findings(severity, filter, max(1, limit)))

    def edit(request: dict[str, Any], dry_run: bool) -> dict[str, Any]:
        # Plan against a fresh copy: the user may have changed the board.
        design, session = cache.fresh()
        return commit(json.loads(design.plan_edit(json.dumps(request))), session, dry_run)

    def commit(plan: dict[str, Any], session: tuple[str, ...], dry_run: bool) -> dict[str, Any]:
        if plan["errors"]:
            raise ToolError("Nothing was changed. " + " ".join(plan["errors"]))
        if not plan["ops"]:
            raise ToolError(" ".join(["Nothing to change.", *plan["warnings"]]))
        result = {"summary": plan["summary"], "warnings": plan["warnings"]}
        if dry_run:
            result.update(applied=False, planned=plan["preview"])
            return result
        try:
            done = link.apply_plan(plan["ops"], plan["summary"], session)
        except Exception as exc:
            raise ToolError(f"KiCad refused the edit, so nothing was changed: {exc}") from exc
        _try_load(cache)
        result.update(applied=True, changed=done, undo="Ctrl+Z in KiCad undoes this as one step.")
        return result

    @server.tool(title="Update board from schematic", annotations=EDIT)
    async def update_board_from_schematic(
        open_dialog: bool = True,
        saved_in_kicad: bool = False,
        even_if_same: bool = False,
        limit: int = 50,
    ) -> dict[str, Any]:
        """List what the live board lacks from the schematic (parts, footprints, values, nets) and
        open KiCad's Update PCB from Schematic dialog. KiCad cannot run the update without the
        user, who checks the list there and clicks Update PCB, then Close. Until it is closed,
        tools cannot reach KiCad. Afterwards call this with open_dialog=false to confirm.
        Other fields, such as the datasheet or do-not-populate, are not compared.
        Tell the user the notes before they click. `hold` says why the dialog was not opened.
        saved_in_kicad: set only after the user has saved or reverted the schematic in an open
        Schematic Editor. even_if_same: open the dialog although no difference was found."""
        design = await asyncio.to_thread(cache.load)
        found = design.board_updates(saved_in_kicad, max(1, limit))
        if found is None:
            raise ToolError("No schematic was read, so there is nothing to update from. See design_snapshot.")
        result = {**json.loads(found), "dialog_opened": False}
        if not open_dialog:
            del result["hold"]  # only matters for opening the dialog
            return result
        if result["hold"] or not (result["changes"]["total"] or even_if_same):
            return result
        try:
            await asyncio.to_thread(link.open_board_update)
        except Exception as exc:
            raise ToolError(
                f"KiCad could not open the dialog: {exc}. Ask the user to run Tools > Update PCB from Schematic (F8)."
            ) from exc
        cache.forget()  # the user is about to change the board
        result["dialog_opened"] = True
        result["next"] = (
            "Ask the user to check the list in KiCad, click Update PCB and then Close. If KiCad shows "
            "an error instead, ask what it says. Then call this again with open_dialog=false. "
            "This also opens the Schematic Editor; have the user close it before the next edit_schematic."
        )
        return result

    @server.tool(title="Move footprints", annotations=EDIT)
    def move_footprints(moves: list[Move], dry_run: bool = False) -> dict[str, Any]:
        """Move, rotate or flip footprints. Positions are in mm in KiCad's board coordinates
        (Y grows downward). Warns about courtyard overlaps and parts off the board."""
        request = {"kind": "move", "moves": [m.model_dump(exclude_none=True) for m in moves]}
        return edit(request, dry_run)

    @server.tool(title="Move labels", annotations=EDIT)
    def move_labels(labels: list[LabelMove] | None = None, dry_run: bool = False) -> dict[str, Any]:
        """Move the reference texts of parts on the silkscreen, such as R12. Without labels, every
        one that touches a pad, other silkscreen or the board's edge goes to the nearest clear place.
        This clears most silk_overlap and silk_over_copper warnings of run_drc."""
        request: dict[str, Any] = {"kind": "labels"}
        if labels is not None:
            request["labels"] = [m.model_dump(exclude_none=True) for m in labels]
        return edit(request, dry_run)

    @server.tool(title="Arrange footprints", annotations=EDIT)
    def arrange_footprints(
        references: list[str],
        pattern: Literal["grid", "row", "column"] = "grid",
        columns: int | None = None,
        pitch_mm: float | None = None,
        x_mm: float | None = None,
        y_mm: float | None = None,
        rotation_deg: float | None = None,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Lay footprints out in a grid, row or column, in reference order. pitch_mm: spacing,
        by default the largest courtyard plus 0.5 mm. x_mm, y_mm: the first part's position,
        by default the top left of the group. rotation_deg: give all the same rotation."""
        request = {"kind": "arrange", "references": references, "pattern": pattern}
        for key, value in (
            ("columns", columns),
            ("pitch_mm", pitch_mm),
            ("x_mm", x_mm),
            ("y_mm", y_mm),
            ("rotation_deg", rotation_deg),
        ):
            if value is not None:
                request[key] = value
        return edit(request, dry_run)

    @server.tool(title="Add tracks", annotations=EDIT)
    def add_tracks(
        net: str,
        points: list[tuple[float, float]],
        layer: str = "F.Cu",
        width_mm: float = 0.25,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Route a net as straight segments through the points, given as [x_mm, y_mm].
        Refuses a path that touches copper of another net. get_net and get_component give pad
        positions. For more than one path, or one with vias, use add_routes."""
        request = {"kind": "tracks", "net": net, "points": points, "layer": layer, "width_mm": width_mm}
        return edit(request, dry_run)

    @server.tool(title="Add routes", annotations=EDIT)
    def add_routes(routes: list[Route], dry_run: bool = False) -> dict[str, Any]:
        """Route several paths of any nets, with vias, as one step. Send all paths you have worked
        out in one call. Nothing is added if any path touches another net's copper, on the board or
        in the same call. Clearances are not checked here: use run_drc afterwards, and take
        widths and via sizes from get_design_rules."""
        request = {"kind": "tracks", "routes": [r.model_dump() for r in routes]}
        return edit(request, dry_run)

    @server.tool(title="Add via", annotations=EDIT)
    def add_via(
        net: str,
        x_mm: float,
        y_mm: float,
        diameter_mm: float = 0.6,
        drill_mm: float = 0.3,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Add a through via on a net."""
        request = {
            "kind": "via",
            "net": net,
            "x_mm": x_mm,
            "y_mm": y_mm,
            "diameter_mm": diameter_mm,
            "drill_mm": drill_mm,
        }
        return edit(request, dry_run)

    @server.tool(title="Delete routing", annotations=DELETE)
    def delete_routing(
        net: str | None = None,
        layer: str | None = None,
        include_vias: bool = True,
        area: Annotated[
            tuple[float, float, float, float] | None,
            Field(description="Only vias centred in this rectangle and tracks with their whole centre line in it: [x1, y1, x2, y2] in mm"),
        ] = None,
        points: Annotated[
            list[tuple[float, float]] | None,
            Field(description="Only tracks and vias under these points, as [x_mm, y_mm]"),
        ] = None,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Remove tracks, and vias when no layer is given. Give a net, an area, points or a mix;
        only what fits all of them goes. For one wrong segment, give a point on it. Locked tracks
        and vias stay. dry_run lists what would go."""
        request: dict[str, Any] = {"kind": "delete_routing", "include_vias": include_vias}
        given = {"net": net, "layer": layer, "area": area, "points": points}
        request.update({k: v for k, v in given.items() if v is not None})
        return edit(request, dry_run)

    @server.tool(title="Lock or unlock footprints", annotations=EDIT)
    def set_locked(references: list[str], locked: bool = True, dry_run: bool = False) -> dict[str, Any]:
        """Lock footprints so they cannot be moved, or unlock them."""
        return edit({"kind": "lock", "references": references, "locked": locked}, dry_run)

    @server.tool(title="List zones", annotations=READ_ONLY)
    def list_zones(net: str | None = None, area: Area | None = None, limit: int = 50) -> dict[str, Any]:
        """List copper zones (pours) and rule areas with their id, layers, clearance, other settings
        and outline. filled: the separate pieces of copper on each layer and their total area, as
        last filled; a net split into many pieces needs vias or a smaller clearance. If the count
        looks wrong right after an edit, refill_zones once more: KiCad sometimes keeps loose islands.
        net: only zones on this net. limit: most rows to return."""
        return shown(cache.get().list_zones(net, area, max(1, limit)))

    @server.tool(title="Design rules", annotations=READ_ONLY)
    def get_design_rules(
        nets: list[str] | None = None, filter: str = "", limit: int = 50
    ) -> dict[str, Any]:
        """Show the project's design rules: the board's minimums, net classes, which nets get which
        class, custom rules and checks that are switched off. A minimum that is not listed is zero;
        KiCad uses the larger of a minimum and the class value. Look here for track width, via size
        and clearance before routing. nets: also show the class and values KiCad applies to these
        nets, such as ["GND", "/USB_DP"]; custom rules can still override them. filter: text to match
        in class, net or rule names. limit: most rows in each list."""
        live = None
        if nets:
            try:
                live = json.dumps(link.net_classes(nets))
            except Exception:
                live = None  # the core says that KiCad did not answer
        return shown(cache.get().design_rules(nets or [], live, filter, max(1, limit)))

    @server.tool(title="Set board outline", annotations=DELETE)
    async def set_board_outline(
        width_mm: float | None = None,
        height_mm: float | None = None,
        x_mm: float | None = None,
        y_mm: float | None = None,
        points: list[tuple[float, float]] | None = None,
        corner_radius_mm: float = 0,
        replace: bool = False,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Draw the board outline on Edge.Cuts: a rectangle, or any straight-sided shape from points
        as [x_mm, y_mm]. x_mm and y_mm: the rectangle's top left corner, by default that of the
        present outline. corner_radius_mm rounds every corner. replace: needed when there is an
        outline; only the outer shape is replaced, cut-outs inside it stay. Warns about parts and
        copper outside it or closer to the edge than the design rules allow. Use dry_run=true first
        when parts are placed. Refills the zones."""
        settings = {k: v for k, v in locals().items() if k in OUTLINE_SETTINGS}
        return await zone_edit("outline", settings, dry_run, "outline")

    async def zone_edit(
        kind: str, settings: dict[str, Any], dry_run: bool, what: str = "zone"
    ) -> dict[str, Any]:
        """An edit that changes how the zones fill, with the refill after it."""
        request = {"kind": kind, **{k: v for k, v in settings.items() if v is not None}}
        result = await asyncio.to_thread(edit, request, dry_run)
        if dry_run:
            return result
        try:
            await asyncio.to_thread(link.refill_zones)
        except Exception as exc:
            result["warnings"].append(f"The {what} is changed, but KiCad could not refill the zones: {exc}")
        await asyncio.to_thread(_try_load, cache)
        result["undo"] = "Ctrl+Z in KiCad. The refill may be an undo step of its own."
        return result

    @server.tool(title="Add zone", annotations=EDIT)
    async def add_zone(
        net: str,
        layers: list[str],
        points: list[tuple[float, float]] | None = None,
        clearance_mm: float = 0.2,
        min_thickness_mm: float = 0.25,
        thermal_gap_mm: float = 0.25,
        thermal_width_mm: float = 0.3,
        pads: Pads = "thermal",
        priority: int = 0,
        name: str = "",
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Pour copper for a net on one or more layers, such as GND on ["F.Cu", "B.Cu"], and refill.
        points: the corners as [x_mm, y_mm]; without them the zone covers the board outline's
        rectangle, and KiCad keeps the copper inside the real edge. clearance_mm: gap to other
        nets; KiCad uses the larger of this and the net's own rule. thermal_gap_mm and
        thermal_width_mm: the gap and spokes around pads. priority: the higher zone wins an overlap."""
        return await zone_edit("add_zone", {k: v for k, v in locals().items() if k in ZONE_SETTINGS}, dry_run)

    @server.tool(title="Change zone", annotations=EDIT)
    async def edit_zone(
        zone: str,
        net: str | None = None,
        layers: list[str] | None = None,
        points: list[tuple[float, float]] | None = None,
        clearance_mm: float | None = None,
        min_thickness_mm: float | None = None,
        thermal_gap_mm: float | None = None,
        thermal_width_mm: float | None = None,
        pads: Pads | None = None,
        priority: int | None = None,
        name: str | None = None,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Change a zone's settings and refill; what you leave out stays as it is. zone: its id, the
        start of the id, or its name, from list_zones. layers and points replace the old ones."""
        return await zone_edit("edit_zone", {k: v for k, v in locals().items() if k in ZONE_SETTINGS}, dry_run)

    @server.tool(title="Delete zone", annotations=DELETE)
    async def delete_zone(zone: str, dry_run: bool = False) -> dict[str, Any]:
        """Remove one zone or rule area. zone: its id, the start of the id, or its name, from list_zones."""
        return await zone_edit("delete_zone", {"zone": zone}, dry_run)

    @server.tool(title="Refill zones", annotations=EDIT)
    async def refill_zones() -> dict[str, Any]:
        """Refill every copper zone on the live board, as KiCad's B key does."""
        try:
            await asyncio.to_thread(link.refill_zones)
        except Exception as exc:
            raise ToolError(f"KiCad could not refill the zones: {exc}") from exc
        await asyncio.to_thread(_try_load, cache)
        return {"summary": "Zones refilled."}

    @server.tool(title="Save board", annotations=WRITE_FILES)
    def save_board() -> dict[str, Any]:
        """Save the live board to its file. Ask the user before calling this."""
        try:
            link.save_board()
        except Exception as exc:
            raise ToolError(f"KiCad could not save the board: {exc}") from exc
        return {"summary": "Board saved."}

    def run_cli(
        kind: str,
        project: str | None = None,
        on_done: Any = None,
        inputs: DesignInputs | None = None,
        listing: dict[str, Any] | None = None,
        **options: Any,
    ) -> dict[str, Any]:
        try:
            if inputs is None:
                inputs = DesignInputs(project_path=project) if project else link.design_inputs()
            cli = link.kicad_cli()
        except Exception as exc:
            raise ToolError(f"Could not reach KiCad: {exc}. Call `status` for help.") from exc
        with tempfile.TemporaryDirectory(prefix="kicad-mcp-") as work_dir:
            try:
                prepared = _core.prepare_check(
                    kind=kind, work_dir=work_dir, cli=cli, **inputs.as_kwargs(), **options
                )
            except ValueError as exc:
                raise ToolError(str(exc)) from exc
            argv = json.loads(prepared)["argv"]
            flags = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
            try:
                proc = subprocess.run(
                    argv,
                    stdin=subprocess.DEVNULL,  # the server's own stdin carries the MCP messages
                    capture_output=True,
                    text=True,
                    errors="replace",
                    timeout=CHECK_TIMEOUT_S,
                    creationflags=flags,
                )
            except FileNotFoundError as exc:
                raise ToolError(f"kicad-cli was not found at {argv[0]}.") from exc
            except subprocess.TimeoutExpired as exc:
                raise ToolError(f"kicad-cli {kind} took longer than {CHECK_TIMEOUT_S} s.") from exc
            report = json.loads(prepared)["report"]
            report_text = None
            if report and Path(report).is_file():
                report_text = Path(report).read_text(encoding="utf-8", errors="replace")
            result = json.loads(
                _core.finish_check(
                    prepared,
                    exit_code=proc.returncode,
                    stdout=proc.stdout,
                    stderr=proc.stderr,
                    report_text=report_text,
                    **(listing or {}),
                )
            )
            # The work folder is gone after this, so take files out of it now.
            return on_done(result) if on_done else result

    @server.tool(title="Run DRC", annotations=READ_ONLY)
    async def run_drc(
        schematic_parity: bool = True,
        show: list[Literal["errors", "warnings", "unconnected", "parity"]] | None = None,
        filter: str = "",
        area: Area | None = None,
        limit: int = 25,
    ) -> dict[str, Any]:
        """Run KiCad's design rule check on the live board, unsaved edits included, with the
        project's rules. Always counts everything; the rest picks what is listed.
        schematic_parity: also compare the board with the schematic. show: only these, such as
        ["unconnected"] for the open connections. filter: text to match in the type or items,
        such as clearance, R12 or [GND]. limit: most rows in each list, errors first."""
        listing = {"show": show or [], "filter": filter, "area": area, "limit": max(1, limit)}
        return await asyncio.to_thread(run_cli, "drc", listing=listing, schematic_parity=schematic_parity)

    def check_copy(inputs: DesignInputs) -> dict[str, Any]:
        version = link.collect().kicad_version
        return run_cli("drc", inputs=inputs, schematic_parity=False, refill_zones_for=version)

    def current_job() -> router.Job:
        if not jobs:
            raise ToolError("No autorouter run. Start one with `autoroute`.")
        return jobs[0]

    @server.tool(title="Install the autorouter", annotations=DOWNLOAD)
    async def install_autorouter() -> dict[str, Any]:
        """Download KiCadRoutingTools (MIT, about 16 MB) from GitHub and the Python packages it
        needs from PyPI (about 60 MB) into the user's home folder. Ask the user before calling this."""
        try:
            return await asyncio.to_thread(router.install)
        except Exception as exc:
            raise ToolError(f"Could not install the autorouter: {exc}") from exc

    @server.tool(title="Autoroute the board", annotations=READ_ONLY)
    async def autoroute(replace_existing: bool = False) -> dict[str, Any]:
        """Start routing a copy of the live board; the board itself does not change. Parts stay
        where they are. Takes minutes: follow with `autoroute_status`.
        replace_existing: route from nothing instead of completing the present tracks.
        Locked tracks stay either way."""

        def start() -> None:
            if jobs and jobs[0].result is None and not jobs[0].wait(0):
                raise ToolError("The autorouter is already running. Use `autoroute_status` or `cancel_autoroute`.")
            if jobs:
                jobs.pop().close()
            try:
                jobs.append(router.Job(link.design_inputs(), replace_existing, link.kicad_cli()))
            except Exception as exc:
                raise ToolError(f"Could not start the autorouter: {exc}") from exc

        await asyncio.to_thread(start)
        return {"state": "running", "summary": "Routing a copy of the board. Call `autoroute_status`."}

    @server.tool(title="Autorouter status", annotations=READ_ONLY)
    async def autoroute_status(wait_s: int = 30) -> dict[str, Any]:
        """Wait up to wait_s seconds (at most 50) for the autorouter and report how far it is.
        When it is done, gives KiCad's rule check of the routed copy."""
        job = current_job()
        if not await asyncio.to_thread(job.wait, min(max(wait_s, 0), 50)):
            return {"state": "running", **job.progress()}
        try:
            result = await asyncio.to_thread(job.finish, check_copy)
        except Exception as exc:
            raise ToolError(f"The autorouter gave no usable result: {exc}") from exc
        return {"state": "done", **result["verdict"], "drc": result["drc"]}

    @server.tool(title="Apply the autorouted tracks", annotations=DELETE)
    async def apply_autoroute(accept_errors: bool = False, dry_run: bool = False) -> dict[str, Any]:
        """Put the finished autorouter result on the live board as one step that Ctrl+Z undoes.
        Refuses when routing added DRC errors or the board changed meanwhile.
        accept_errors: apply it despite new DRC errors."""
        job = current_job()
        if job.result is None:
            raise ToolError("The result is not ready. Call `autoroute_status` until it is done.")

        def apply() -> dict[str, Any]:
            verdict = job.result["verdict"]
            if not verdict["clean"] and not accept_errors:
                raise ToolError("Nothing was changed. " + verdict["summary"])
            session = link.session()
            live = link.design_inputs().board_text or ""
            plan = json.loads(_core.router_plan(job.inputs.board_text, live, job.result["routed"]))
            result = commit(plan, session, dry_run)
            if dry_run:
                result.pop("planned")  # over a thousand edits; the summary counts them
                return result
            jobs.pop().close()
            try:
                link.refill_zones()
            except Exception as exc:
                result["warnings"].append(f"The tracks are on the board, but KiCad could not refill the zones: {exc}")
            return result

        try:
            return await asyncio.to_thread(apply)
        except ValueError as exc:
            raise ToolError(str(exc)) from exc

    @server.tool(title="Cancel the autorouter", annotations=READ_ONLY)
    async def cancel_autoroute() -> dict[str, Any]:
        """Stop the autorouter and drop its result. The live board does not change."""
        job = current_job()
        jobs.clear()
        await asyncio.to_thread(job.close)
        return {"summary": "Autorouter stopped."}

    @server.tool(title="Run ERC", annotations=READ_ONLY)
    async def run_erc(
        project: str | None = None,
        show: list[Literal["errors", "warnings"]] | None = None,
        filter: str = "",
        limit: int = 25,
    ) -> dict[str, Any]:
        """Run KiCad's electrical rules check on the saved schematic. Always counts everything.
        project: path of the project if it is not the one open in KiCad. show: list only these.
        filter: text to match in the type, sheet or items. limit: most rows, errors first."""
        listing = {"show": show or [], "filter": filter, "limit": max(1, limit)}
        return await asyncio.to_thread(run_cli, "erc", project, listing=listing)

    @server.tool(title="Export fabrication files", annotations=WRITE_FILES)
    async def export_fabrication(
        outputs: list[Literal["gerbers", "drill", "pos", "bom", "step"]] | None = None,
        output_dir: str = "fab",
    ) -> dict[str, Any]:
        """Write fabrication files from the live board: gerbers (with the board's plot
        settings), drill, pos (placement CSV), bom (from the schematic) and step.
        output_dir: absolute, or relative to the project folder. Default: all but step."""
        results = []
        for kind in outputs or ["gerbers", "drill", "pos", "bom"]:
            results.append(await asyncio.to_thread(run_cli, kind, output_dir=output_dir))
        return {
            "passed": all(r.get("passed") for r in results),
            "summary": " ".join(r["summary"] for r in results),
            "results": results,
        }

    def schematic(project: str | None = None) -> Any:
        facts = link.collect()
        where: dict[str, Any] = {"project_path": project}
        if project is None:
            where = {
                "project_path": facts.project_path,
                "project_name": facts.project_name,
                "board_filename": facts.boards[0] if facts.boards else None,
            }
        return _core.Schematic(cli=link.kicad_cli(), kicad_version=facts.kicad_version, **where)

    def ask(run: Any) -> dict[str, Any]:
        try:
            return json.loads(run())
        except ValueError as exc:
            raise ToolError(str(exc)) from exc

    @server.tool(title="Search symbols", annotations=READ_ONLY)
    def search_symbols(query: str, limit: int = 15, project: str | None = None) -> dict[str, Any]:
        """Search the installed KiCad symbol libraries by name, keyword and description. Every
        word must match. query: such as "ldo 3.3 sot-23", "STM32F103" or "resistor"."""
        return ask(lambda: schematic(project).search(query, max(1, limit)))

    @server.tool(title="Symbol details", annotations=READ_ONLY)
    def get_symbol(lib_id: str, project: str | None = None) -> dict[str, Any]:
        """Show a library symbol's pins by unit, with number, name, type and side, and its default
        footprint and datasheet. Read this before connecting a part. lib_id: such as Device:R."""
        return ask(lambda: schematic(project).symbol(lib_id))

    @server.tool(title="Search footprints", annotations=READ_ONLY)
    def search_footprints(query: str, limit: int = 15, project: str | None = None) -> dict[str, Any]:
        """Search the installed and project footprint libraries by name, tag and description. Every
        word must match. query: such as "0603 resistor", "sot-23-5" or "usb c 16p"."""
        return ask(lambda: schematic(project).search_footprints(query, max(1, limit)))

    @server.tool(title="Footprint details", annotations=READ_ONLY)
    def get_footprint(footprint: str, limit: int = 100, project: str | None = None) -> dict[str, Any]:
        """Show a library footprint: each pad's number, position, size, hole and layers, the size of
        its courtyard, and notes where its holes break the project's rules. Compare it with the
        maker's drawing, and its pad numbers with the symbol's pins. footprint: such as
        Resistor_SMD:R_0603_1608Metric. limit: most pads to return."""
        return ask(lambda: schematic(project).footprint(footprint, max(1, limit)))

    @server.tool(title="Copy footprint", annotations=WRITE_FILES)
    def copy_footprint(
        source: str,
        name: str | None = None,
        changes: list[PadChange] | None = None,
        library: str | None = None,
        project: str | None = None,
        dry_run: bool = False,
    ) -> dict[str, Any]:
        """Copy a footprint into the project's own library, with other hole or pad sizes if asked,
        such as larger thermal vias for a cheaper board. The original stays as it is, and a
        footprint that exists is never replaced. source: such as RF_Module:ESP32-C3-WROOM-02.
        name: the copy's name, by default the same. library: by default named after the project;
        made and added to the project's library table if needed. Parts do not use the copy until
        their footprint is set with edit_schematic."""
        request = {"source": source, "name": name, "library": library}
        request["changes"] = [c.model_dump(exclude_none=True) for c in changes or []]
        return ask(lambda: schematic(project).copy_footprint(json.dumps(request), dry_run))

    @server.tool(title="Create schematic", annotations=WRITE_FILES)
    def create_schematic(
        name: str | None = None,
        folder: str | None = None,
        title: str | None = None,
        paper: Literal["A5", "A4", "A3", "A2", "A1", "A0", "A", "B", "C", "D", "E"] = "A4",
    ) -> dict[str, Any]:
        """Start a KiCad project with an empty schematic in a new folder. Never replaces one.
        folder: full path of the folder to make the project folder in; ask the user where they
        keep projects. Without it, adds a schematic to the open project if that has none."""
        return ask(lambda: schematic().create(name=name, folder=folder, title=title, paper=paper))

    @server.tool(title="Read schematic", annotations=READ_ONLY)
    def read_schematic(
        project: str | None = None, sheet: str | None = None, references: list[str] | None = None
    ) -> dict[str, Any]:
        """Show what is on a saved schematic sheet: parts with position, rotation and the net of
        every pin, in the order of `pin_columns`. project: its path, if not the one open in KiCad. sheet: file, name or path
        such as /power/, by default the root. references: only these parts."""
        return ask(lambda: schematic(project).read(sheet, references or []))

    @server.tool(title="Edit schematic", annotations=DELETE)
    def edit_schematic(
        add: list[NewPart] | None = None,
        connect: list[NetPins] | None = None,
        no_connect: list[str] | None = None,
        update: list[PartUpdate] | None = None,
        disconnect: list[str] | None = None,
        remove: list[str] | None = None,
        notes: list[Note] | None = None,
        paper: str | None = None,
        project: str | None = None,
        sheet: str | None = None,
        dry_run: bool = False,
        saved_in_kicad: bool = False,
    ) -> dict[str, Any]:
        """Draw on a schematic sheet: add parts, join pins, change or remove parts. It all happens
        in one step or not at all, and is refused if it would short nets or change connections
        that were not asked for. Works on the saved file.

        add: parts to place. connect: nets to draw. no_connect: unused pins, or a part's reference
        alone for all its free pins. disconnect: pins to take off their net. remove: references.
        paper: new page size, such as "A3" or "A4 portrait". Without it, only a new sheet grows.
        project: path from create_schematic, if not the project open in KiCad. sheet: file, name
        or path such as /power/, by default the root. saved_in_kicad: set only after the user has
        saved the schematic in KiCad's open Schematic Editor; they must then use File > Revert.
        """
        request: dict[str, Any] = {"sheet": sheet, "paper": paper}
        for key, models in (("add", add), ("connect", connect), ("update", update), ("notes", notes)):
            request[key] = [m.model_dump(exclude_none=True) for m in models or []]
        for key, names in (("no_connect", no_connect), ("disconnect", disconnect), ("remove", remove)):
            request[key] = names or []
        result = ask(lambda: schematic(project).edit(json.dumps(request), dry_run, saved_in_kicad))
        if not dry_run:
            cache.forget()
        return result

    @server.tool(title="Undo schematic edit", annotations=DELETE)
    def undo_schematic_edit(project: str | None = None, saved_in_kicad: bool = False) -> dict[str, Any]:
        """Take back the last edit_schematic, or the one before if called again. Refused if the
        sheet was saved in KiCad since."""
        result = ask(lambda: schematic(project).undo(saved_in_kicad))
        cache.forget()
        return result

    @server.tool(title="View schematic", annotations=READ_ONLY, structured_output=False)
    async def view_schematic(project: str | None = None, sheet: str | None = None) -> Image:
        """See a picture of a saved schematic sheet, drawn by KiCad. Use it after editing to check
        the layout. sheet: file, name or path such as /power/, by default the root."""

        def picture(result: dict[str, Any]) -> bytes:
            if not result["passed"]:
                raise ToolError(f"{result['summary']} {result.get('log', '')}")
            try:
                svg = Path(result["output"]).read_text(encoding="utf-8")
                return _core.svg_to_png(svg, PICTURE_WIDTH)
            except (OSError, ValueError) as exc:
                raise ToolError(str(exc)) from exc

        data = await asyncio.to_thread(run_cli, "svg", project, picture, sheet=sheet)
        return Image(data=data, format="png")

    return server


def _try_load(cache: DesignCache) -> None:
    try:
        cache.load()
    except Exception:
        pass
