"""Entry point.

    kicad-mcp                   run the server over stdio (what Claude Desktop starts)
    kicad-mcp status            print what the server can see of KiCad
    kicad-mcp install-claude    add the server to Claude Desktop's config
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


def _show(message: str) -> None:
    """Shows a message box, for runs without a terminal such as KiCad's button."""
    title = "KiCad MCP"
    if sys.platform == "win32":
        import ctypes

        ctypes.windll.user32.MessageBoxW(None, message, title, 0x10000)  # to the front
        return
    if sys.platform == "darwin":
        dialog = "display dialog (item 1 of argv) with title (item 2 of argv) buttons {\"OK\"}"
        command = ["osascript", "-e", "on run argv", "-e", dialog, "-e", "end run", message, title]
    else:
        command = ["notify-send", title, message]
    try:
        subprocess.run(command, check=False, capture_output=True)
    except OSError:
        pass  # the message is printed as well


def _install_claude(name: str, dry_run: bool) -> str:
    """Adds the server to Claude Desktop's config and returns what to tell the user."""
    from kicad_mcp import _core

    local = os.environ.get("LOCALAPPDATA")
    packages = sorted(str(p) for p in Path(local, "Packages").glob("Claude_*")) if local else []
    path = Path(
        _core.claude_config_path(
            platform=sys.platform,
            appdata=os.environ.get("APPDATA"),
            home=str(Path.home()),
            store_packages=packages,
        )
    )
    existing = path.read_text(encoding="utf-8") if path.is_file() else None
    # Start the server with this Python, so the right environment is used.
    text, replaced = _core.merge_claude_config(
        existing, name=name, command=_core.server_python(sys.executable), args=["-m", "kicad_mcp"]
    )
    if dry_run:
        return f"Would write {path}:\n{text}"
    path.parent.mkdir(parents=True, exist_ok=True)
    if existing is not None:
        shutil.copyfile(path, path.with_name(path.name + ".bak"))
    path.write_text(text, encoding="utf-8")
    return (
        f"{'Updated' if replaced else 'Added'} the {name!r} server in {path}.\n"
        "Restart Claude Desktop to load it."
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="kicad-mcp", description="MCP server for a live KiCad.")
    sub = parser.add_subparsers(dest="command")
    sub.add_parser("serve", help="run the server over stdio (the default)")
    sub.add_parser("status", help="print what the server can see of KiCad")
    install = sub.add_parser("install-claude", help="add the server to Claude Desktop")
    install.add_argument("--name", default="kicad", help="server name in the config")
    install.add_argument("--dry-run", action="store_true", help="show the new config only")
    install.add_argument("--dialog", action="store_true", help="also show the result in a window")
    args = parser.parse_args(argv)

    if args.command == "install-claude":
        try:
            message, failed = _install_claude(args.name, args.dry_run), False
        except (OSError, ValueError) as exc:
            message, failed = f"Could not update the Claude Desktop config: {exc}", True
        print(message, file=sys.stderr if failed else sys.stdout)
        if args.dialog:
            _show(message)
        return int(failed)
    if args.command == "status":
        from kicad_mcp import _core
        from kicad_mcp.build import versions
        from kicad_mcp.link import KiCadLink

        facts = KiCadLink().collect().as_kwargs()
        print(json.dumps(_core.build_status(**facts, **versions()), indent=2))
        return 0

    from kicad_mcp.server import create_server

    create_server().run("stdio")
    return 0


if __name__ == "__main__":
    sys.exit(main())
