"""The description of the plugin zip that KiCad gets its updates from."""

import hashlib
import importlib.util
from pathlib import Path

PACKAGING = Path(__file__).parent.parent / "packaging"


def _script(name):
    spec = importlib.util.spec_from_file_location(name, PACKAGING / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_release_describes_the_plugin_zip(tmp_path):
    (tmp_path / "kicad_mcp-0.1.57+g1234567-cp310-abi3-win_amd64.whl").write_bytes(b"wheel")
    archive = _script("build_plugin").build(tmp_path, tmp_path)
    release = _script("build_release").describe(archive)

    (version,) = release["package"]["versions"]
    assert version["version"] == "0.1.57"
    assert version["download_sha256"] == hashlib.sha256(archive.read_bytes()).hexdigest()
    assert version["download_size"] == archive.stat().st_size
    assert version["install_size"] > 0
