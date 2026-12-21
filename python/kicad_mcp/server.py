"""The MCP server. Tools here pass data between Claude, KiCad and the Rust core."""

from __future__ import annotations

import asyncio
import json
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any, Literal

from mcp.server.mcpserver import MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp.types import ToolAnnotations
from pydantic import BaseModel, Field

from kicad_mcp import _core
from kicad_mcp.link import KiCadLink, Link

INSTRUCTIONS = """\
Works with a running KiCad project: the live board in the PCB editor and the
schematic read from its files.

Before acting on any request about the design, call `design_snapshot` and read
it: it gives the board size and layers, the parts, the nets and any places where
the schematic and board disagree. Use `get_component`, `get_net`,
`list_components`, `list_nets` and `design_findings` for detail. Call
`design_snapshot` with refresh=true after the user changes the design in KiCad.
If anything fails, call `status` to see whether KiCad is reachable.

Edits (`move_footprints`, `arrange_footprints`, `add_tracks`, `add_via`,
`delete_routing`, `set_locked`) work in millimetres on the live board. Each one
is checked first and applied as a single step the user can undo with Ctrl+Z in
KiCad. Use dry_run=true to show the user a plan and its warnings before a large
change. Edits are not saved until `save_board` is called; ask the user first.
After edits, `run_drc` checks the board with KiCad's own rules. `run_erc` checks
the schematic and `export_fabrication` writes Gerbers, drill, placement, BOM and
STEP files.
"""

READ_ONLY = ToolAnnotations(readOnlyHint=True, openWorldHint=False)
EDIT = ToolAnnotations(readOnlyHint=False, destructiveHint=False, idempotentHint=False, openWorldHint=False)
DELETE = ToolAnnotations(readOnlyHint=False, destructiveHint=True, idempotentHint=False, openWorldHint=False)
WRITE_FILES = ToolAnnotations(readOnlyHint=False, destructiveHint=False, idempotentHint=True, openWorldHint=False)

CHECK_TIMEOUT_S = 900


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


class DesignCache:
    """Holds the last design the Rust core read. Thread safe."""

    def __init__(self, link: Link) -> None:
        self._link = link
        self._lock = threading.Lock()
        self._design: Any = None
        self.last_error: str | None = None

    def load(self) -> Any:
        with self._lock:
            try:
                inputs = self._link.design_inputs()
            except Exception as exc:
                self.last_error = f"Could not reach KiCad: {exc or type(exc).__name__}"
                raise ToolError(self.last_error + ". Call `status` for help.") from exc
            self._design = _core.read_design(**inputs.as_kwargs())
            self.last_error = None
            return self._design

    def get(self, refresh: bool = False) -> Any:
        if refresh or self._design is None:
            return self.load()
        return self._design


def create_server(link: Link | None = None, preload: bool = True) -> MCPServer:
    link = link or KiCadLink()
    cache = DesignCache(link)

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

    server = MCPServer(
        name="kicad", instructions=INSTRUCTIONS, version=_core.__version__, lifespan=lifespan
    )

    @server.tool(title="KiCad status", annotations=READ_ONLY)
    def status() -> dict[str, Any]:
        """Report whether KiCad is reachable, what is open and what this version supports."""
        return _core.build_status(**link.collect().as_kwargs())

    @server.tool(title="Design snapshot", annotations=READ_ONLY)
    def design_snapshot(refresh: bool = False) -> dict[str, Any]:
        """Summarize the schematic and the live board: size, layers, parts, nets and the
        places where the schematic and board disagree. Read this before acting on a request.

        refresh: read KiCad again instead of using the copy taken earlier.
        """
        return json.loads(cache.get(refresh).summary())

    @server.tool(title="Component details", annotations=READ_ONLY)
    def get_component(reference: str) -> dict[str, Any]:
        """Show one part as the schematic and the board see it: value, footprint, position,
        pins with their nets and any findings about it. reference: such as R12 or U3."""
        found = cache.get().component(reference)
        if found is None:
            raise ToolError(f"No part {reference}. Use list_components to see what exists.")
        return json.loads(found)

    @server.tool(title="Net details", annotations=READ_ONLY)
    def get_net(name: str) -> dict[str, Any]:
        """Show one net: its schematic pins and labels, and its pads, tracks, vias and zones
        on the board. name: the exact net name, such as GND or /SDA."""
        found = cache.get().net(name)
        if found is None:
            raise ToolError(f"No net named {name!r}. Use list_nets to search.")
        return json.loads(found)

    @server.tool(title="List components", annotations=READ_ONLY)
    def list_components(filter: str = "", limit: int = 200) -> dict[str, Any]:
        """List parts with value, footprint and board position. filter: text to match in the
        reference, value or footprint. limit: most rows to return."""
        return json.loads(cache.get().list_components(filter, max(1, limit)))

    @server.tool(title="List nets", annotations=READ_ONLY)
    def list_nets(filter: str = "", limit: int = 200) -> dict[str, Any]:
        """List nets with their pin count and copper. filter: text to match in the name.
        limit: most rows to return."""
        return json.loads(cache.get().list_nets(filter, max(1, limit)))

    @server.tool(title="Design findings", annotations=READ_ONLY)
    def design_findings(severity: Literal["error", "warning", "info"] | None = None) -> dict[str, Any]:
        """List every place where the schematic and board disagree, and other notes.
        severity: only this level."""
        return json.loads(cache.get().findings(severity))

    def edit(request: dict[str, Any], dry_run: bool) -> dict[str, Any]:
        # Plan against a fresh copy: the user may have changed the board.
        design = cache.load()
        plan = json.loads(design.plan_edit(json.dumps(request)))
        if plan["errors"]:
            raise ToolError("Nothing was changed. " + " ".join(plan["errors"]))
        if not plan["ops"]:
            raise ToolError("Nothing to change.")
        result = {"summary": plan["summary"], "warnings": plan["warnings"]}
        if dry_run:
            result.update(applied=False, planned=plan["ops"])
            return result
        try:
            done = link.apply_plan(plan["ops"], plan["summary"])
        except Exception as exc:
            raise ToolError(f"KiCad refused the edit, so nothing was changed: {exc}") from exc
        _try_load(cache)
        result.update(applied=True, changed=done, undo="Ctrl+Z in KiCad undoes this as one step.")
        return result

    @server.tool(title="Move footprints", annotations=EDIT)
    def move_footprints(moves: list[Move], dry_run: bool = False) -> dict[str, Any]:
        """Move, rotate or flip footprints. Positions are in mm in KiCad's board coordinates
        (Y grows downward). Warns about courtyard overlaps and parts off the board."""
        request = {"kind": "move", "moves": [m.model_dump(exclude_none=True) for m in moves]}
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
        Refuses points that touch copper of another net. Use get_net to find pad positions."""
        request = {"kind": "tracks", "net": net, "points": points, "layer": layer, "width_mm": width_mm}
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
        net: str, layer: str | None = None, include_vias: bool = True, dry_run: bool = False
    ) -> dict[str, Any]:
        """Remove a net's tracks, on one layer or all, and its vias when no layer is given."""
        request: dict[str, Any] = {"kind": "delete_routing", "net": net, "include_vias": include_vias}
        if layer:
            request["layer"] = layer
        return edit(request, dry_run)

    @server.tool(title="Lock or unlock footprints", annotations=EDIT)
    def set_locked(references: list[str], locked: bool = True, dry_run: bool = False) -> dict[str, Any]:
        """Lock footprints so they cannot be moved, or unlock them."""
        return edit({"kind": "lock", "references": references, "locked": locked}, dry_run)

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

    def run_cli(kind: str, **options: Any) -> dict[str, Any]:
        try:
            inputs = link.design_inputs()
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
            return json.loads(
                _core.finish_check(
                    prepared,
                    exit_code=proc.returncode,
                    stdout=proc.stdout,
                    stderr=proc.stderr,
                    report_text=report_text,
                )
            )

    @server.tool(title="Run DRC", annotations=READ_ONLY)
    async def run_drc(schematic_parity: bool = True) -> dict[str, Any]:
        """Run KiCad's design rule check on the live board, unsaved edits included, with the
        project's rules. schematic_parity: also compare the board with the schematic."""
        return await asyncio.to_thread(run_cli, "drc", schematic_parity=schematic_parity)

    @server.tool(title="Run ERC", annotations=READ_ONLY)
    async def run_erc() -> dict[str, Any]:
        """Run KiCad's electrical rules check on the saved schematic."""
        return await asyncio.to_thread(run_cli, "erc")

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

    return server


def _try_load(cache: DesignCache) -> None:
    try:
        cache.load()
    except Exception:
        pass
