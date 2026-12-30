# kicad-mcp

An MCP server that lets Claude work with a **live** KiCad session, in the spirit of the Autodesk Fusion connector.

* **Python** is the interface: the MCP server and the connection to KiCad's IPC API through [`kicad-python`](https://pypi.org/project/kicad-python/).
* **Rust** is the core: every decision and computation lives in `src/` and is built into the Python module `kicad_mcp._core` with [maturin](https://www.maturin.rs/) and [PyO3](https://pyo3.rs/).

## What KiCad allows

| KiCad | Board (PCB editor) | Schematic |
| --- | --- | --- |
| 9.x, 10.x | live over IPC | read from and drawn in the saved `.kicad_sch` files |
| 11.x | live over IPC | read live over IPC (new, may change), drawn in the saved files |

See the [KiCad IPC API docs](https://dev-docs.kicad.org/en/apis-and-binding/ipc-api/for-addon-developers/).

## Status

| Step | What | State |
| --- | --- | --- |
| 1 | Scaffold Python shell, Rust core and the `status` tool | done |
| 2 | Read schematic and board into one design model on startup | done |
| 3 | Edit the live board, run DRC, ERC and exports | done |
| 4 | KiCad 11 schematic source, packaging | done |
| 5 | Create, edit and view schematics | done |

The board tools have not been tried against a live KiCad yet: the tests use a
fake KiCad connection and KiCad's own demo projects. The schematic tools were
checked with KiCad 10.0.9 on Linux, whose netlist, ERC and Schematic Editor read
what they draw. They have not been tried on Windows or with KiCad 9.

## Tools

| Tool | Does |
| --- | --- |
| `status` | Says whether KiCad is reachable, what is open, what this version supports and whether the running connector is the installed one. |
| `design_snapshot` | Summarizes the schematic and live board: size, layers, parts, nets and every place they disagree. Claude reads this first. |
| `get_component` | One part as the schematic and board see it: position, and each pin's net and pad position. |
| `get_net` | One net: tracks, vias, zones and labels, and each pad's position, size and layers. |
| `list_components` | Parts with value, footprint and position, filtered by text or board area. |
| `list_nets` | Nets with pin counts and copper, filtered by text or board area, or only those with no copper yet. |
| `design_findings` | Schematic and board mismatches, by severity or text. |
| `update_board_from_schematic` | Show what the board lacks from the schematic and open KiCad's update dialog, where you confirm it. |
| `move_footprints` | Move, rotate or flip parts, by absolute position or by an offset. |
| `arrange_footprints` | Lay parts out in a grid, row or column. |
| `add_tracks` | Route a net as straight segments through given points. |
| `move_labels` | Move the reference texts of parts, by default every one that touches something to a clear place. |
| `add_routes` | Route several paths of any nets, with vias, as one step. |
| `add_via` | Add a through via on a net. |
| `delete_routing` | Remove tracks and vias by net, layer, area or points on them. |
| `set_locked` | Lock or unlock parts. |
| `get_design_rules` | The project's minimums, net classes, custom rules and the class each net gets. |
| `set_board_outline` | Draw or replace the board outline, with optional rounded corners, and warn about what no longer fits. |
| `list_zones` | Copper zones and rule areas: settings, outline and how many pieces each layer is filled in. |
| `add_zone` | Pour copper for a net on one or more layers, over the whole board or inside given points. |
| `edit_zone` | Change a zone's net, layers, outline, clearance, thermal reliefs, priority or name. |
| `delete_zone` | Remove one zone. |
| `refill_zones` | Refill every copper zone. |
| `install_autorouter` | Download KiCadRoutingTools and the Python packages it needs. Claude asks first. |
| `autoroute` | Start routing a copy of the board. Parts and locked tracks stay where they are. |
| `autoroute_status` | How far the autorouter is, then KiCad's rule check of the result. |
| `apply_autoroute` | Put the result on the live board, as one step to undo. |
| `cancel_autoroute` | Stop the autorouter. |
| `save_board` | Save the live board to its file. |
| `run_drc` | KiCad's design rule check on the live board, unsaved edits included, with schematic parity. Can list only the open connections, one area or one net. |
| `run_erc` | KiCad's electrical rules check on the saved schematic, of the open project or another. |
| `search_symbols` | Finds symbols in the installed and project libraries. |
| `get_symbol` | One symbol's pins, units, default footprint and datasheet. |
| `search_footprints` | Finds footprints in the installed and project libraries. |
| `get_footprint` | One footprint's pads, holes and size, and whether its holes keep the project's rules. |
| `copy_footprint` | Copies a footprint into the project's library, with other hole or pad sizes. |
| `create_schematic` | Starts a project with an empty schematic. Never replaces one. |
| `read_schematic` | What is on a sheet: parts, positions and the net of every pin. |
| `edit_schematic` | Adds, connects, changes, moves and removes parts on a sheet, and sets its paper size, in one step. |
| `undo_schematic_edit` | Takes back the last schematic edits, one at a time. |
| `view_schematic` | A picture of a sheet, drawn by KiCad. |
| `export_fabrication` | Gerbers, drill, placement CSV, BOM and STEP into `fab/` or a chosen folder. |

Lists come back as column names and rows, and say how many rows there are in
all, so a large board does not fill Claude's context.

The server reads the design as soon as it starts and keeps that copy until
`design_snapshot` is called with `refresh=true`.

## Autorouter

The autorouter is [KiCadRoutingTools](https://github.com/drandyhaas/KiCadRoutingTools)
(MIT), a separate program that `install_autorouter` downloads from GitHub, checks
against a fixed checksum and keeps in `.kicad-mcp/router` in your home folder with
its own Python environment. It is not part of this repository.

It works on a copy of the board, so nothing changes in KiCad until
`apply_autoroute`. That refuses a result with more DRC errors than before, or a
board that was edited meanwhile. It follows the design rules in the saved project
file, so save the project after changing them. A dense board takes minutes and may
end with a few connections left to route by hand; `autoroute_status` counts them.

## How the design is read

* **Board**: KiCad sends the open board over IPC in `.kicad_pcb` form, so
  unsaved edits are included. If that fails, the saved file is read instead
  and the snapshot says so.
* **Schematic**: the Rust core reads the `.kicad_sch` files, follows the sheet
  hierarchy and works out the nets itself: wires, junctions, local, global and
  hierarchical labels, power symbols, hidden power pins, multi-unit parts,
  buses, bus groups and bus aliases.
* **KiCad 11**: when KiCad answers schematic requests over IPC, each sheet
  is fetched as text, so unsaved schematic edits are included. Sheets KiCad
  does not send are read from disk, and the snapshot's `schematic_source`
  says which was used (`live`, `files` or `live and files`). Schematic IPC is
  still experimental in KiCad 11, so anything odd falls back to the files.
* **Checks**: parts are matched to footprints by their link path, then by
  reference. Nets are compared pad by pad in both directions, so a board net
  that splits a schematic net, or joins two of them, is reported as an error.

The netlist has been checked against KiCad 10's own demo projects, up to 1,508
parts: every pad lands on the same net KiCad put it on. Names that
KiCad makes up for unlabelled nets, such as `Net-(R1-Pad2)`, sometimes differ
from KiCad's choice, so those nets are compared by their pads, not by name.
To rerun that check, see `tests/demo_projects.rs`.

## How edits work

1. The server reads the live board again, so the plan starts from what is on
   screen now.
2. The Rust core checks the request and turns it into exact operations in
   KiCad's units. It refuses unknown parts and nets, locked parts, layers the
   board lacks and track or via points that touch copper of another net. It
   warns about courtyard overlaps, parts off the board and track ends that meet
   nothing. With `dry_run=true` the plan comes back without changing anything.
3. Python applies the operations through the IPC API inside one commit, so one
   Ctrl+Z in KiCad undoes the whole edit. If KiCad refuses any part, the
   commit is dropped and nothing changes.

Edits are not saved until `save_board` runs. The track checks look at the
points you give, not the whole path between them, so run `run_drc` after
routing. Flipping a part needs KiCad 10.0.6 or newer; on older versions the edit
is refused and nothing changes.

DRC and exports read the live board: the core writes it, with the project
settings, custom rules, library tables and schematics, into a temporary folder
and runs the `kicad-cli` that ships with the running KiCad there. ERC and the
BOM read the saved schematic. The core reads the JSON reports back into a short
summary that counts everything and lists the first 25 of each kind of
problem, errors first, unless asked for more.

## How schematics are drawn

KiCad 9 and 10 have no way to change an open schematic from outside, so the
Rust core writes the `.kicad_sch` files. KiCad need not be running.

1. Claude names the parts and which pins belong together. Positions are
   optional: parts are placed next to what they connect to. Claude can name a
   block for each part, such as "USB-C AND ESD". Each block is drawn together
   under its title, and labels join the blocks. Without names, a sheet with
   chips gets a block around each chip.
2. The core draws short wires, puts power symbols on supplies and uses labels
   where a wire would be long or would cross something. The rest of the file
   stays as it was, byte for byte.
3. It then reads the result back and compares every net with the one before. If
   anything was joined or split that was not asked for, nothing is written.
4. The file is replaced in one step. The old text is kept in
   `<project>-backups/kicad-mcp`, for `undo_schematic_edit`.

If the Schematic Editor has the project open, an edit is refused until you have
saved there. Afterwards use **File > Revert** in the editor to load the new
version, before you change anything: saving first would overwrite the edit.

Limits: new sub-sheets and buses cannot be drawn yet, though parts can be added
to sub-sheets that exist. To bring a change to the board, Claude opens
KiCad's **Update PCB from Schematic** dialog and you click **Update PCB**. If the
Schematic Editor is open, save or revert there first, because KiCad updates from
the editor's copy.

## Install

There are three ways to install the server. **Pick one and follow only that
section.** Each is complete on its own.

| Option | Best for | You need |
| --- | --- | --- |
| [A. KiCad plugin](#option-a-kicad-plugin-recommended) (recommended) | Most people | KiCad 9 or 10 |
| [B. Prebuilt wheel](#option-b-prebuilt-wheel) | Managing the Python environment yourself | KiCad 9 or 10, Python 3.11 or newer |
| [C. Build from source](#option-c-build-from-source) | Changing the code | KiCad 9 or 10, Python 3.11 or newer, [Rust](https://rustup.rs/) |

If you switch later, the option you set up last is the one Claude Desktop uses.

### Option A: KiCad plugin (recommended)

One zip works on Windows, Linux (x86-64) and Apple silicon Macs. There is
nothing to run in a terminal.

1. Add the repository URL to KiCad:
   1. Get the URL from the owner of this repository. It looks like this, with a
      secret key in place of `<key>`:

      ```
      https://kicad.davidkennedy.us/<key>/repository.json
      ```

      Keep it private: anyone who has it can download the plugin. The owner
      sets up the keys [at Cloudflare](#repository-url).
   2. In KiCad's project manager, open the **Plugin and Content Manager** and
      click **Manage...**.
   3. Click **+**, paste the whole URL and click **OK**. **KiCad MCP** appears in
      the list. If KiCad shows an error instead, check the URL for a missing or
      wrong key.
   4. Click **Save**.
2. Back in the Plugin and Content Manager, pick **KiCad MCP** in the list of
   repositories, then **Install** the plugin and **Apply Pending Changes**.
3. Open **Preferences > Plugins** and turn on the KiCad API.
4. Open a board in the PCB editor. KiCad now sets up the plugin's Python
   environment in the background. This needs the internet, because the
   dependencies come from PyPI.
5. Press **Connect Claude to KiCad** in the toolbar when it appears, or pick it
   from **Tools > External Plugins**. The menu entry shows up after KiCad
   restarts.
6. Restart Claude Desktop and ask Claude for the KiCad status.

Claude Desktop starts the server itself, from the plugin's environment, so the
button is only for setup. Press it again after moving to a new KiCad version.

Without the URL, download `kicad-mcp-plugin-<version>.zip` from the
[releases](https://github.com/Davey5506/kicad-mcp/releases), do not unzip it,
and use **Install from File...** in the Plugin and Content Manager instead of
steps 1 and 2.

**Updates:** every merge to `main` shows up as an update in the Plugin and
Content Manager. Quit Claude Desktop before you apply it, because Windows cannot
replace files that are in use, then restart KiCad. A plugin that was installed
from a file can be updated the same way once the URL is added (step 1).
KiCad only announces updates by itself after that first one.

The plugin needs Python 3.11 or newer. If the button never appears, check which
Python KiCad uses in **Preferences > Plugins**, then right-click the action
there and choose **Recreate Plugin Environment**.

### Option B: Prebuilt wheel

These commands are for PowerShell on Windows.

1. In KiCad, open **Preferences > Plugins** and turn on the KiCad API. Open
   your project and its board in the PCB editor.
2. Download `wheel-x86_64-pc-windows-msvc` from the artifacts of a
   [Release workflow](https://github.com/Davey5506/kicad-mcp/actions/workflows/release.yml)
   run and extract the `.whl` file from it. Any folder will do; it does not go
   inside the virtual environment.
3. In the folder that holds the `.whl` file, create a virtual environment and
   install the wheel into it:

   ```powershell
   py -m venv $HOME\kicad-mcp
   & $HOME\kicad-mcp\Scripts\pip install (Get-Item kicad_mcp-*-win_amd64.whl)
   ```

4. Add the server to Claude Desktop:

   ```powershell
   & $HOME\kicad-mcp\Scripts\kicad-mcp.exe install-claude
   ```

5. Restart Claude Desktop and ask Claude for the KiCad status.

### Option C: Build from source

These commands are for PowerShell on Windows.

1. In KiCad, open **Preferences > Plugins** and turn on the KiCad API. Open
   your project and its board in the PCB editor.
2. Build the server into a virtual environment:

   ```powershell
   git clone https://github.com/Davey5506/kicad-mcp
   cd kicad-mcp
   py -m venv .venv
   .venv\Scripts\activate
   pip install maturin
   maturin develop --release
   ```

3. In the same window, add the server to Claude Desktop:

   ```powershell
   kicad-mcp install-claude
   ```

4. Restart Claude Desktop and ask Claude for the KiCad status.

## What setup changes in Claude Desktop

This is background, not another step. The plugin's button and `install-claude`
do the same thing: they add a `kicad` entry to `claude_desktop_config.json` (in
`%APPDATA%\Claude`, or the Microsoft Store app's own folder), keep your other
settings and save the old file as `.bak`. `install-claude --dry-run` shows the
result without writing it. The entry looks like this:

```json
{
  "mcpServers": {
    "kicad": {
      "command": "C:\\Users\\you\\kicad-mcp\\Scripts\\python.exe",
      "args": ["-m", "kicad_mcp"]
    }
  }
}
```

With option B or C, `kicad-mcp status` prints the KiCad status in a terminal.

## Develop

```bash
cargo test                 # Rust core
maturin develop            # build the module into the active venv
pytest                     # Python layer, no KiCad needed
```

### Release

Every merge to `main` that changes more than documentation makes a release. The
Release workflow builds the wheels, packs them into the plugin zip, installs
that zip the way KiCad does on Windows, macOS and Linux, and attaches everything
to a GitHub release. Pull requests run the same build without releasing.

Versions are `x.y.z`: major version, minor version and bug fix revision.

* **Bug fix:** change nothing. Each merge adds one to `z`.
* **New feature:** set the next minor version in `pyproject.toml` and
  `Cargo.toml` in the same pull request, such as `0.2.0`.
* **Major version:** the same, such as `1.0.0`.

`packaging/release_version.py` prints the version of the checked-out commit. The
numbering started again at `0.1.0` in December 2026. Builds before that count as
`0.0.x`, although their tags and files say `0.1.45` to `0.1.53`. `version_epoch`
in `packaging/kicad/metadata.json` makes KiCad treat them as older. Never lower it.

The last job sends the plugin to the Cloudflare Worker in `packaging/downloads`,
which KiCad gets updates from. It keeps the 30 newest versions. The job signs in
with the identity token GitHub gives each run, so there is no password to renew.
It uploads to the Worker's `workers.dev` address, because the bot protection of
`davidkennedy.us` stops GitHub's machines.
To change the Worker, edit `worker.mjs`, run
`node --test packaging/downloads/worker.test.mjs` and deploy with
`npx wrangler deploy` in that folder.

#### Repository URL

KiCad cannot sign in to a private repository, so the URL it downloads from holds
a secret key instead:
`https://kicad.davidkennedy.us/<key>/repository.json`.
The keys are variables of the Worker `kicad-mcp-downloads` at Cloudflare: under
**Workers & Pages**, open the Worker, then **Settings > Variables and Secrets**.
Never write a key in this repository.

`LINK_KEY` is the first key, and everyone who got the URL before there were
separate keys shares it. To cut one of them off, give the others their own keys,
then change `LINK_KEY`. Everyone else can have their own:

* **Add someone:** make a random key, such as with
  `[guid]::NewGuid().ToString("N")` in PowerShell. Add it as a variable named
  `LINK_KEY_` and the person's name, such as `LINK_KEY_ANNA`, and select
  **Deploy**. Send them the URL with their key in it. Cloudflare hides the value
  of a variable of type **Secret** after that, so copy the URL first.
* **Remove someone:** delete their variable and select **Deploy**. Their KiCad
  gets no more updates, and nobody else notices. The plugin they have installed
  keeps working.

A key may hold letters, digits, `-` and `_`.

## Layout

```
src/                 Rust core and its PyO3 bindings (lib.rs)
  sexpr.rs           KiCad s-expression parser
  schematic.rs       .kicad_sch reader
  netlist.rs, bus.rs hierarchy, connectivity and net names
  board.rs           .kicad_pcb reader
  symlib.rs          symbol libraries: tables, search, loading
  scene.rs           where everything on a sheet is, and what touches what
  place.rs, route.rs positions for new parts, paths for wires
  blocks.rs          which parts form a block and where each block goes
  draw.rs            plans schematic edits and checks the nets afterwards
  schfile.rs         new projects, safe saving, undo, open-file lock
  schtools.rs        what the schematic tools do, on top of the files above
  design.rs          schematic and board merge and checks
  edit.rs            plans and checks board edits
  router.rs          autorouter download, command, result check and board edit
  checks.rs          kicad-cli commands, staging and DRC/ERC report reading
  project.rs         finds the project files and loads everything
  views.rs           JSON the tools return
  source.rs          schematic text from files or from KiCad 11 over IPC
  install.rs         Claude Desktop config location and merge
python/kicad_mcp/    MCP server (server.py), KiCad connection (link.py), autorouter runs (autoroute.py), CLI (__main__.py)
packaging/           KiCad plugin files, the script that zips them and its check, the download Worker
tests/               Python tests (fake KiCad link), Rust drawing tests, fixtures and demo checks
```
