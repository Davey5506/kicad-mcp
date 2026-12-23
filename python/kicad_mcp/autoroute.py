"""Runs an autorouter on a copy of the board. The Rust core decides what to
download, what to run and what the result means; this only carries it out."""

from __future__ import annotations

import hashlib
import json
import os
import platform
import shutil
import signal
import subprocess
import sys
import tempfile
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import Any

from kicad_mcp import _core
from kicad_mcp.link import DesignInputs

NO_WINDOW = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0

# KiCad's Python on Windows hands over to pythonw.exe, which has no console, so
# Windows opens a terminal for each program the router starts. This module goes
# into the router's environment, where every Python loads it, and stops that.
# It patches CreateProcess because multiprocessing does not go through Popen.
QUIET = """\
import sys

if sys.platform == "win32":
    import _winapi

    _create = _winapi.CreateProcess
    _OWN_CONSOLE = 0x10 | 0x8  # CREATE_NEW_CONSOLE, DETACHED_PROCESS

    def _quiet(name, command, process, thread, inherit, flags, *rest):
        if not flags & _OWN_CONSOLE:
            flags |= 0x08000000  # CREATE_NO_WINDOW
        return _create(name, command, process, thread, inherit, flags, *rest)

    _winapi.CreateProcess = _quiet
"""


def keep_quiet(python: str) -> None:
    """Makes the programs that this environment's Python starts open no windows."""
    out = subprocess.run(
        [python, "-c", "import sysconfig; print(sysconfig.get_path('purelib'))"],
        stdin=subprocess.DEVNULL, capture_output=True, text=True, check=True, creationflags=NO_WINDOW,
    )
    packages = Path(out.stdout.strip())
    (packages / "kicad_mcp_quiet.py").write_text(QUIET, encoding="utf-8")
    (packages / "kicad_mcp_quiet.pth").write_text("import kicad_mcp_quiet\n", encoding="utf-8")


def _run(argv: list[str]) -> None:
    # stdin must be closed: the server's own stdin carries the MCP messages.
    proc = subprocess.run(
        argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, errors="replace", creationflags=NO_WINDOW
    )
    if proc.returncode:
        raise RuntimeError(f"{Path(argv[0]).name} failed: {(proc.stderr or proc.stdout)[-600:]}")


def install(router: str, home: str | None = None) -> dict[str, Any]:
    """Downloads a router and, if it needs one, sets up its own Python environment."""
    plan = json.loads(
        _core.router_install_plan(router, home or str(Path.home()), sys.platform, platform.machine())
    )
    done = {"installed": True, "router": plan["router"], "version": plan["version"], "folder": plan["dir"]}
    if Path(plan["ready"]).is_file():
        return {**done, "note": "Already installed."}
    folder = Path(plan["dir"])
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    with tempfile.TemporaryDirectory(prefix="kicad-mcp-") as tmp:
        archive = Path(tmp) / "router"
        with urllib.request.urlopen(plan["url"], timeout=60) as src, archive.open("wb") as dst:
            shutil.copyfileobj(src, dst)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != plan["sha256"]:
            raise RuntimeError("The download does not match the expected checksum, so it was not installed.")
        shutil.unpack_archive(archive, folder, plan["archive"])
    if "executable" in plan:
        Path(plan["executable"]).chmod(0o755)
    if "python" in plan:
        shutil.copyfile(plan["module_from"], plan["module_to"])
        _run([sys.executable, "-m", "venv", plan["env"]])
        _run([plan["python"], "-m", "pip", "install", "--disable-pip-version-check", *plan["packages"]])
        keep_quiet(plan["python"])
    Path(plan["ready"]).write_text(plan["version"], encoding="utf-8")
    return done


class Job:
    """One autorouter run."""

    def __init__(
        self, router: str, inputs: DesignInputs, replace_existing: bool, cli: str, home: str | None = None
    ) -> None:
        self.router = router
        self.inputs = inputs
        self.result: dict[str, Any] | None = None
        self._work = tempfile.TemporaryDirectory(prefix="kicad-mcp-route-", ignore_cleanup_errors=True)
        try:
            self.prepared = json.loads(
                _core.router_prepare(
                    router=router,
                    work_dir=self._work.name,
                    home=home or str(Path.home()),
                    platform=sys.platform,
                    replace_existing=replace_existing,
                    **inputs.as_kwargs(),
                )
            )
            env = dict(os.environ, PYTHONIOENCODING="utf-8", **self.prepared["env"])
            # The routers look for kicad-cli on the PATH.
            env["PATH"] = os.pathsep.join([str(Path(cli).parent), env.get("PATH", "")])
            with open(self.prepared["log"], "wb") as log:
                self._proc = subprocess.Popen(
                    self.prepared["argv"],
                    stdin=subprocess.DEVNULL,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    env=env,
                    creationflags=NO_WINDOW,
                    start_new_session=sys.platform != "win32",
                )
        except BaseException:
            self._work.cleanup()
            raise

    def wait(self, seconds: float) -> bool:
        """True once the router has ended."""
        try:
            self._proc.wait(timeout=seconds)
            return True
        except subprocess.TimeoutExpired:
            return False

    def progress(self) -> dict[str, Any]:
        log = Path(self.prepared["log"]).read_text(encoding="utf-8", errors="replace")
        return json.loads(_core.router_progress(self.router, log))

    def routed_text(self) -> str:
        output = Path(self.prepared["output"])
        if self._proc.returncode or not output.is_file():
            log = Path(self.prepared["log"]).read_text(encoding="utf-8", errors="replace")
            raise RuntimeError(f"The router failed with code {self._proc.returncode}: {log[-800:]}")
        return output.read_text(encoding="utf-8")

    def finish(self, check: Callable[[DesignInputs], dict[str, Any]]) -> dict[str, Any]:
        """Checks the routed copy with KiCad and compares it with the board it started from."""
        if self.result is None:
            routed = self.routed_text()
            before = check(self.inputs)
            after = check(DesignInputs(**{**self.inputs.as_kwargs(), "board_text": routed}))
            verdict = json.loads(_core.router_verdict(json.dumps(before), json.dumps(after)))
            self.result = {"verdict": verdict, "drc": after, "routed": routed}
        return self.result

    def close(self) -> None:
        """Stops the router, with every program it started, and removes its folder."""
        if self._proc.poll() is None:
            if sys.platform == "win32":
                subprocess.run(
                    ["taskkill", "/F", "/T", "/PID", str(self._proc.pid)],
                    stdin=subprocess.DEVNULL, capture_output=True, creationflags=NO_WINDOW,
                )
            else:
                os.killpg(self._proc.pid, signal.SIGKILL)
            self._proc.wait()
        self._work.cleanup()
