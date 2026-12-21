import asyncio

from kicad_mcp import _core
from kicad_mcp.link import Facts, KiCadLink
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


def test_link_loads_kipy_before_any_thread_needs_it():
    import subprocess
    import sys

    code = (
        "import sys; from kicad_mcp.link import KiCadLink; KiCadLink();"
        "assert 'kipy.proto.common.types' in sys.modules"
    )
    subprocess.run([sys.executable, "-c", code], check=True)
