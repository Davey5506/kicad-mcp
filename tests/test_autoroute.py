"""Autorouter tools, with small scripts standing in for the routers."""

import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path
from types import SimpleNamespace

import pytest
from kipy.proto.board.board_types_pb2 import ZoneConnectionStyle
from mcp.server.mcpserver.exceptions import ToolError

from kicad_mcp import _core, autoroute
from kicad_mcp import server as server_module
from kicad_mcp.link import _zone, apply_ops
from kicad_mcp.server import create_server
from test_edit import EditLink, FakeBoard, call

TRACK = '(segment (start 101 101) (end 102 101) (width 0.25) (layer "F.Cu") (net "GND") (uuid "new"))'
ROUTER = f"""
import sys, time
source, output = sys.argv[1:3]
assert sys.argv[3:] == ["--board-rules", "--keep-placement"]
print("  [01] planes: rc=0", flush=True)
time.sleep(SLEEP)
text = open(source, encoding="utf-8").read().rstrip()
open(output, "w", encoding="utf-8").write(text[:-1] + {TRACK!r} + ")")
"""


@pytest.fixture
def home(tmp_path, monkeypatch):
    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    return tmp_path


def fake_router(home, sleep=0):
    plan = json.loads(_core.router_install_plan("kicad_routing_tools", str(home), sys.platform, "x86_64"))
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", plan["env"]], check=True)
    script = Path(plan["dir"], "plugins", "py_router", "autoroute.py")
    script.parent.mkdir(parents=True)
    script.write_text(ROUTER.replace("SLEEP", str(sleep)))
    Path(plan["ready"]).write_text("x")


VULCANS = f"""#!{sys.executable}
import os, sys
args = dict(zip(sys.argv[4::2], sys.argv[5::2]))
assert sys.argv[1:4] == ["--headless", "--mode", "route"], sys.argv
assert not os.path.exists(args["--kicad-ipc"])  # or it would write to the open board
assert os.path.dirname(os.environ["VULCANS_MEM_LOG"]) == os.path.dirname(args["--output"])
text = open(args["--input"], encoding="utf-8").read().rstrip()
assert text.count("(footprint ") == text.count("(locked yes)")
print("  [Router] Pass 1/15: Routed 1/1 connections (100.0%) [0.1s elapsed]")
open(args["--output"], "w", encoding="utf-8").write(text[:-1] + {TRACK!r} + ")")
"""


def fake_vulcans(home):
    plan = json.loads(_core.router_install_plan("vulcans_trials", str(home), sys.platform, "x86_64"))
    program = Path(plan["executable"])
    program.parent.mkdir(parents=True)
    program.write_text(VULCANS)
    program.chmod(0o755)
    Path(plan["ready"]).write_text("x")


def fake_drc(monkeypatch, errors_after=0):
    """kicad-cli that finds errors only on the routed copy."""

    def run(argv, **kwargs):
        assert "--refill-zones" in argv
        assert kwargs["stdin"] == subprocess.DEVNULL
        routed = '"new"' in Path(argv[-1]).read_text()
        bad = {"type": "clearance", "severity": "error", "description": "Clearance", "items": []}
        report = {
            "violations": [bad] * (errors_after if routed else 0),
            "unconnected_items": [] if routed else [bad],
            "schematic_parity": [],
        }
        Path(argv[argv.index("--output") + 1]).write_text(json.dumps(report))
        return subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(server_module, "subprocess", type("S", (), {**vars(subprocess), "run": staticmethod(run)}))


def test_route_check_and_apply(home, monkeypatch):
    fake_router(home)
    fake_drc(monkeypatch)
    link = EditLink()
    server = create_server(link, preload=False)
    assert call(server, "autoroute")["state"] == "running"
    out = call(server, "autoroute_status", wait_s=50)
    assert out["state"] == "done" and out["clean"] is True
    assert (out["unconnected_before"], out["unconnected_after"]) == (1, 0)
    assert link.applied == []  # nothing reaches the live board before apply
    dry = call(server, "apply_autoroute", dry_run=True)
    assert dry["applied"] is False and "planned" not in dry and link.applied == []

    def no_refill():
        raise RuntimeError("busy")

    link.refill_zones = no_refill
    assert "could not refill the zones: busy" in call(server, "apply_autoroute")["warnings"][0]
    (ops, message), = link.applied
    assert [o["op"] for o in ops] == ["track"]
    assert ops[0]["start"] == [101_000_000, 101_000_000]
    assert message.startswith("Autoroute: add 1 track segments")
    with pytest.raises(ToolError, match="No autorouter run"):
        call(server, "apply_autoroute")


@pytest.mark.skipif(sys.platform == "win32", reason="Windows cannot run a script as an .exe")
def test_vulcans_trials_routes_and_applies(home, monkeypatch):
    fake_vulcans(home)
    fake_drc(monkeypatch)
    link = EditLink()
    server = create_server(link, preload=False)
    with pytest.raises(ToolError, match="cannot complete present tracks"):
        call(server, "autoroute", router="vulcans_trials")
    call(server, "autoroute", router="vulcans_trials", replace_existing=True)
    out = call(server, "autoroute_status", wait_s=50)
    assert out["state"] == "done" and out["clean"] is True and out["router"] == "vulcans_trials"
    call(server, "apply_autoroute")
    (ops, _), = link.applied
    assert [o["op"] for o in ops] == ["delete", "track"]


def test_new_errors_are_not_applied_unless_accepted(home, monkeypatch):
    fake_router(home)
    fake_drc(monkeypatch, errors_after=2)
    link = EditLink()
    server = create_server(link, preload=False)
    call(server, "autoroute")
    with pytest.raises(ToolError, match="not ready"):
        call(server, "apply_autoroute")
    assert call(server, "autoroute_status", wait_s=50)["clean"] is False
    with pytest.raises(ToolError, match="Nothing was changed. 2 DRC errors"):
        call(server, "apply_autoroute")
    assert link.applied == []
    call(server, "apply_autoroute", accept_errors=True)
    assert len(link.applied) == 1


def test_running_router_reports_and_stops(home):
    fake_router(home, sleep=60)
    server = create_server(EditLink(), preload=False)
    call(server, "autoroute")
    out = call(server, "autoroute_status", wait_s=3)
    assert out["state"] == "running" and out["steps_done"] == ["planes"]
    with pytest.raises(ToolError, match="already running"):
        call(server, "autoroute")
    call(server, "cancel_autoroute")
    with pytest.raises(ToolError, match="No autorouter run"):
        call(server, "autoroute_status")


def test_missing_router_is_explained(home):
    server = create_server(EditLink(), preload=False)
    for router in ["kicad_routing_tools", "vulcans_trials"]:
        with pytest.raises(ToolError, match="install_autorouter"):
            call(server, "autoroute", router=router)


def test_install_refuses_a_changed_download(home, monkeypatch):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as z:
        z.writestr("plugins/x.txt", "not the router")
    assert hashlib.sha256(buffer.getvalue()).hexdigest()
    monkeypatch.setattr(autoroute.urllib.request, "urlopen", lambda *a, **k: io.BytesIO(buffer.getvalue()))
    monkeypatch.setattr(autoroute.platform, "machine", lambda: "x86_64")
    with pytest.raises(RuntimeError, match="checksum"):
        autoroute.install("kicad_routing_tools")
    assert not list(home.rglob("x.txt"))


def test_install_unpacks_a_single_program(tmp_path, monkeypatch):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as t:
        info = tarfile.TarInfo("vulcans-trials")
        info.size, info.mode = 4, 0o644  # as in the real release: not executable
        t.addfile(info, io.BytesIO(b"prog"))
    data = buffer.getvalue()
    plan = json.loads(_core.router_install_plan("vulcans_trials", str(tmp_path), "linux", "x86_64"))
    plan["sha256"] = hashlib.sha256(data).hexdigest()
    monkeypatch.setattr(autoroute, "_core", SimpleNamespace(router_install_plan=lambda *a: json.dumps(plan)))
    monkeypatch.setattr(autoroute.urllib.request, "urlopen", lambda *a, **k: io.BytesIO(data))
    out = autoroute.install("vulcans_trials")
    assert out["router"] == "Vulcan's Trials" and "note" not in out
    assert Path(plan["executable"]).read_bytes() == b"prog"
    if sys.platform != "win32":
        assert os.access(plan["executable"], os.X_OK)
    assert autoroute.install("vulcans_trials")["note"] == "Already installed."


def test_arcs_use_kipy_types():
    board = FakeBoard({})
    op = {"op": "track", "net": "GND", "layer": "F.Cu", "width_nm": 1, "start": [0, 0], "end": [2, 0], "mid": [1, 1]}
    assert apply_ops(board, [op, {**op, "mid": None}]) == {"tracks": 2}
    assert board.calls == [("create", ["ArcTrack", "Track"])]


def test_zone_uses_kipy_types():
    board = FakeBoard({})
    op = {
        "op": "zone", "net": "GND", "layers": ["B.Cu"], "points": [[0, 0], [9, 0], [9, 9]], "priority": 0,
        "clearance_nm": 200_000, "min_thickness_nm": 250_000, "thermal_gap_nm": 300_000, "thermal_width_nm": 400_000,
        "connection": "ZCS_FULL", "keepout": None, "name": "",
    }
    assert apply_ops(board, [op]) == {"zones": 1}
    assert board.calls == [("create", ["Zone"])]
    copper = _zone(op).proto
    assert copper.copper_settings.connection.zone_connection == ZoneConnectionStyle.ZCS_FULL
    area = _zone({**op, "keepout": ["keepout_copper"], "name": "slot"})
    assert area.is_rule_area() and area.name == "slot" and len(area.outline.outline) == 3
    assert area.proto.WhichOneof("settings") == "rule_area_settings"
    assert area.proto.rule_area_settings.keepout_copper and not area.proto.rule_area_settings.keepout_tracks


@pytest.mark.skipif(sys.platform != "win32", reason="Windows opens a terminal per program")
def test_programs_started_by_the_router_open_no_window(tmp_path):
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", str(tmp_path / "env")], check=True)
    python = tmp_path / "env" / "Scripts" / "pythonw.exe"
    autoroute.keep_quiet(str(python))
    # The parent has no console: pythonw.exe is what KiCad's Python hands over to.
    ask = "import ctypes; print(ctypes.windll.kernel32.GetConsoleWindow())"
    script = tmp_path / "parent.py"
    script.write_text(
        "import subprocess, sys\n"
        "child = sys.executable.replace('pythonw.exe', 'python.exe')\n"
        f"print(subprocess.run([child, '-c', {ask!r}], capture_output=True, text=True).stdout)\n"
    )
    out = subprocess.run([str(python), str(script)], capture_output=True, text=True, timeout=30)
    assert out.stdout.strip() == "0", out.stderr
