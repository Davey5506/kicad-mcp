"""The MCP server. Tools here pass data between Claude, KiCad and the Rust core."""

from __future__ import annotations

import asyncio
import json
import threading
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any, Literal

from mcp.server.mcpserver import MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp.types import ToolAnnotations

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
"""

READ_ONLY = ToolAnnotations(readOnlyHint=True, openWorldHint=False)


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

    return server


def _try_load(cache: DesignCache) -> None:
    try:
        cache.load()
    except Exception:
        pass
