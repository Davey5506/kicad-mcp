# kicad-mcp

An MCP server that lets Claude work with a **live** KiCad session, in the spirit of the Autodesk Fusion connector.

* **Python** is the interface: the MCP server and the connection to KiCad's IPC API through [`kicad-python`](https://pypi.org/project/kicad-python/).
* **Rust** is the core: every decision and computation lives in `src/` and is built into the Python module `kicad_mcp._core` with [maturin](https://www.maturin.rs/) and [PyO3](https://pyo3.rs/).

## What KiCad allows

| KiCad | Board (PCB editor) | Schematic |
| --- | --- | --- |
| 9.x, 10.x | live over IPC | read from the saved `.kicad_sch` files |
| 11.x | live over IPC | live over IPC (new, may change) |

See the [KiCad IPC API docs](https://dev-docs.kicad.org/en/apis-and-binding/ipc-api/for-addon-developers/).

## Status

| Step | What | State |
| --- | --- | --- |
| 1 | Scaffold Python shell, Rust core and the `status` tool | done |
| 2 | Read schematic and board into one design model on startup | next |
| 3 | Edit the live board, run DRC, ERC and exports | planned |
| 4 | KiCad 11 schematic source, packaging | planned |

## Tools

| Tool | Does |
| --- | --- |
| `status` | Says whether KiCad is reachable, what is open and what this version supports. |

## Set up (Windows)

1. Install [Rust](https://rustup.rs/), Python 3.10 or newer and KiCad 9 or 10.
2. In KiCad, open **Preferences > Plugins** and turn on the KiCad API. Open your project and its board in the PCB editor.
3. Build and install:

   ```powershell
   git clone https://github.com/Davey5506/kicad-mcp
   cd kicad-mcp
   py -m venv .venv
   .venv\Scripts\activate
   pip install maturin
   maturin develop --release
   ```

4. Add the server to Claude Desktop in `%APPDATA%\Claude\claude_desktop_config.json`:

   ```json
   {
     "mcpServers": {
       "kicad": {
         "command": "C:\\path\\to\\kicad-mcp\\.venv\\Scripts\\kicad-mcp.exe"
       }
     }
   }
   ```

5. Restart Claude Desktop and ask Claude for the KiCad status.

## Develop

```bash
cargo test                 # Rust core
maturin develop            # build the module into the active venv
pytest                     # Python layer, no KiCad needed
```

## Layout

```
src/                 Rust core (compat.rs, status.rs) and its PyO3 bindings (lib.rs)
python/kicad_mcp/    MCP server (server.py) and the KiCad connection (link.py)
tests/               Python tests, which use a fake KiCad link
```
