# kicad-mcp

MCP server for a live KiCad 9/10 instance. Read README.md for setup and layout.

## The one rule

Python only moves data between Claude, KiCad and Rust. Any decision or computation (version checks, parsing, netlists, geometry, edit planning, report parsing) goes in the Rust core under `src/`. Keep the Rust logic in plain modules with `cargo test` unit tests and keep `src/lib.rs` to thin PyO3 bindings.

## KiCad facts

* KiCad 9 and 10: the IPC API reaches the PCB editor only. The schematic comes from the `.kicad_sch` files.
* KiCad 11 adds schematic IPC; treat it as unstable until 11.0 ships.
* The MCP SDK is v2: use `mcp.server.mcpserver.MCPServer`, not `FastMCP`.

## Checks before a PR

`cargo test`, `cargo clippy -- -D warnings`, `maturin develop`, `pytest`.
