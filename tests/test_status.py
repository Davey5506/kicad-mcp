import asyncio
import threading

import pytest

from kicad_mcp import _core
from kicad_mcp.link import Facts, KiCadBusy, KiCadLink
from kicad_mcp.server import create_server


class FakeLink:
    def __init__(self, facts: Facts) -> None:
        self.facts = facts

    def collect(self) -> Facts:
        return self.facts


def call_status(facts: Facts) -> dict:
    server = create_server(FakeLink(facts), preload=False)
    tools = {t.name for t in asyncio.run(server.list_tools())}
    assert "status" in tools
    result = asyncio.run(server.call_tool("status", {}))
    assert not result.is_error
    return result.structured_content


def test_ready_on_kicad_10():
    out = call_status(
        Facts(
            kicad_version=(10, 0, 4),
            kicad_version_text="10.0.4",
            client_api_version=(10, 0, 1),
            project_name="demo",
            boards=["demo.kicad_pcb"],
        )
    )
    assert out["connected"] and out["ready"]
    assert out["compatibility"]["schematic_source"] == "file"
    assert out["summary"] == "Connected to KiCad 10.0.4 with project demo."
    assert out["core_version"] == _core.__version__


def test_not_connected():
    out = call_status(Facts(error="Failed to connect to KiCad: Connection refused"))
    assert not out["connected"]
    assert out["compatibility"] is None
    assert "Connection refused" in out["issues"][0]


def test_real_link_without_kicad_reports_error():
    facts = KiCadLink(socket_path="ipc:///tmp/kicad-mcp-test-nonexistent.sock", timeout_ms=200).collect()
    assert facts.error
    out = _core.build_status(**facts.as_kwargs())
    assert not out["connected"]


class RestartedKiCad:
    """Refuses a connection made before its last start, as KiCad does."""

    def __init__(self) -> None:
        self.starts = 1
        self.connections = 0

    def connect(self, **_: object):
        from types import SimpleNamespace

        token, self.connections = self.starts, self.connections + 1

        def documents(_kind):
            if token != self.starts:
                raise RuntimeError("the provided kicad_token did not match")
            project = SimpleNamespace(name="demo", path="C:/demo")
            return [SimpleNamespace(project=project, board_filename="demo.kicad_pcb")]

        client = SimpleNamespace(_kicad_token=str(token))
        return SimpleNamespace(get_open_documents=documents, _client=client)


def test_link_reconnects_when_kicad_restarted(monkeypatch):
    kicad = RestartedKiCad()
    monkeypatch.setattr("kipy.KiCad", kicad.connect)
    link = KiCadLink()
    before = link.session()
    assert link.session() == before and kicad.connections == 1
    kicad.starts = 2
    assert link.session() != before and kicad.connections == 2


def test_link_gives_up_after_one_new_connection(monkeypatch):
    kicad = RestartedKiCad()
    monkeypatch.setattr("kipy.KiCad", kicad.connect)
    link = KiCadLink()
    link.session()
    monkeypatch.setattr("kipy.KiCad", lambda **_: (_ for _ in ()).throw(OSError("closed")))
    kicad.starts = 2
    assert "closed" in link.collect().error


def test_link_refuses_an_edit_planned_before_a_restart(monkeypatch):
    kicad = RestartedKiCad()
    monkeypatch.setattr("kipy.KiCad", kicad.connect)
    link = KiCadLink()
    session = link.session()
    kicad.starts = 2
    with pytest.raises(RuntimeError, match="restarted"):
        link.apply_plan([], "test", session)


def test_link_does_not_ask_a_busy_kicad_twice(monkeypatch):
    kicad = RestartedKiCad()
    monkeypatch.setattr("kipy.KiCad", kicad.connect)
    link = KiCadLink(timeout_ms=50)
    link.session()

    def no_answer(_kind):
        raise ConnectionError("Error receiving reply from KiCad: Timed out")

    link._kicad.get_open_documents = no_answer
    with pytest.raises(KiCadBusy):
        link.session()
    assert kicad.connections == 1
    assert link.session() and kicad.connections == 2

    # Another thread has the connection, as during a zone refill.
    taken, done = threading.Event(), threading.Event()

    def refill():
        with link._in_use:
            taken.set()
            done.wait(5)

    thread = threading.Thread(target=refill)
    thread.start()
    taken.wait(5)
    try:
        with pytest.raises(KiCadBusy):
            link.session()
        assert "is busy" in link.collect().error
    finally:
        done.set()
        thread.join()
    assert link.session()


def test_link_loads_kipy_before_any_thread_needs_it():
    import subprocess
    import sys

    code = (
        "import sys; from kicad_mcp.link import KiCadLink; KiCadLink();"
        "assert 'kipy.proto.common.types' in sys.modules"
    )
    subprocess.run([sys.executable, "-c", code], check=True)
