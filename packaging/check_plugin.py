"""Installs the plugin zip the way KiCad does and starts the server from it.

    python packaging/check_plugin.py <plugin zip>

Follows KiCad's PCM_TASK_MANAGER::extract and API_PLUGIN_MANAGER::processNextJob:
same folders, same pip options. Does not need KiCad.
"""

import asyncio
import json
import os
import runpy
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path


def install(archive: Path, root: Path) -> None:
    with zipfile.ZipFile(archive) as z:
        package = json.loads(z.read("metadata.json"))
        plugin = root / "3rdparty" / "plugins" / package["identifier"].replace(".", "_")
        for name in z.namelist():
            if name.startswith("plugins/"):
                target = plugin / name.removeprefix("plugins/")
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(z.read(name))

    manifest = json.loads((plugin / "plugin.json").read_text(encoding="utf-8"))
    env_dir = root / "python-environments" / manifest["identifier"]
    subprocess.run([sys.executable, "-m", "venv", "--system-site-packages", env_dir], check=True)
    windows = sys.platform == "win32"
    python = env_dir / ("Scripts/pythonw.exe" if windows else "bin/python")
    pip = "-m pip install --no-input --isolated --only-binary :all: --require-virtualenv"
    subprocess.run(
        [python, *pip.split(), "--exists-action", "i", "-r", plugin / "requirements.txt"],
        check=True,
        cwd=root,
    )

    # Press the button, with Claude Desktop's config inside the test folder.
    home = root / "home"
    env = os.environ | {k: str(home) for k in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA")}
    entrypoint = plugin / manifest["actions"][0]["entrypoint"]
    subprocess.run([python, __file__, "--press", entrypoint], check=True, env=env, cwd=plugin)
    config = json.loads(next(home.rglob("claude_desktop_config.json")).read_text(encoding="utf-8"))
    server = config["mcpServers"]["kicad"]
    print("Claude Desktop entry:", server)
    subprocess.run([server["command"], __file__, "--talk", json.dumps(server)], check=True, cwd=root)


def press(entrypoint: str) -> None:
    from kicad_mcp import __main__ as cli

    cli._show = print  # a real message box would wait for a click
    try:
        runpy.run_path(entrypoint, run_name="__main__")
    except SystemExit as done:
        raise SystemExit(done.code) from None


async def talk(server: dict) -> None:
    from mcp import ClientSession, StdioServerParameters
    from mcp.client.stdio import stdio_client

    async with stdio_client(StdioServerParameters(**server)) as streams:
        async with ClientSession(*streams) as session:
            await session.initialize()
            tools = [t.name for t in (await session.list_tools()).tools]
            assert "status" in tools, tools
            result = await session.call_tool("status", {})
            assert not result.is_error, result
            print(f"Server answered with {len(tools)} tools.")


if __name__ == "__main__":
    if sys.argv[1] == "--press":
        press(sys.argv[2])
    elif sys.argv[1] == "--talk":
        asyncio.run(asyncio.wait_for(talk(json.loads(sys.argv[2])), 60))
    else:
        # The space is on purpose: Windows user folders often have one.
        with tempfile.TemporaryDirectory(prefix="kicad plugin ", ignore_cleanup_errors=True) as tmp:
            install(Path(sys.argv[1]).resolve(), Path(tmp))
