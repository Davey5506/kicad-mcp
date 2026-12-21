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

    def as_kwargs(self) -> dict[str, Any]:
        return dict(self.__dict__)


class Link(Protocol):
    def collect(self) -> Facts: ...

    def design_inputs(self) -> DesignInputs: ...


class KiCadLink:
    """Connection to the KiCad IPC API through kicad-python."""

    def __init__(self, socket_path: str | None = None, timeout_ms: int = 2000) -> None:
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
        return inputs
