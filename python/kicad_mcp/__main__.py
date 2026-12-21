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
import sys
from pathlib import Path


def _install_claude(name: str, dry_run: bool) -> int:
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
        existing, name=name, command=sys.executable, args=["-m", "kicad_mcp"]
    )
    if dry_run:
        print(f"Would write {path}:\n{text}")
        return 0
    path.parent.mkdir(parents=True, exist_ok=True)
    if existing is not None:
        shutil.copyfile(path, path.with_name(path.name + ".bak"))
    path.write_text(text, encoding="utf-8")
    print(f"{'Updated' if replaced else 'Added'} the {name!r} server in {path}.")
    print("Restart Claude Desktop to load it.")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="kicad-mcp", description="MCP server for a live KiCad.")
    sub = parser.add_subparsers(dest="command")
    sub.add_parser("serve", help="run the server over stdio (the default)")
    sub.add_parser("status", help="print what the server can see of KiCad")
    install = sub.add_parser("install-claude", help="add the server to Claude Desktop")
    install.add_argument("--name", default="kicad", help="server name in the config")
    install.add_argument("--dry-run", action="store_true", help="show the new config only")
    args = parser.parse_args(argv)

    if args.command == "install-claude":
        try:
            return _install_claude(args.name, args.dry_run)
        except (OSError, ValueError) as exc:
            print(f"Could not update the Claude Desktop config: {exc}", file=sys.stderr)
            return 1
    if args.command == "status":
        from kicad_mcp import _core
        from kicad_mcp.link import KiCadLink

        print(json.dumps(_core.build_status(**KiCadLink().collect().as_kwargs()), indent=2))
        return 0

    from kicad_mcp.server import create_server

    create_server().run("stdio")
    return 0


if __name__ == "__main__":
    sys.exit(main())
