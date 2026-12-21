"""The MCP server. Tools here pass data between Claude, KiCad and the Rust core."""

from __future__ import annotations

from typing import Any

from mcp.server.mcpserver import MCPServer
from mcp.types import ToolAnnotations

from kicad_mcp import _core
from kicad_mcp.link import KiCadLink, Link

INSTRUCTIONS = """\
Controls a running KiCad instance. Call `status` first: it says whether KiCad
is reachable, which project and board are open and what this KiCad version
allows. Do not try to edit the design until `status` reports ready.
"""


def create_server(link: Link | None = None) -> MCPServer:
    link = link or KiCadLink()
    server = MCPServer(name="kicad", instructions=INSTRUCTIONS, version=_core.__version__)

    @server.tool(
        title="KiCad status",
        annotations=ToolAnnotations(readOnlyHint=True, openWorldHint=False),
    )
    def status() -> dict[str, Any]:
        """Report whether KiCad is reachable, what is open and what this version supports."""
        return _core.build_status(**link.collect().as_kwargs())

    return server
