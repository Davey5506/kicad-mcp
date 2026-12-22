"""Puts the plugin under Tools > External Plugins in KiCad 9 and 10.

Those versions list only old-style plugins in that menu, while plugin.json
gives the toolbar button. This entry does the same as the button. KiCad 11
lists plugin.json actions itself and no longer loads this file.
"""

import json
import os
import subprocess
import sys
from pathlib import Path

import pcbnew

HERE = Path(__file__).resolve().parent


def _environment_python(identifier):
    """The Python environment KiCad makes for the plugin (PYTHON_MANAGER::GetVirtualPython)."""
    if os.environ.get("KICAD_CACHE_HOME"):
        cache = Path(os.environ["KICAD_CACHE_HOME"])
    elif sys.platform == "win32":
        cache = Path(os.environ["LOCALAPPDATA"])
    elif sys.platform == "darwin":
        cache = Path.home() / "Library" / "Caches"
    else:
        cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    python = "Scripts/pythonw.exe" if sys.platform == "win32" else "bin/python"
    version = pcbnew.GetMajorMinorVersion()
    return cache / "kicad" / version / "python-environments" / identifier / python


class ConnectClaude(pcbnew.ActionPlugin):
    def defaults(self):
        manifest = json.loads((HERE / "plugin.json").read_text(encoding="utf-8"))
        action = manifest["actions"][0]
        self.identifier = manifest["identifier"]
        self.entrypoint = HERE / action["entrypoint"]
        self.name = action["name"]
        self.category = "Claude"
        self.description = action["description"]
        self.show_toolbar_button = False  # plugin.json already adds one
        self.icon_file_name = str(HERE / action["icons-light"][0])

    def Run(self):
        python = _environment_python(self.identifier)
        if not python.is_file():
            import wx

            wx.MessageBox(
                "KiCad has not set up this plugin's Python environment yet.\n\n"
                "Turn on the KiCad API in Preferences > Plugins, wait a minute and try again.",
                "KiCad MCP",
            )
            return
        # KiCad's own Python settings would break the plugin's environment.
        env = {k: v for k, v in os.environ.items() if k not in ("PYTHONHOME", "PYTHONPATH")}
        # Not waited for: it shows its own message box, and KiCad stays usable.
        subprocess.Popen([str(python), str(self.entrypoint)], cwd=str(HERE), env=env)


ConnectClaude().register()
