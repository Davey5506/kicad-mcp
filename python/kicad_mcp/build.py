"""Which build of the connector runs, and which one is installed now."""

from __future__ import annotations

import importlib
from importlib import metadata


def _installed() -> str | None:
    importlib.invalidate_caches()
    try:
        return metadata.version("kicad-mcp")
    except metadata.PackageNotFoundError:  # KiCad is replacing it at this moment
        return None


# Read when the server starts. KiCad replaces the files under a running server.
RUNNING = _installed()


def versions() -> dict[str, str | None]:
    return {"running": RUNNING, "installed": _installed()}
