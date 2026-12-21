import json
import sys

from kicad_mcp.__main__ import main


def _point_config_at(monkeypatch, tmp_path):
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setenv("APPDATA", str(tmp_path / "Roaming"))
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "Local"))


def _config(tmp_path):
    # Built the way the core builds it: on Linux the backslashes make one odd
    # file name, which is fine for a test.
    from kicad_mcp import _core

    return _core.claude_config_path(platform="win32", appdata=str(tmp_path / "Roaming"))


def test_install_claude_adds_entry_and_keeps_others(monkeypatch, tmp_path, capsys):
    _point_config_at(monkeypatch, tmp_path)
    from pathlib import Path

    path = Path(_config(tmp_path))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps({"mcpServers": {"other": {"command": "x"}}}))
    assert main(["install-claude"]) == 0
    data = json.loads(path.read_text())
    assert data["mcpServers"]["other"] == {"command": "x"}
    assert data["mcpServers"]["kicad"] == {"command": sys.executable, "args": ["-m", "kicad_mcp"]}
    assert path.with_name(path.name + ".bak").is_file()
    assert "Restart Claude Desktop" in capsys.readouterr().out


def test_install_claude_refuses_broken_config(monkeypatch, tmp_path, capsys):
    _point_config_at(monkeypatch, tmp_path)
    from pathlib import Path

    path = Path(_config(tmp_path))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("{not json")
    assert main(["install-claude"]) == 1
    assert path.read_text() == "{not json"
    assert "not valid JSON" in capsys.readouterr().err


def test_dry_run_writes_nothing(monkeypatch, tmp_path, capsys):
    _point_config_at(monkeypatch, tmp_path)
    assert main(["install-claude", "--dry-run"]) == 0
    assert "Would write" in capsys.readouterr().out
    assert not any(tmp_path.rglob("*.json"))


def test_dialog_shows_the_result_and_errors(monkeypatch, tmp_path):
    from pathlib import Path

    from kicad_mcp import __main__ as cli

    _point_config_at(monkeypatch, tmp_path)
    shown = []
    monkeypatch.setattr(cli, "_show", shown.append)
    path = Path(_config(tmp_path))
    path.parent.mkdir(parents=True, exist_ok=True)
    assert main(["install-claude", "--dialog"]) == 0
    path.write_text("{not json")
    assert main(["install-claude", "--dialog"]) == 1
    assert "Restart Claude Desktop" in shown[0]
    assert "not valid JSON" in shown[1]
