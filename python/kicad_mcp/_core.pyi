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

class Design:
    def summary(self) -> str: ...
    def component(self, reference: str) -> str | None: ...
    def net(self, name: str) -> str | None: ...
    def list_components(self, filter: str = "", limit: int = 200) -> str: ...
    def list_nets(self, filter: str = "", limit: int = 200) -> str: ...
    def findings(self, severity: str | None = None) -> str: ...
    def plan_edit(self, request: str) -> str: ...

def read_design(
    *,
    project_path: str | None = None,
    project_name: str | None = None,
    board_filename: str | None = None,
    board_text: str | None = None,
    schematic_texts: list[tuple[str, str]] | None = None,
) -> Design: ...

def prepare_check(
    *,
    kind: str,
    work_dir: str,
    cli: str,
    project_path: str | None = None,
    project_name: str | None = None,
    board_filename: str | None = None,
    board_text: str | None = None,
    schematic_texts: list[tuple[str, str]] | None = None,
    output_dir: str | None = None,
    schematic_parity: bool = True,
    refill_zones_for: tuple[int, int, int] | None = None,
) -> str: ...
def finish_check(
    prepared: str,
    *,
    exit_code: int,
    stdout: str = "",
    stderr: str = "",
    report_text: str | None = None,
) -> str: ...
def claude_config_path(
    *,
    platform: str,
    appdata: str | None = None,
    home: str | None = None,
    store_packages: list[str] = ...,
) -> str: ...
def server_python(executable: str) -> str: ...
def merge_claude_config(
    existing: str | None, *, name: str, command: str, args: list[str]
) -> tuple[str, bool]: ...
def router_install_plan(router: str, home: str, platform: str, machine: str) -> str: ...
def router_prepare(
    *,
    router: str,
    work_dir: str,
    home: str,
    platform: str,
    replace_existing: bool,
    project_path: str | None = None,
    project_name: str | None = None,
    board_filename: str | None = None,
    board_text: str | None = None,
    schematic_texts: list[tuple[str, str]] | None = None,
) -> str: ...
def router_progress(router: str, log: str) -> str: ...
def router_plan(started: str, live: str, routed: str) -> str: ...
def router_verdict(before: str, after: str) -> str: ...
