"""KiCad toolbar button: adds the server, run by this environment, to Claude Desktop."""

import sys

from kicad_mcp.__main__ import main

sys.exit(main(["install-claude", "--dialog"]))
