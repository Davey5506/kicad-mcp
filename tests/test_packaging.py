"""The description of the plugin zip that KiCad gets its updates from."""

import hashlib
import importlib.util
import subprocess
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
    assert version["version_epoch"] == 1
    assert version["download_sha256"] == hashlib.sha256(archive.read_bytes()).hexdigest()
    assert version["download_size"] == archive.stat().st_size
    assert version["install_size"] > 0


def test_fixes_count_up_from_the_version_in_pyproject(tmp_path):
    release_version = _script("release_version").release_version

    def git(*args):
        user = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        subprocess.run(["git", *user, *args], cwd=tmp_path, check=True, capture_output=True)

    def commit(file, text):
        (tmp_path / file).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / file).write_text(text)
        git("add", ".")
        git("commit", "-m", file)
        return release_version(tmp_path)

    git("init", "-b", "main")
    assert commit("pyproject.toml", 'version = "0.1.0"\n') == "0.1.0"
    assert commit("a.py", "1") == "0.1.1"
    assert commit("README.md", "documentation") == "0.1.1"
    assert commit(".github/workflows/release.yml", "on: push") == "0.1.1"
    assert commit("pyproject.toml", 'version = "0.1.0"\nname = "x"\n') == "0.1.2"
    # A merged branch counts once, and one that sets the version starts from it.
    git("checkout", "-b", "fix")
    commit("b.py", "1")
    commit("b.py", "2")
    git("checkout", "main")
    git("merge", "--no-ff", "fix")
    assert release_version(tmp_path) == "0.1.3"
    git("checkout", "-b", "feature")
    commit("c.py", "1")
    commit("pyproject.toml", 'version = "0.2.0"\n')
    commit("c.py", "2")
    git("checkout", "main")
    git("merge", "--no-ff", "feature")
    assert release_version(tmp_path) == "0.2.0"
    assert commit("a.py", "2") == "0.2.1"
