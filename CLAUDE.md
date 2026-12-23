# kicad-mcp

MCP server for a live KiCad 9/10 instance. Read README.md for setup and layout.

## The one rule

Python only moves data between Claude, KiCad and Rust. Any decision or computation (version checks, parsing, netlists, geometry, edit planning, report parsing) goes in the Rust core under `src/`. Keep the Rust logic in plain modules with `cargo test` unit tests and keep `src/lib.rs` to thin PyO3 bindings.

## KiCad facts

* KiCad 9 and 10: the IPC API reaches the PCB editor only. The schematic is read from and drawn in the `.kicad_sch` files.
* KiCad 11 adds schematic IPC; treat it as unstable until 11.0 ships.
* KiCad 9 and 10 list only old-style `pcbnew.ActionPlugin` plugins under Tools > External Plugins, so `packaging/kicad/plugins/__init__.py` adds one that runs the `plugin.json` action. KiCad 11 lists `plugin.json` actions itself.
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

* A global label or power symbol also joins local and hierarchical labels of the same text on its sheet.
* `~{X}`, `_{X}` and `^{X}` are text formatting, not bus groups. Group members are separated by spaces or commas.
* A bus with no label is named by its sheet pins, for wires that leave it through a bus entry.

## Schematic drawing

* `draw.rs` splices text into the sheet and never rewrites the rest. Every plan ends by rebuilding the netlist: an edit that changes a connection nobody asked for must fail, not warn.
* KiCad locks an open schematic with `~NAME.kicad_sch.lck` next to the root sheet (seen in 10.0.9). KiCad does not reload a changed file by itself; the user needs File > Revert.
* A field's text angle and justification are stored relative to its symbol's rotation.
* KiCad 10's global `sym-lib-table` can hold one row of type `Table` that points to the stock table.
* KiCad 10 installs on Ubuntu from `ppa:kicad/kicad-10.0-releases`. `kicad-cli sch export netlist` is the best check of the reader and of drawn sheets.

## Board facts learned from KiCad's files

* A pad's `(at x y angle)` is relative to the footprint, but its angle is absolute (footprint rotation included).
* Pad position on the board = footprint + (x cos θ + y sin θ, -x sin θ + y cos θ), with Y down. The demo check confirms this on thousands of track ends.
* Edits go through one commit (`begin_commit` / `push_commit`, `drop_commit` on error) so one Ctrl+Z undoes them.

## Autorouter

* `router.rs` pins one release each of KiCadRoutingTools and Vulcan's Trials by checksum. To update, change the version, URL and SHA-256 together and route a real board again.
* Vulcan's Trials (read from its 1.0.1 source): even with `--headless` it searches for a running KiCad, deletes the tracks on the open board and pushes its own. Always pass `--kicad-ipc` with a socket that does not exist, and check this again before updating.
* It also drops unlocked tracks, routes every connection whether or not it is already made, leaves ground nets to zones, rounds coordinates to four decimals and the angle of unlocked parts to 0.1 degrees, and moves silkscreen text. `router.rs` works around these on the copy; the text is never applied.
* On Windows, KiCad's `python.exe` in a venv hands over to `pythonw.exe`, which has no console, so every program that one starts opens a terminal window. `autoroute.keep_quiet` patches the router's environment against this; `CREATE_NO_WINDOW` on the first process is not enough.
* Processes the server starts must not inherit its stdin, which carries the MCP messages.

## Schematic source

* The netlist reader takes sheet text through `source::SheetSource`. `Files` reads disk (KiCad 9 and 10); `Live` holds the sheets KiCad 11 sends (`Schematic.for_sheet(sheet).get_as_string()`) and falls back to disk per sheet.
* Python does not check the KiCad version to decide; it asks for schematic documents, and older KiCad answers with nothing or an error.
