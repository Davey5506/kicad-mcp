# kicad-mcp

MCP server for a live KiCad 9/10 instance. Read README.md for setup and layout.

## The one rule

Python only moves data between Claude, KiCad and Rust. Any decision or computation (version checks, parsing, netlists, geometry, edit planning, report parsing) goes in the Rust core under `src/`. Keep the Rust logic in plain modules with `cargo test` unit tests and keep `src/lib.rs` to thin PyO3 bindings.

## Tool results

* Results cost Claude context. Return lists through `table::table` (columns and rows, shared values once), filter with `table::Select` and give every list a limit, with `total` beside it.
* The JSON text comes from MCP SDK 2.4 or newer, which writes it without indentation. Older versions indent it, so keep the `mcp>=2.4` floor.

## KiCad facts

* KiCad 9 and 10: the IPC API reaches the PCB editor only. The schematic is read from and drawn in the `.kicad_sch` files.
* KiCad 11 adds schematic IPC; treat it as unstable until 11.0 ships.
* KiCad 9 and 10 list only old-style `pcbnew.ActionPlugin` plugins under Tools > External Plugins, so `packaging/kicad/plugins/__init__.py` adds one that runs the `plugin.json` action. KiCad 11 lists `plugin.json` actions itself.
* The MCP SDK is v2: use `mcp.server.mcpserver.MCPServer`, not `FastMCP`.
* KiCad's Plugin and Content Manager has no login (`pcm.cpp`, 10.0 branch) and offers an update when `packages.json` lists a higher version, so releases also go to the Worker in `packaging/downloads`. Never put its keys (`LINK_KEY`, `LINK_KEY_<NAME>`) in the repo or in workflow logs.

## Versions

Releases are numbered `x.y.z`: major, minor, bug fix. A pull request that adds a feature sets the next minor version (`x.y+1.0`) in `pyproject.toml` and `Cargo.toml` (and `Cargo.lock`). A bug fix changes no version: the Release workflow counts `z` up. A pull request that changes only documentation or `.github` changes no version, not even for a new feature, and makes no release. A new major version is the user's call.

## Checks before a PR

`cargo test`, `cargo clippy --all-targets -- -D warnings`, `maturin develop`, `pytest`. For `packaging/downloads`, `node --test packaging/downloads/worker.test.mjs`.

When you change `schematic.rs`, `netlist.rs`, `bus.rs`, `board.rs` or `edit.rs`, also run the
demo check: download KiCad's demos (gitlab.com/kicad/code/kicad/-/tree/master/demos)
into a folder outside the repo, then
`KICAD_DEMO_DIR=<folder> cargo test --release --test demo_projects -- --ignored --nocapture`.
It must report no errors. Do not commit the demo files.

When you change `footlib.rs`, run `KICAD_FOOTPRINT_DIR=<KiCad's footprints folder> cargo test --release --test stock_footprints -- --ignored --nocapture`.
It copies every stock footprint and checks that only the holes changed.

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

## Footprints

* `footlib.rs` copies a footprint by splicing its text, so everything it does not know stays. It never writes outside the project's own library and never replaces a footprint.
* KiCad reads a project's `fp-lib-table` when the project opens. A library added later is not seen until the project is reopened; new footprints in a known library are.

## Board facts learned from KiCad's files

* A pad's `(at x y angle)` is relative to the footprint, but its angle is absolute (footprint rotation included).
* Pad position on the board = footprint + (x cos θ + y sin θ, -x sin θ + y cos θ), with Y down. The demo check confirms this on thousands of track ends.
* Zones: `zone.rs` is the only zone reader; the autorouter compares boards with it too. Edit a zone by changing the item KiCad returns, so settings the tools do not know survive. KiCad 10.0.9 accepts zone changes over IPC, and deleting an added zone leaves the board text as it was. Once in about five live edits the first refill left loose islands (15 pieces instead of 2); the next refill was right. Cause unknown.
* KiCad 10's IPC cannot add a footprint from text: `ParseAndCreateItemsFromString` is an empty stub (`api_handler_pcb.cpp`, 10.0 branch). Running `common.Control.updatePcbFromSchematic` opens the update dialog, and the reply only comes once it is closed. It also opens the Schematic Editor, whose lock file then makes `edit_schematic` refuse.
* KiCad 10's IPC has no call for the board's design rules, so `rules.rs` reads the saved `.kicad_pro` and `.kicad_dru`. `GetNetClassForNets` does work and gives the class KiCad applies, so do not copy KiCad's pattern matching.
* Edits go through one commit (`begin_commit` / `push_commit`, `drop_commit` on error) so one Ctrl+Z undoes them.
* kipy turns a footprint's points itself and cuts off decimals, so `link._turn_exactly` replaces its `Vector2.rotate`. KiCad up to 10.0.9 calls a footprint different from its library copy over 1 nm (KiCad issue 26312, fixed on the 10.0 branch in December 2026).

## Autorouter

* `router.rs` pins one KiCadRoutingTools release by checksum. To update, change the version, URL and SHA-256 together and route a real board again.
* On Windows, KiCad's `python.exe` in a venv hands over to `pythonw.exe`, which has no console, so every program that one starts opens a terminal window. `autoroute.keep_quiet` patches the router's environment against this; `CREATE_NO_WINDOW` on the first process is not enough.
* Processes the server starts must not inherit its stdin, which carries the MCP messages.

## Schematic source

* The netlist reader takes sheet text through `source::SheetSource`. `Files` reads disk (KiCad 9 and 10); `Live` holds the sheets KiCad 11 sends (`Schematic.for_sheet(sheet).get_as_string()`) and falls back to disk per sheet.
* Python does not check the KiCad version to decide; it asks for schematic documents, and older KiCad answers with nothing or an error.

## Connection facts

* One KiCad request at a time: a second one on the connection cancels the first. Public `KiCadLink` methods that use the connection take `_alone`.
* KiCad makes a new token at each start and refuses older ones. `_boards` reconnects once; an edit is refused if the session changed since it was planned.
* A missing answer means KiCad is busy (`KiCadBusy`). A failed send or connection means it is closed.

## Routing checks

* `tracks.rs` plans tracks, vias and deletions; `route.rs` is for schematic wires. `shape.rs` holds the real copper of a pad (offset, rounding, custom shapes). Cut corners and slanted pads are not modelled, so only their `core` counts as a certain short.
* `demo_existing_tracks_plan_without_shorts` plans every straight track of KiCad's demo boards again. The 3 it flags on `tiny_tapeout` are real contacts with no-connect pads. Run it when `tracks.rs` or `shape.rs` changes.

## Silkscreen

* `labels.rs` finds clear places for reference texts. Text areas are estimates on the wide side; `run_drc` has the last word. It judges parts by `Footprint.body` (pads and fab outline), because a courtyard can include room kept free, such as for an antenna.
* A rule check runs on a copy of the project without its libraries, so `checks::stage` points `${KIPRJMOD}` in the library tables to the real project.

## Courtyards

* `courtyard.rs` compares the real outlines, per side of the board, as KiCad's rule check does. `Footprint.courtyard` is only the box around them: use it for sizes and as a quick first test. When the overlap test changes, scatter the parts of KiCad's demo boards and compare the pairs with `kicad-cli pcb drc`. Its report stops at 199 of a kind.
