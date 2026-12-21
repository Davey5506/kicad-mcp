# kicad-mcp

MCP server for a live KiCad 9/10 instance. Read README.md for setup and layout.

## The one rule

Python only moves data between Claude, KiCad and Rust. Any decision or computation (version checks, parsing, netlists, geometry, edit planning, report parsing) goes in the Rust core under `src/`. Keep the Rust logic in plain modules with `cargo test` unit tests and keep `src/lib.rs` to thin PyO3 bindings.

## KiCad facts

* KiCad 9 and 10: the IPC API reaches the PCB editor only. The schematic comes from the `.kicad_sch` files.
* KiCad 11 adds schematic IPC; treat it as unstable until 11.0 ships.
* The MCP SDK is v2: use `mcp.server.mcpserver.MCPServer`, not `FastMCP`.

## Checks before a PR

`cargo test`, `cargo clippy --all-targets -- -D warnings`, `maturin develop`, `pytest`.

When you change `schematic.rs`, `netlist.rs`, `bus.rs`, `board.rs` or `edit.rs`, also run the
demo check: download KiCad's demos (gitlab.com/kicad/code/kicad/-/tree/master/demos)
into a folder outside the repo, then
`KICAD_DEMO_DIR=<folder> cargo test --release --test demo_projects -- --ignored --nocapture`.
It must report no errors. Do not commit the demo files.

## Netlist rules learned from KiCad's output

* Pins join a wire only at its ends; wire ends, junctions and labels join anywhere along it.
* Hierarchical and local labels with the same text in one sheet are one net.
* Only `power_in` pins of power symbols name a net, by the symbol's value. PWR_FLAG pins do not.
* Bus aliases apply project-wide. A bus sheet pin maps onto the parent bus by member key, or by position when the names differ.
* Auto names prefer non-passive pins, then named pins, then the smallest name string. Multi-unit parts add the unit letter (`U1A`).

## Board facts learned from KiCad's files

* A pad's `(at x y angle)` is relative to the footprint, but its angle is absolute (footprint rotation included).
* Pad position on the board = footprint + (x cos θ + y sin θ, -x sin θ + y cos θ), with Y down. The demo check confirms this on thousands of track ends.
* Edits go through one commit (`begin_commit` / `push_commit`, `drop_commit` on error) so one Ctrl+Z undoes them.

## Schematic source

* The netlist reader takes sheet text through `source::SheetSource`. `Files` reads disk (KiCad 9 and 10); `Live` holds the sheets KiCad 11 sends (`Schematic.for_sheet(sheet).get_as_string()`) and falls back to disk per sheet.
* Python does not check the KiCad version to decide; it asks for schematic documents, and older KiCad answers with nothing or an error.
