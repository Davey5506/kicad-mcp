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
    running: str | None = None,
    installed: str | None = None,
) -> dict[str, Any]: ...
def outdated(running: str | None, installed: str | None) -> str | None: ...

Area = tuple[float, float, float, float]

class Design:
    def summary(self) -> str: ...
    def component(self, reference: str, filter: str = "", limit: int = 200) -> str | None: ...
    def net(
        self, name: str, filter: str = "", area: Area | None = None, limit: int = 100
    ) -> str | None: ...
    def list_components(self, filter: str = "", area: Area | None = None, limit: int = 100) -> str: ...
    def list_nets(
        self, filter: str = "", area: Area | None = None, unrouted: bool = False, limit: int = 100
    ) -> str: ...
    def board_updates(self, saved_in_kicad: bool = False, limit: int = 50) -> str | None: ...
    def design_rules(
        self, nets: list[str] = [], live: str | None = None, filter: str = "", limit: int = 50
    ) -> str: ...
    def list_zones(self, net: str | None = None, area: Area | None = None, limit: int = 50) -> str: ...
    def findings(self, severity: str | None = None, filter: str = "", limit: int = 50) -> str: ...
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
    show: list[str] = ...,
    filter: str = "",
    area: Area | None = None,
    limit: int | None = None,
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
def router_install_plan(home: str, platform: str, machine: str) -> str: ...
def router_prepare(
    *,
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
def router_progress(log: str) -> str: ...
def router_plan(started: str, live: str, routed: str) -> str: ...
def router_verdict(before: str, after: str) -> str: ...
def turn_nm(x: int, y: int, center_x: int, center_y: int, degrees: float) -> tuple[int, int]: ...
