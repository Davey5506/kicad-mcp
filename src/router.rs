//! Autorouting with an external router: KiCadRoutingTools or Vulcan's Trials.
//! Each runs as a separate program on a copy of the board. This module says
//! what to download, writes the copy, reads the router's log, compares the
//! routed copy with the live board and plans the edit that brings the new
//! copper over.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::board::{parse_board, Board, Track, Via};
use crate::checks;
use crate::edit::Plan;
use crate::project::{self, Inputs};
use crate::sexpr::{self, Node};

/// The routers to choose from. Each is pinned to one release by checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Router {
    /// MIT, Python with a compiled core. Can complete tracks that are there.
    KiCadRoutingTools,
    /// GPL-3.0, one executable. Always routes every net from nothing.
    VulcansTrials,
}

const KRT_VERSION: &str = "0.24.19";
const KRT_URL: &str = "https://github.com/drandyhaas/KiCadRoutingTools/releases/download/v0.24.19/KiCadRoutingTools-0.24.19.zip";
const KRT_SHA256: &str = "4f059c2faf3142e216d2ab1b9fccfc2b28ca20db49445c1b17b547f411f83032";
const KRT_PACKAGES: [&str; 3] = ["numpy>=1.22.0", "scipy>=1.7.0", "shapely>=2.0"];

const VT_VERSION: &str = "1.0.1";
const VT_URL: &str = "https://github.com/InfernoEmbedded/vulcans-trials/releases/download/v1.0.1/vulcans-trials-v1.0.1-";

impl Router {
    /// The name the tools take.
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "kicad_routing_tools" => Ok(Self::KiCadRoutingTools),
            "vulcans_trials" => Ok(Self::VulcansTrials),
            _ => Err(format!(
                "Unknown router {name:?}. Use kicad_routing_tools or vulcans_trials."
            )),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::KiCadRoutingTools => "KiCadRoutingTools",
            Self::VulcansTrials => "Vulcan's Trials",
        }
    }

    /// The folder the router lives in. Kept in the home folder: on Windows, a
    /// Store app's writes to AppData are only visible to that app.
    pub fn install_dir(self, home: &str) -> PathBuf {
        let (folder, version) = match self {
            Self::KiCadRoutingTools => ("router", KRT_VERSION),
            Self::VulcansTrials => ("vulcans-trials", VT_VERSION),
        };
        Path::new(home)
            .join(".kicad-mcp")
            .join(folder)
            .join(version)
    }
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

fn python_path(dir: &Path, platform: &str) -> PathBuf {
    if platform == "win32" {
        dir.join("env").join("Scripts").join("python.exe")
    } else {
        dir.join("env").join("bin").join("python")
    }
}

fn vulcans_trials_path(dir: &Path, platform: &str) -> PathBuf {
    dir.join(if platform == "win32" {
        "vulcans-trials.exe"
    } else {
        "vulcans-trials"
    })
}

fn is_arm(machine: &str) -> bool {
    matches!(machine.to_ascii_lowercase().as_str(), "arm64" | "aarch64")
}

/// The compiled part of KiCadRoutingTools for this machine, and the name
/// Python loads it by.
fn module(platform: &str, machine: &str) -> Option<(&'static str, &'static str)> {
    match (platform, is_arm(machine)) {
        ("win32", false) => Some(("grid_router-windows-x86_64.pyd", "grid_router.pyd")),
        ("darwin", true) => Some(("grid_router-macos-arm64.so", "grid_router.so")),
        ("darwin", false) => Some(("grid_router-macos-x86_64.so", "grid_router.so")),
        ("linux", false) => Some(("grid_router-linux-x86_64.so", "grid_router.so")),
        _ => None,
    }
}

/// The Vulcan's Trials release file for this machine and its checksum.
fn vulcans_trials_release(platform: &str, machine: &str) -> Option<(&'static str, &'static str)> {
    match (platform, is_arm(machine)) {
        ("win32", false) => Some((
            "x86_64-pc-windows-msvc.zip",
            "f73e2dab71217e2c86b37e5cff4762be70cf928b7f02d6e4da48105de06781a0",
        )),
        ("darwin", true) => Some((
            "aarch64-apple-darwin.tar.gz",
            "1aa55cdc55f7a39f1e9bd5718f7a0ec87342fb2d814edbc5560ea8bc06e3e324",
        )),
        ("darwin", false) => Some((
            "x86_64-apple-darwin.tar.gz",
            "98e8f8169a5bbd836bc40a2711503866a2003b67212e5ed6f981b246a7c77236",
        )),
        ("linux", false) => Some((
            "x86_64-unknown-linux-gnu.tar.gz",
            "41cecd958675aedd527419bb9b98f8a213138ddc228b23e4cda43ca235e2f7cd",
        )),
        ("linux", true) => Some((
            "aarch64-unknown-linux-gnu.tar.gz",
            "36f562acee0e453bed9fe26bc44329cba0939a95973d4070e78e34f230882f67",
        )),
        _ => None,
    }
}

/// What to download and where to put it. `archive` is the format's name in
/// Python's `shutil`. The router has a Python environment only if `python` is there.
pub fn install_plan(
    router: Router,
    home: &str,
    platform: &str,
    machine: &str,
) -> Result<Value, String> {
    let missing = || {
        format!(
            "{} has no ready-made build for {platform} on {machine}.",
            router.title()
        )
    };
    let dir = router.install_dir(home);
    let ready = s(&dir.join("ready"));
    match router {
        Router::KiCadRoutingTools => {
            let (from, to) = module(platform, machine).ok_or_else(missing)?;
            let native = dir.join("plugins").join("rust_router");
            Ok(json!({
                "router": router.title(), "version": KRT_VERSION,
                "url": KRT_URL, "sha256": KRT_SHA256, "archive": "zip",
                "dir": s(&dir), "ready": ready, "packages": KRT_PACKAGES,
                "env": s(&dir.join("env")), "python": s(&python_path(&dir, platform)),
                "module_from": s(&native.join(from)), "module_to": s(&native.join(to)),
            }))
        }
        Router::VulcansTrials => {
            let (file, sha256) = vulcans_trials_release(platform, machine).ok_or_else(missing)?;
            Ok(json!({
                "router": router.title(), "version": VT_VERSION,
                "url": format!("{VT_URL}{file}"), "sha256": sha256,
                "archive": if file.ends_with(".zip") { "zip" } else { "gztar" },
                "dir": s(&dir), "ready": ready,
                // The release archives do not mark the program as executable.
                "executable": s(&vulcans_trials_path(&dir, platform)),
            }))
        }
    }
}

/// Finds the installed router: the start of the command that runs it.
pub fn locate(router: Router, home: &str, platform: &str) -> Result<Vec<String>, String> {
    let dir = router.install_dir(home);
    let files = match router {
        Router::KiCadRoutingTools => vec![
            python_path(&dir, platform),
            dir.join("plugins").join("py_router").join("autoroute.py"),
        ],
        Router::VulcansTrials => vec![vulcans_trials_path(&dir, platform)],
    };
    // `ready` is written last, so a broken install does not count.
    if files.iter().all(|f| f.is_file()) && dir.join("ready").is_file() {
        Ok(files.iter().map(|f| s(f)).collect())
    } else {
        Err(format!(
            "{} is not installed. `install_autorouter` downloads it; ask the user first.",
            router.title()
        ))
    }
}

/// The board text without its tracks and vias. Locked ones stay.
pub fn strip_routing(text: &str) -> Result<String, String> {
    let open = text.find('(').ok_or("The board text is empty.")?;
    let spans = sexpr::item_spans(text, open).map_err(|e| e.message)?;
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for r in spans {
        let item = &text[r.clone()];
        if !["(segment", "(arc", "(via"].iter().any(|h| {
            item.strip_prefix(h)
                .is_some_and(|t| t.starts_with(|c: char| c.is_whitespace() || c == '('))
        }) {
            continue;
        }
        if sexpr::parse(item).is_ok_and(|n| n.flag("locked")) {
            continue;
        }
        out.push_str(&text[from..r.start]);
        from = r.end;
    }
    out.push_str(&text[from..]);
    Ok(out)
}

/// The board text with every part locked. Vulcan's Trials writes parts that are
/// not locked anew, with their angle rounded to 0.1 degrees.
fn lock_footprints(text: &str) -> Result<String, String> {
    let open = text.find('(').ok_or("The board text is empty.")?;
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for r in sexpr::item_spans(text, open).map_err(|e| e.message)? {
        let item = &text[r.clone()];
        if !item
            .strip_prefix("(footprint")
            .is_some_and(|t| t.starts_with(char::is_whitespace))
            || sexpr::parse(item).is_ok_and(|n| n.flag("locked"))
        {
            continue;
        }
        // Behind the head and the library name.
        let parts = sexpr::item_spans(text, r.start).map_err(|e| e.message)?;
        let Some(name) = parts.get(1) else { continue };
        out.push_str(&text[from..name.end]);
        out.push_str(" (locked yes)");
        from = name.end;
    }
    out.push_str(&text[from..]);
    Ok(out)
}

/// Writes the copy to route and returns the command to run, with the
/// environment variables it needs.
pub fn prepare(
    router: Router,
    inputs: &Inputs,
    work_dir: &Path,
    home: &str,
    platform: &str,
    replace_existing: bool,
) -> Result<Value, String> {
    let mut argv = locate(router, home, platform)?;
    let text = inputs
        .board_text
        .as_deref()
        .ok_or("KiCad did not send the live board, so it cannot be routed.")?;
    let board = parse_board(text).map_err(|e| e.message)?;
    if board.outline.is_none() {
        return Err("The board has no outline. Draw one on Edge.Cuts first.".into());
    }
    // Vulcan's Trials ignores what the present tracks connect: it would drop
    // the unlocked ones without being asked to.
    let loose = strip_routing(text)?;
    if router == Router::VulcansTrials && !replace_existing && loose != text {
        return Err("Vulcan's Trials cannot complete present tracks, it routes every net from nothing. Use replace_existing=true to replace the unlocked tracks and vias, or kicad_routing_tools to complete them.".into());
    }
    let dir = project::project_dir(inputs)
        .ok_or("KiCad did not say where the project is. Save the project first.")?;
    let name = project::locate(inputs, "kicad_pro")
        .and_then(|p| p.file_stem().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "board".into());
    let mut source = if replace_existing {
        loose
    } else {
        text.to_string()
    };
    if router == Router::VulcansTrials {
        source = lock_footprints(&source)?;
    }
    let staged = checks::stage(work_dir, &dir, &format!("{name}.kicad_pcb"), &source)
        .map_err(|e| format!("Could not copy the board: {e}"))?;
    let output = work_dir.join("routed.kicad_pcb");
    let mut env = json!({});
    match router {
        Router::KiCadRoutingTools => {
            // Unbuffered, so the log shows progress as it happens.
            argv.insert(1, "-u".into());
            argv.extend([s(&staged), s(&output)]);
            argv.extend(["--board-rules", "--keep-placement"].map(String::from));
        }
        Router::VulcansTrials => {
            argv.extend(["--headless", "--mode", "route", "--input"].map(String::from));
            argv.extend([s(&staged), "--output".into(), s(&output)]);
            // Without this it looks for a running KiCad, deletes the tracks on
            // the open board and puts its own there. A socket that does not
            // exist stops the search.
            argv.extend(["--kicad-ipc".into(), s(&work_dir.join("no-kicad.sock"))]);
            env["VULCANS_MEM_LOG"] = json!(s(&work_dir.join("memory.log")));
        }
    }
    Ok(json!({
        "argv": argv,
        "env": env,
        "output": s(&output),
        "log": s(&work_dir.join("autoroute.log")),
    }))
}

/// How far the router is, from its log.
pub fn progress(router: Router, log: &str) -> Value {
    match router {
        Router::KiCadRoutingTools => {
            let steps: Vec<&str> = log
                .lines()
                .filter_map(|l| {
                    l.strip_prefix("  [")?
                        .split_once("] ")?
                        .1
                        .split_once(": rc=")
                })
                .map(|(name, _)| name)
                .collect();
            let says = log
                .lines()
                .rev()
                .find_map(|l| l.strip_prefix("AUTOROUTE: "));
            json!({ "steps_done": steps, "router_says": says })
        }
        Router::VulcansTrials => {
            let says = log.lines().rev().find_map(|l| {
                l.trim_start()
                    .strip_prefix("[Router] Pass ")
                    .map(|rest| format!("Pass {rest}"))
                    .or_else(|| l.strip_prefix("[Auto-Router] ").map(String::from))
            });
            json!({ "router_says": says })
        }
    }
}

type Key = (String, String, [i64; 4], Option<[i64; 2]>, i64);

/// Vulcan's Trials writes four decimals. Cutting both sides to that first
/// keeps a value near a half from rounding two ways.
fn um(mm: f64) -> i64 {
    let mm: f64 = format!("{mm:.4}").parse().unwrap_or(mm);
    (mm * 1000.0).round() as i64
}

fn nm(mm: f64) -> i64 {
    (mm * 1_000_000.0).round() as i64
}

fn track_key(t: &Track) -> Key {
    let (a, b) = ((um(t.start.0), um(t.start.1)), (um(t.end.0), um(t.end.1)));
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    (
        t.net.clone(),
        t.layer.clone(),
        [a.0, a.1, b.0, b.1],
        t.mid.map(|m| [um(m.0), um(m.1)]),
        um(t.width),
    )
}

fn via_key(v: &Via) -> Key {
    (
        v.net.clone(),
        String::new(),
        [um(v.at.0), um(v.at.1), um(v.drill), 0],
        None,
        um(v.size),
    )
}

/// Splits items into (only in `before`, only in `after`), counting repeats.
fn difference<'a, T, K: Eq + Hash>(
    before: &'a [T],
    after: &'a [T],
    key: impl Fn(&T) -> K,
) -> (Vec<&'a T>, Vec<&'a T>) {
    let mut left: HashMap<K, Vec<&T>> = HashMap::new();
    for t in before {
        left.entry(key(t)).or_default().push(t);
    }
    let added = after
        .iter()
        .filter(|t| left.get_mut(&key(t)).and_then(Vec::pop).is_none())
        .collect();
    let gone = before
        .iter()
        .filter(|t| {
            left.get(&key(t))
                .is_some_and(|v| v.iter().any(|x| std::ptr::eq(*x, *t)))
        })
        .collect();
    (gone, added)
}

fn length(z: &Node, name: &str) -> Option<i64> {
    z.child(name)?.arg_f64(0).map(nm)
}

/// A zone's id and the edit that would draw it.
type Zone = (String, Value);

/// The board's zones and rule areas. Teardrops are left out: KiCad makes them itself.
fn zones(text: &str) -> Result<Vec<Zone>, String> {
    let root = sexpr::parse(text).map_err(|e| e.message)?;
    let table: HashMap<&str, &str> = root
        .children("net")
        .filter_map(|n| Some((n.arg(0)?, n.arg(1)?)))
        .collect();
    let mut out = Vec::new();
    for z in root.children("zone").filter(|z| {
        z.child("attr")
            .is_none_or(|a| a.child("teardrop").is_none())
    }) {
        let net = z
            .value("net_name")
            .or_else(|| z.value("net").map(|n| table.get(n).copied().unwrap_or(n)))
            .unwrap_or("");
        let layers: Vec<&str> = z
            .value("layer")
            .into_iter()
            .chain(
                z.child("layers")
                    .map(Node::as_list)
                    .unwrap_or_default()
                    .iter()
                    .skip(1)
                    .filter_map(Node::as_atom),
            )
            .collect();
        let Some(pts) = z.child("polygon").and_then(|p| p.child("pts")) else {
            continue;
        };
        let points: Vec<[i64; 2]> = pts
            .children("xy")
            .filter_map(|p| Some([nm(p.arg_f64(0)?), nm(p.arg_f64(1)?)]))
            .collect();
        let fill = z.child("fill");
        let connection = match z.value("connect_pads") {
            Some("yes") => "ZCS_FULL",
            Some("no") => "ZCS_NONE",
            Some("thru_hole_only") => "ZCS_PTH_THERMAL",
            _ => "ZCS_THERMAL",
        };
        // KiCad's names for what a rule area can forbid, in the file and over IPC.
        let keepout = z.child("keepout").map(|k| {
            [
                ("copperpour", "keepout_copper"),
                ("tracks", "keepout_tracks"),
                ("vias", "keepout_vias"),
                ("pads", "keepout_pads"),
                ("footprints", "keepout_footprints"),
            ]
            .into_iter()
            .filter(|(file, _)| k.value(file) == Some("not_allowed"))
            .map(|(_, ipc)| ipc)
            .collect::<Vec<_>>()
        });
        let edit = json!({
            "op": "zone", "net": net, "layers": layers, "points": points,
            "priority": z.value("priority").and_then(|p| p.parse::<i64>().ok()).unwrap_or(0),
            "clearance_nm": z.child("connect_pads").and_then(|c| length(c, "clearance")),
            "min_thickness_nm": length(z, "min_thickness"),
            "thermal_gap_nm": fill.and_then(|f| length(f, "thermal_gap")),
            "thermal_width_nm": fill.and_then(|f| length(f, "thermal_bridge_width")),
            "connection": connection, "keepout": keepout, "name": z.value("name").unwrap_or(""),
        });
        let id = z.value("uuid").or_else(|| z.value("tstamp"));
        out.push((id.unwrap_or("").to_string(), edit));
    }
    Ok(out)
}

/// Zones are the same when the same edit would draw them.
fn zone_key(z: &Zone) -> String {
    z.1.to_string()
}

/// What must stay the same between starting the router and applying its result.
fn moved(a: &Board, b: &Board) -> Option<String> {
    if a.footprints.len() != b.footprints.len() {
        return Some("footprints were added or removed".into());
    }
    let by_id: HashMap<&str, _> = a.footprints.iter().map(|f| (f.uuid.as_str(), f)).collect();
    for f in &b.footprints {
        let same = by_id.get(f.uuid.as_str()).is_some_and(|o| {
            um(o.x) == um(f.x)
                && um(o.y) == um(f.y)
                && um(o.rotation) == um(f.rotation)
                && o.layer == f.layer
                && o.pads.len() == f.pads.len()
                && o.pads.iter().zip(&f.pads).all(|(p, q)| p.net == q.net)
        });
        if !same {
            return Some(format!("{} changed", f.reference));
        }
    }
    let bounds = |x: &Board| {
        x.outline
            .map(|o| [o.min_x, o.min_y, o.max_x, o.max_y].map(um))
    };
    if bounds(a) != bounds(b) {
        return Some("the outline changed".into());
    }
    None
}

/// Plans the edit that gives the live board the routed copy's copper.
/// `started` is the live board the router began from.
pub fn plan(started: &str, live: &str, routed: &str) -> Result<Plan, String> {
    let read = |t: &str| parse_board(t).map_err(|e| e.message);
    let (started_board, live_board, routed_board) = (read(started)?, read(live)?, read(routed)?);
    let mut plan = Plan::default();
    let edited = |what: String| {
        format!("The board was edited while it was being routed ({what}). Run `autoroute` again.")
    };
    if let Some(what) = moved(&started_board, &live_board) {
        plan.errors.push(edited(what));
    }
    let (a, b) = difference(&started_board.tracks, &live_board.tracks, track_key);
    let (c, d) = difference(&started_board.vias, &live_board.vias, via_key);
    if !(a.is_empty() && b.is_empty() && c.is_empty() && d.is_empty()) {
        plan.errors.push(edited("tracks or vias changed".into()));
    }
    let (started_zones, live_zones, routed_zones) = (zones(started)?, zones(live)?, zones(routed)?);
    let (a, b) = difference(&started_zones, &live_zones, zone_key);
    if !(a.is_empty() && b.is_empty()) {
        plan.errors.push(edited("zones changed".into()));
    }
    if let Some(what) = moved(&live_board, &routed_board) {
        plan.errors
            .push(format!("The router altered more than the copper: {what}."));
    }

    let (old_tracks, new_tracks) = difference(&live_board.tracks, &routed_board.tracks, track_key);
    let (old_vias, new_vias) = difference(&live_board.vias, &routed_board.vias, via_key);
    let (old_zones, new_zones) = difference(&live_zones, &routed_zones, zone_key);
    let gone: Vec<&str> = old_tracks
        .iter()
        .map(|t| t.uuid.as_str())
        .chain(old_vias.iter().map(|v| v.uuid.as_str()))
        .chain(old_zones.iter().map(|z| z.0.as_str()))
        .collect();
    if gone.iter().any(|u| u.is_empty()) {
        plan.errors.push(
            "Some tracks or zones have no id in the board data, so they cannot be replaced.".into(),
        );
    }
    if !gone.is_empty() {
        plan.ops.push(json!({ "op": "delete", "uuids": gone }));
    }
    for t in &new_tracks {
        plan.ops.push(json!({
            "op": "track", "net": t.net, "layer": t.layer, "width_nm": nm(t.width),
            "start": [nm(t.start.0), nm(t.start.1)], "end": [nm(t.end.0), nm(t.end.1)],
            // Only arcs have one.
            "mid": t.mid.map(|m| [nm(m.0), nm(m.1)]),
        }));
    }
    for v in &new_vias {
        plan.ops.push(json!({
            "op": "via", "net": v.net, "x_nm": nm(v.at.0), "y_nm": nm(v.at.1),
            "diameter_nm": nm(v.size), "drill_nm": nm(v.drill),
        }));
    }
    plan.ops.extend(new_zones.iter().map(|z| z.1.clone()));
    plan.summary = format!(
        "Autoroute: add {} track segments, {} vias and {} zones, remove {} old tracks and vias and {} old zones",
        new_tracks.len(), new_vias.len(), new_zones.len(),
        old_tracks.len() + old_vias.len(), old_zones.len()
    );
    Ok(plan)
}

/// Compares the rule check of the routed copy with the one of the board before
/// routing. The result can be applied when routing added no errors.
pub fn verdict(before: &Value, after: &Value) -> Value {
    let errors = |v: &Value| v["errors"].as_u64();
    let open = |v: &Value| v["unconnected"]["count"].as_u64();
    let (Some(b), Some(a), Some(was_open), Some(is_open)) =
        (errors(before), errors(after), open(before), open(after))
    else {
        return json!({ "clean": false, "summary": "KiCad's rule check did not finish, so the result is unchecked." });
    };
    json!({
        "clean": a <= b,
        "errors_before": b, "errors_after": a,
        "unconnected_before": was_open, "unconnected_after": is_open,
        "summary": format!(
            "{} DRC errors ({b} before routing), {is_open} unconnected items ({was_open} before).", a
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"(kicad_pcb (version 20260101)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
      (footprint "R" (layer "F.Cu") (uuid "u1") (at 10 10 0) (property "Reference" "R1")
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net "A")))
      (gr_rect (start 0 0) (end 30 20) (layer "Edge.Cuts"))"#;
    const OLD: &str = r#"(segment (start 1 1) (end 2 1) (width 0.2) (layer "F.Cu") (net "A") (uuid "t1"))
      (segment (start 5 5) (end 6 5) (width 0.2) (locked yes) (layer "F.Cu") (net "A") (uuid "t2"))
      (via (at 2 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "A") (uuid "v1"))"#;

    fn board(copper: &str) -> String {
        format!("{HEAD}\n{copper})")
    }

    #[test]
    fn stripping_keeps_locked_tracks_and_everything_else() {
        let out = strip_routing(&board(OLD)).unwrap();
        let b = parse_board(&out).unwrap();
        assert_eq!(b.tracks.len(), 1);
        assert_eq!(b.tracks[0].uuid, "t2");
        assert!(b.vias.is_empty());
        assert_eq!(b.footprints.len(), 1);
        assert!(b.outline.is_some());
    }

    #[test]
    fn plan_keeps_unchanged_copper_and_swaps_the_rest() {
        let live = board(OLD);
        // t1 comes back with its ends swapped, the via is gone, one track is new.
        let routed = board(
            r#"(segment (start 2 1) (end 1 1) (width 0.2) (layer "F.Cu") (net "A") (uuid "x"))
               (segment (start 5 5) (end 6 5) (width 0.2) (layer "F.Cu") (net "A") (uuid "y"))
               (segment (start 6 5) (end 7 6) (width 0.3) (layer "B.Cu") (net "A") (uuid "z"))
               (zone (net "GND") (layer "B.Cu") (uuid "zz") (connect_pads (clearance 0.2)) (min_thickness 0.25)
                 (fill yes (thermal_gap 0.3) (thermal_bridge_width 0.4))
                 (polygon (pts (xy 1 1) (xy 9 1) (xy 9 9))))"#,
        );
        let p = plan(&live, &live, &routed).unwrap();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.ops.len(), 3, "{:?}", p.ops);
        assert_eq!(p.ops[0], json!({"op": "delete", "uuids": ["v1"]}));
        assert_eq!(p.ops[1]["width_nm"], 300_000);
        assert_eq!(p.ops[2]["op"], "zone");
        assert_eq!(p.ops[2]["clearance_nm"], 200_000);
        assert_eq!(p.ops[2]["points"][1], json!([9_000_000, 1_000_000]));
    }

    fn pour(id: &str, width: u32, pads: &str) -> String {
        format!(
            r#"(zone (net "GND") (layer "B.Cu") (uuid "{id}") (connect_pads {pads} (clearance 0.2))
              (polygon (pts (xy 0 0) (xy {width} 0) (xy {width} 9))))"#
        )
    }

    #[test]
    fn a_redrawn_pour_replaces_the_old_one() {
        let live = board(&pour("old", 5, ""));
        let p = plan(&live, &live, &board(&pour("new", 30, "yes"))).unwrap();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.ops[0], json!({"op": "delete", "uuids": ["old"]}));
        assert_eq!(p.ops[1]["points"][1], json!([30_000_000, 0]));
        assert_eq!(p.ops[1]["connection"], "ZCS_FULL");
        // The same pour under a new id is left alone.
        let same = plan(&live, &live, &board(&pour("new", 5, ""))).unwrap();
        assert!(same.ops.is_empty(), "{:?}", same.ops);
    }

    #[test]
    fn a_zone_drawn_while_routing_is_not_deleted() {
        let p = plan(&board(""), &board(&pour("mine", 5, "")), &board("")).unwrap();
        assert!(p.errors[0].contains("zones changed"));
    }

    #[test]
    fn keepouts_come_over_and_teardrops_do_not() {
        let area = r#"(polygon (pts (xy 1 1) (xy 2 1) (xy 2 2)))"#;
        let routed = board(&format!(
            r#"(zone (layers "F.Cu" "B.Cu") (uuid "k") (name "slot")
                 (keepout (tracks allowed) (vias allowed) (pads allowed) (copperpour not_allowed) (footprints allowed)) {area})
               (zone (net "A") (layer "F.Cu") (uuid "d") (attr (teardrop (type padvia))) {area})"#
        ));
        let p = plan(&board(""), &board(""), &routed).unwrap();
        assert_eq!(p.ops.len(), 1, "{:?}", p.ops);
        assert_eq!(p.ops[0]["keepout"], json!(["keepout_copper"]));
        assert_eq!(p.ops[0]["name"], "slot");
    }

    #[test]
    fn repeated_tracks_are_counted() {
        let one =
            r#"(segment (start 1 1) (end 2 1) (width 0.2) (layer "F.Cu") (net "A") (uuid "t1"))"#;
        let two = format!("{one}{}", one.replace("t1", "t2"));
        let p = plan(&board(&two), &board(&two), &board(one)).unwrap();
        assert_eq!(p.ops.len(), 1);
        assert_eq!(p.ops[0]["uuids"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_edited_board_or_a_moved_part_is_refused() {
        let live = board(OLD);
        let edited = board("");
        assert!(plan(&live, &edited, &live).unwrap().errors[0].contains("edited while"));
        let shifted = live.replace("(at 10 10 0)", "(at 11 10 0)");
        assert!(plan(&live, &live, &shifted).unwrap().errors[0].contains("R1 changed"));
        assert!(plan(&live, &shifted, &live).unwrap().errors[0].contains("edited while"));
    }

    #[test]
    fn log_gives_the_steps() {
        let p = progress(Router::KiCadRoutingTools, "AUTOROUTE_PLAN: {}\n  [01] planes: rc=0\n  [02] fanout_U1: rc=0\nAUTOROUTE: shipped x: 0 open, 0 DRC\n");
        assert_eq!(p["steps_done"], json!(["planes", "fanout_U1"]));
        assert_eq!(p["router_says"], "shipped x: 0 open, 0 DRC");
    }

    #[test]
    fn verdict_needs_no_new_errors() {
        let drc = |e: u64, u: u64| json!({"errors": e, "unconnected": {"count": u}});
        assert_eq!(verdict(&drc(2, 9), &drc(2, 0))["clean"], true);
        assert_eq!(verdict(&drc(0, 9), &drc(1, 0))["clean"], false);
        assert_eq!(verdict(&drc(0, 9), &json!({}))["clean"], false);
    }

    #[test]
    fn vulcans_trials_log_gives_the_last_pass() {
        let log =
            "Loaded 'x'\n  [Router] Pass 1/15: Routed 3/9 connections (33.3%) [0.1s elapsed]\n";
        let says = |log: &str| progress(Router::VulcansTrials, log)["router_says"].clone();
        assert_eq!(
            says(log),
            "Pass 1/15: Routed 3/9 connections (33.3%) [0.1s elapsed]"
        );
        assert_eq!(
            says(&format!("{log}[Auto-Router] Done in 2.00s: 9/9\nSaved\n")),
            "Done in 2.00s: 9/9"
        );
        assert_eq!(says("Loaded 'x'\n"), Value::Null);
    }

    #[test]
    fn arcs_come_over_as_arcs() {
        let arc = |id: &str, mid: &str| {
            format!(
                r#"(arc (start 1 1) (mid {mid}) (end 3 1) (width 0.2) (layer "F.Cu") (net "A") (uuid "{id}"))"#
            )
        };
        let live = board(&arc("a1", "2 0"));
        let p = plan(&live, &live, &board(&arc("b1", "2 0"))).unwrap();
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        let p = plan(&live, &live, &board(&arc("b1", "2 2"))).unwrap();
        assert_eq!(p.ops[0], json!({"op": "delete", "uuids": ["a1"]}));
        assert_eq!(p.ops[1]["mid"], json!([2_000_000, 2_000_000]));
    }

    #[test]
    fn tracks_written_with_four_decimals_are_the_same() {
        let track = |x: &str| {
            board(&format!(
                r#"(segment (start {x} 1) (end 2 1) (width 0.2) (layer "F.Cu") (net "A") (uuid "t"))"#
            ))
        };
        for (full, cut) in [("1.000499", "1.0005"), ("1.123451", "1.1235")] {
            let p = plan(&track(full), &track(full), &track(cut)).unwrap();
            assert!(p.ops.is_empty(), "{full}: {:?}", p.ops);
        }
    }

    #[test]
    fn locking_parts_changes_nothing_else() {
        let once = lock_footprints(&board(OLD)).unwrap();
        assert!(once.contains(r#"(footprint "R" (locked yes) (layer "F.Cu")"#));
        assert_eq!(once.replacen(" (locked yes)", "", 1), board(OLD));
        assert_eq!(lock_footprints(&once).unwrap(), once);
    }

    #[test]
    fn vulcans_trials_is_kept_away_from_the_open_board() {
        let tmp = std::env::temp_dir().join(format!("kicad-mcp-vt-{}", std::process::id()));
        let (home, work, proj) = (tmp.join("home"), tmp.join("work"), tmp.join("proj"));
        let dir = Router::VulcansTrials.install_dir(&s(&home));
        for d in [&dir, &work, &proj] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(dir.join("vulcans-trials"), "").unwrap();
        std::fs::write(dir.join("ready"), "").unwrap();
        std::fs::write(proj.join("p.kicad_pro"), "{}").unwrap();
        let inputs = Inputs {
            project_path: Some(s(&proj)),
            project_name: Some("p".into()),
            board_text: Some(board(OLD)),
            ..Default::default()
        };
        let run = |replace| {
            prepare(
                Router::VulcansTrials,
                &inputs,
                &work,
                &s(&home),
                "linux",
                replace,
            )
        };
        assert!(run(false).unwrap_err().contains("replace_existing=true"));
        let p = run(true).unwrap();
        let argv: Vec<&str> = p["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let after = |flag: &str| argv[argv.iter().position(|a| *a == flag).unwrap() + 1];
        assert!(argv.contains(&"--headless"));
        assert_eq!(after("--mode"), "route");
        assert!(!Path::new(after("--kicad-ipc")).exists());
        assert!(after("--kicad-ipc").starts_with(&s(&work)));
        assert_ne!(after("--input"), after("--output"));
        let copy = std::fs::read_to_string(after("--input")).unwrap();
        assert!(copy.contains("(locked yes) (layer") && !copy.contains("\"t1\""));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_missing_install_says_what_to_do() {
        for name in ["kicad_routing_tools", "vulcans_trials"] {
            let router = Router::parse(name).unwrap();
            let e = locate(router, "/nowhere", "linux").unwrap_err();
            assert!(e.contains(router.title()) && e.contains("install_autorouter"));
        }
        assert!(Router::parse("x").unwrap_err().contains("vulcans_trials"));
        let krt = Router::KiCadRoutingTools;
        assert!(install_plan(krt, "/h", "linux", "aarch64").is_err());
        let p = install_plan(krt, "/h", "win32", "AMD64").unwrap();
        assert!(p["module_to"]
            .as_str()
            .unwrap()
            .ends_with("grid_router.pyd"));
    }

    #[test]
    fn vulcans_trials_downloads_fit_the_machine() {
        let vt = Router::VulcansTrials;
        let p = install_plan(vt, "/h", "win32", "AMD64").unwrap();
        assert_eq!(p["archive"], "zip");
        assert!(p["url"]
            .as_str()
            .unwrap()
            .ends_with("/v1.0.1/vulcans-trials-v1.0.1-x86_64-pc-windows-msvc.zip"));
        assert!(p["executable"].as_str().unwrap().ends_with(".exe"));
        assert!(p.get("python").is_none());
        let p = install_plan(vt, "/h", "linux", "aarch64").unwrap();
        assert_eq!(p["archive"], "gztar");
        assert!(install_plan(vt, "/h", "win32", "ARM64").is_err());
    }
}
