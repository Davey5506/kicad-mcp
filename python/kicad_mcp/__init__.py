"""KiCad MCP server: a thin Python interface over a Rust core."""

from kicad_mcp._core import __version__ as core_version

__version__ = "0.1.0"
__all__ = ["__version__", "core_version"]
