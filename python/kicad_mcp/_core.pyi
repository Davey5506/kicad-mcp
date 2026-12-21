from typing import Any

__version__: str

def build_status(
    *,
    error: str | None = None,
    kicad_version: tuple[int, int, int] | None = None,
    kicad_version_text: str | None = None,
    client_api_version: tuple[int, int, int] | None = None,
    project_name: str | None = None,
    project_path: str | None = None,
    boards: list[str] = ...,
    schematics: list[str] = ...,
) -> dict[str, Any]: ...
