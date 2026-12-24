//! The JSON views of a design that the MCP tools return.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};

use crate::board::Pad;
use crate::design::{footprint_differs, linked, natural, Design, Finding, Part, Severity};
use crate::netlist::{Net, NetNode};
use crate::project::{BoardSource, Loaded};
use crate::schfile;
use crate::source::SourceKind;
use crate::table::{num, table, Select};

/// Longest finding the snapshot and part views show; `findings` gives all of it.
const MESSAGE_CHARS: usize = 300;

fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// A finding with a very long message cut; `findings` has the whole text.
fn short_finding(f: &Finding) -> Value {
    let mut message: String = f.message.chars().take(MESSAGE_CHARS).collect();
    if message.len() < f.message.len() {
        message.push_str("... (see design_findings)");
    }
    json!({ "severity": f.severity.as_str(), "kind": f.kind, "message": message })
}

/// Letters at the start of a reference, such as `R` in `R12`.
fn kind_of(reference: &str) -> String {
    let k: String = reference
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if k.is_empty() {
        "?".into()
    } else {
        k
    }
}

fn sorted_parts(d: &Design) -> Vec<&Part> {
    let mut parts: Vec<&Part> = d.parts.values().collect();
    parts.sort_by_key(|p| natural(&p.reference));
    parts
}

pub fn summary(l: &Loaded) -> Value {
    let d = &l.design;
    let b = &d.board;
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for p in d.parts.values() {
        *kinds.entry(kind_of(&p.reference)).or_default() += 1;
    }
    let fps = &b.footprints;
    let bottom = fps.iter().filter(|f| f.layer == "B.Cu").count();
    let count = |s: Severity| d.findings.iter().filter(|f| f.severity == s).count();
    let top: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| f.severity != Severity::Info)
        .take(15)
        .map(short_finding)
        .collect();
    let notes: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Info)
        .take(5)
        .map(short_finding)
        .collect();
    json!({
        "files": {
            "schematic": l.schematic_file.as_ref().map(|p| p.display().to_string()),
            "board": l.board_file.as_ref().map(|p| p.display().to_string()),
            "board_source": l.board_source.as_str(),
            "schematic_source": l.schematic_source.as_str(),
        },
        "schematic": d.netlist.as_ref().map(|n| json!({
            "title": n.title,
            "file_version": n.file_version,
            "sheets": n.sheet_count,
            "components": n.components.len(),
            "nets": n.nets.len(),
        })),
        "board": {
            "title": b.title,
            "file_version": b.file_version,
            "copper_layers": b.copper_layers,
            "outline_mm": b.outline.map(|o| json!({
                "width": round(o.width()), "height": round(o.height()),
                "min_x": round(o.min_x), "min_y": round(o.min_y),
            })),
            "footprints": {
                "total": fps.len(),
                "top": fps.len() - bottom,
                "bottom": bottom,
                "smd": fps.iter().filter(|f| f.smd).count(),
                "dnp": fps.iter().filter(|f| f.dnp).count(),
            },
            "tracks": b.track_count,
            "vias": b.via_count,
            "zones": b.zone_count,
            "nets_with_copper": b.copper.len(),
        },
        "parts_by_kind": kinds,
        "checks": {
            "errors": count(Severity::Error),
            "warnings": count(Severity::Warning),
            "info": count(Severity::Info),
            "top": top,
            "notes": notes,
        },
        "problems": l.problems,
    })
}

/// Net name, pin name and pin type of every schematic pin, by reference and number.
fn schematic_pins(d: &Design) -> HashMap<(&str, &str), (&Net, &NetNode)> {
    d.netlist
        .iter()
        .flat_map(|n| &n.nets)
        .flat_map(|net| {
            net.nodes
                .iter()
                .map(move |x| ((x.reference.as_str(), x.pin.as_str()), (net, x)))
        })
        .collect()
}

fn text(s: &str) -> Value {
    if s.is_empty() || s == "~" {
        Value::Null
    } else {
        json!(s)
    }
}

const PAD_COLUMNS: [&str; 6] = [
    "x_mm",
    "y_mm",
    "width_mm",
    "height_mm",
    "angle_deg",
    "layers",
];

/// Where a pad is and how large, in board coordinates, for `PAD_COLUMNS`. Width is
/// along X; only a pad at an odd angle keeps its own axes and says the angle.
fn pad_cells(pad: Option<&Pad>) -> [Value; 6] {
    let Some(p) = pad else {
        return Default::default();
    };
    let turn = p.angle.rem_euclid(180.0);
    let (w, h, angle) = if turn.abs() < 1e-6 || (180.0 - turn).abs() < 1e-6 {
        (p.size.0, p.size.1, Value::Null)
    } else if (turn - 90.0).abs() < 1e-6 {
        (p.size.1, p.size.0, Value::Null)
    } else {
        (p.size.0, p.size.1, num(turn))
    };
    let copper: Vec<&str> = p
        .layers
        .iter()
        .map(String::as_str)
        .filter(|l| l.ends_with(".Cu"))
        .collect();
    let layers = if copper.contains(&"*.Cu") {
        "all".to_string()
    } else {
        copper.join(" ")
    };
    [
        num(p.at.0),
        num(p.at.1),
        num(w),
        num(h),
        angle,
        json!(layers),
    ]
}

/// Paste and mask openings are pads too, but nothing connects to them.
fn has_copper(p: &Pad) -> bool {
    p.layers.is_empty() || p.layers.iter().any(|l| l.ends_with(".Cu"))
}

/// `name` when it differs from the net it is shown beside. Names KiCad made up
/// count too, because edits need the board's name. Only an unused pin's own net
/// is the same net under any name.
fn other_name(name: &str, beside: &str) -> Value {
    let unused = |n: &str| n.starts_with("unconnected-(");
    if name == beside || (unused(name) && unused(beside)) {
        Value::Null
    } else {
        json!(name)
    }
}

/// One part. `pins` picks pins by number, name or net.
pub fn component(d: &Design, reference: &str, pins: &Select) -> Option<Value> {
    let part = d.parts.get(reference).or_else(|| {
        d.parts
            .values()
            .find(|p| p.reference.eq_ignore_ascii_case(reference))
    })?;
    // A second footprint with a used reference is not the schematic's part.
    let mut nodes: BTreeMap<&str, (&Net, &NetNode)> = BTreeMap::new();
    if part.schematic.is_some() {
        for net in d.netlist.iter().flat_map(|n| &n.nets) {
            for x in net.nodes.iter().filter(|x| x.reference == part.reference) {
                nodes.insert(x.pin.as_str(), (net, x));
            }
        }
    }
    let mut rows = Vec::new();
    let mut add = |number: &str, node: Option<&(&Net, &NetNode)>, pad: Option<&Pad>| {
        let (name, kind, schematic) = node.map_or(("", "", ""), |(net, x)| {
            (x.pin_name.as_str(), x.pin_type.as_str(), net.name.as_str())
        });
        let net = pad.map_or(schematic, |p| p.net.as_str());
        if !pins.matches([number, name, net, schematic]) {
            return;
        }
        let mut row = vec![json!(number), text(name), text(kind), text(net)];
        row.extend(pad_cells(pad));
        row.push(if node.is_some() {
            other_name(schematic, net)
        } else {
            Value::Null
        });
        rows.push(row);
    };
    let mut on_board = HashSet::new();
    for p in part.board.iter().flat_map(|f| &f.pads) {
        if has_copper(p) {
            on_board.insert(p.number.as_str());
            add(&p.number, nodes.get(p.number.as_str()), Some(p));
        }
    }
    for (number, node) in &nodes {
        if !on_board.contains(number) {
            add(number, Some(node), None);
        }
    }
    let mut columns = vec!["pin", "name", "type", "net"];
    columns.extend(PAD_COLUMNS);
    columns.push("schematic_net");

    let needle = format!("{} ", part.reference);
    let renamed = format!("Schematic {needle}");
    let findings: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| {
            f.message.starts_with(&needle)
                || f.message.starts_with(&renamed)
                || f.message.contains(&format!("{}.", part.reference))
        })
        .take(10)
        .map(short_finding)
        .collect();
    let mut out = json!({
        "reference": part.reference,
        "schematic": part.schematic.as_ref().map(|c| {
            let mut v = json!({
                "value": c.value, "footprint": c.footprint, "lib_id": c.lib_id, "sheet": c.sheet,
                "fields": c.fields.iter()
                    .filter(|(k, x)| !text(x).is_null() && !matches!(k.as_str(), "Reference" | "Value" | "Footprint")).cloned().collect::<BTreeMap<_, _>>(),
            });
            flag(&mut v, "dnp", c.dnp);
            flag(&mut v, "not_in_bom", !c.in_bom);
            flag(&mut v, "not_on_board", !c.on_board);
            v
        }),
        "board": part.board.as_ref().map(|f| {
            let mut v = json!({
                "footprint": f.footprint, "value": f.value, "layer": f.layer,
                "x_mm": num(f.x), "y_mm": num(f.y), "rotation_deg": num(f.rotation),
            });
            // Edits find parts by the board's reference.
            if f.reference != part.reference {
                v["reference"] = json!(f.reference);
            }
            flag(&mut v, "locked", f.locked);
            flag(&mut v, "dnp", f.dnp);
            v
        }),
        "pins": table(&columns, rows, pins.limit),
    });
    if !findings.is_empty() {
        out["findings"] = json!(findings);
    }
    Some(out)
}

/// Adds a flag only when it is set.
fn flag(v: &mut Value, key: &str, on: bool) {
    if on {
        v[key] = json!(true);
    }
}

/// One net. `pads` picks pads by part, pin name or area.
pub fn net(d: &Design, name: &str, pads: &Select) -> Option<Value> {
    let v = d.nets.get(name)?;
    let pins = schematic_pins(d);
    // Pads carry the board's reference, which edits use, even if the schematic's differs.
    let mut found: Vec<(&str, &str, Option<&Pad>, Option<&NetNode>)> = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for part in d.parts.values() {
        for p in part
            .board
            .iter()
            .flat_map(|f| &f.pads)
            .filter(|p| has_copper(p))
        {
            let node = part
                .schematic
                .as_ref()
                .and_then(|_| pins.get(&(part.reference.as_str(), p.number.as_str())));
            // Pads the schematic puts on this net count too, whatever the board calls it.
            if p.net == name || node.is_some_and(|(n, _)| n.name == name) {
                let reference = part.board.as_ref().map_or("", |f| f.reference.as_str());
                found.push((reference, &p.number, Some(p), node.map(|x| x.1)));
                seen.insert((&part.reference, &p.number));
            }
        }
    }
    for x in v.schematic.iter().flat_map(|n| &n.nodes) {
        if !seen.contains(&(x.reference.as_str(), x.pin.as_str())) {
            found.push((&x.reference, &x.pin, None, Some(x)));
        }
    }
    found.retain(|(r, _, pad, node)| {
        let (reference, pin) = node.map_or(("", ""), |n| (&n.reference, &n.pin_name));
        pads.matches([*r, reference, pin]) && pads.inside(pad.map(|p| p.at))
    });
    found.sort_by_cached_key(|x| (natural(x.0), natural(x.1)));
    let rows = found
        .into_iter()
        .map(|(r, number, pad, node)| {
            let mut row = vec![
                json!(format!("{r}.{number}")),
                text(node.map_or("", |n| &n.pin_name)),
                text(node.map_or("", |n| &n.pin_type)),
            ];
            row.extend(pad_cells(pad));
            row.push(match pad {
                Some(p) if p.net.is_empty() => json!("none"),
                Some(p) => other_name(&p.net, name),
                None => Value::Null,
            });
            row
        })
        .collect();
    let mut columns = vec!["pad", "name", "type"];
    columns.extend(PAD_COLUMNS);
    columns.push("board_net");
    let mut out = json!({
        "name": v.name,
        "in_schematic": v.schematic.is_some(),
        "tracks": v.track_count,
        "track_length_mm": round(v.track_length_mm),
        "vias": v.via_count,
        "zone_layers": v.zone_layers,
        "pads": table(&columns, rows, pads.limit),
    });
    if let Some(n) = &v.schematic {
        if !n.labels.is_empty() {
            out["labels"] = json!(n.labels);
        }
        flag(&mut out, "no_connect", n.no_connect);
    }
    Some(out)
}

pub fn list_components(d: &Design, select: &Select) -> Value {
    let rows = sorted_parts(d)
        .into_iter()
        .filter_map(|p| {
            let (s, b) = (p.schematic.as_ref(), p.board.as_ref());
            let value = s.map(|c| &c.value).or(b.map(|f| &f.value))?;
            let footprint = b.map(|f| &f.footprint).or(s.map(|c| &c.footprint))?;
            // The schematic's footprint can differ from the one on the board; match either.
            let wanted = s.map_or("", |c| c.footprint.as_str());
            let shown = select.matches([p.reference.as_str(), value, footprint, wanted])
                && select.inside(b.map(|f| (f.x, f.y)));
            shown.then(|| {
                vec![
                    json!(p.reference),
                    text(value),
                    text(footprint),
                    json!(s.map(|c| &c.sheet)),
                    json!(b.map(|f| &f.layer)),
                    json!(b.map(|f| num(f.x))),
                    json!(b.map(|f| num(f.y))),
                    json!(b.map(|f| num(f.rotation))),
                ]
            })
        })
        .collect();
    let columns = [
        "reference",
        "value",
        "footprint",
        "sheet",
        "layer",
        "x_mm",
        "y_mm",
        "rotation_deg",
    ];
    table(&columns, rows, select.limit)
}

/// The nets. `unrouted` keeps those with at least two pads and no copper yet.
pub fn list_nets(d: &Design, select: &Select, unrouted: bool) -> Value {
    let in_area: Option<HashSet<&str>> = select.area.map(|_| {
        let pads = d.board.footprints.iter().flat_map(|f| &f.pads);
        pads.filter(|p| select.inside([p.at]))
            .map(|p| p.net.as_str())
            .collect()
    });
    let mut unconnected = 0;
    let rows = d
        .nets
        .values()
        .filter(|v| select.matches([v.name.as_str()]))
        .filter(|v| in_area.as_ref().is_none_or(|a| a.contains(v.name.as_str())))
        .filter(|v| {
            let copper = v.track_count + v.via_count + v.zone_layers.len();
            !unrouted || (v.board_pads.len() > 1 && copper == 0)
        })
        .filter(|v| {
            // KiCad gives every unused pin a net of its own; leave those out unless asked for.
            let hide = v.name.starts_with("unconnected-(") && !select.text.contains("unconnected");
            unconnected += usize::from(hide);
            !hide
        })
        .map(|v| {
            vec![
                json!(v.name),
                json!(v
                    .schematic
                    .as_ref()
                    .map_or(v.board_pads.len(), |n| n.nodes.len())),
                json!(v.track_count),
                json!(v.via_count),
                json!(!v.zone_layers.is_empty()),
            ]
        })
        .collect();
    let mut out = table(
        &["net", "pins", "tracks", "vias", "zone"],
        rows,
        select.limit,
    );
    if unconnected > 0 {
        out["unconnected_pins_left_out"] = json!(unconnected);
    }
    out
}

/// Findings that KiCad's Update PCB from Schematic can put right.
const UPDATE_FIXES: [&str; 7] = [
    "footprint_mismatch",
    "missing_on_board",
    "net_mismatch",
    "net_renamed",
    "nets_joined_on_board",
    "reference_mismatch",
    "value_mismatch",
];

/// References for a sentence, cut when there are many.
pub(crate) fn names<S: AsRef<str>>(list: &[S]) -> String {
    const SHOWN: usize = 15;
    let shown: Vec<&str> = list.iter().take(SHOWN).map(AsRef::as_ref).collect();
    match list.len().saturating_sub(SHOWN) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// What the board lacks from the schematic, and what the user should know before updating it.
/// `up_to_date` is null when not everything could be read. Parts that are only on the board are
/// listed apart, because KiCad keeps them by default. `hold` is why the dialog should not be opened
/// yet. None when no schematic was read.
pub fn board_updates(l: &Loaded, saved_in_kicad: bool, limit: usize) -> Option<Value> {
    let d = &l.design;
    let netlist = d.netlist.as_ref()?;
    let of = |kind: &'static str| d.findings.iter().filter(move |f| f.kind == kind);
    let has = |kind: &'static str| of(kind).next().is_some();
    let live = l.board_source == BoardSource::Live;
    let complete = live && !netlist.incomplete;
    // KiCad 10 and older only give the saved schematic, but update from the editor's copy.
    let editor_open = l.schematic_source != SourceKind::Live
        && l.schematic_file.as_deref().is_some_and(schfile::is_open);

    let mut rows: Vec<Vec<Value>> = d
        .findings
        .iter()
        .filter(|f| UPDATE_FIXES.contains(&f.kind))
        .map(|f| vec![json!(f.message), json!(f.kind)])
        .collect();
    let (mut unlinked, mut locked, mut extras) = (Vec::new(), Vec::new(), Vec::new());
    let mut renumbered = Vec::new();
    let (mut cannot_add, mut unassigned) = (Vec::new(), Vec::new());
    for p in d.parts.values() {
        if let (Some(c), true) = (&p.schematic, !p.extra) {
            if c.on_board && c.footprint.is_empty() {
                let list = if p.board.is_some() {
                    &mut unassigned
                } else {
                    &mut cannot_add
                };
                list.push(c.reference.as_str());
            }
        }
        match (&p.schematic, &p.board) {
            (_, Some(f)) if p.extra => {
                extras.push(vec![json!(f.reference), json!(f.value)]);
                if f.locked {
                    locked.push(f.reference.as_str());
                }
            }
            (Some(c), Some(f)) => {
                if c.on_board && !linked(c, f) {
                    unlinked.push(c.reference.as_str());
                }
                if c.reference != f.reference {
                    renumbered.push(format!("{} (now {})", f.reference, c.reference));
                }
                if f.locked && footprint_differs(c, f) {
                    locked.push(c.reference.as_str());
                }
            }
            _ => {}
        }
    }
    if !unlinked.is_empty() {
        rows.push(vec![
            json!(format!(
                "Not linked to their symbols, only the reference matches: {}.",
                names(&unlinked)
            )),
            json!("not_linked"),
        ]);
    }

    let mut notes: Vec<String> = Vec::new();
    if !cannot_add.is_empty() {
        notes.push(format!(
            "KiCad cannot add these, because they have no footprint assigned in the schematic: {}. Assign one there first.",
            names(&cannot_add)
        ));
    }
    if !unassigned.is_empty() {
        notes.push(format!(
            "On the board, but without a footprint assigned in the schematic: {}.",
            names(&unassigned)
        ));
    }
    if has("second_footprint") {
        notes.push("Some symbols have more than one footprint on the board, see design_findings. KiCad keeps them all.".into());
    }
    if !unlinked.is_empty() && !renumbered.is_empty() {
        notes.push(format!(
            "Do not tick KiCad's re-link option yet: it pairs every part by reference, and these were renumbered in the schematic: {}. Without it KiCad adds a second copy of the parts that are not linked. To avoid both, the user can first give the renumbered parts their new references on the board, then tick it.",
            names(&renumbered)
        ));
    } else if !unlinked.is_empty() {
        notes.push("Tick \"Re-link footprints to schematic symbols based on their reference designators\", or KiCad adds a second copy of the parts that are not linked.".into());
    }
    if !extras.is_empty() {
        notes.push(if netlist.incomplete {
            "Part of the schematic could not be read, so parts listed as not in the schematic may be in it. Do not delete them on this list alone.".into()
        } else {
            "KiCad keeps the parts in not_in_schematic, such as mounting holes. If the user wants them removed, open the dialog with even_if_same=true and have them tick \"Delete footprints with no symbols\", which removes all of them.".to_string()
        });
    }
    if has("footprint_mismatch") {
        notes.push("Footprints are only swapped if \"Replace footprints with those specified by symbols\" is ticked.".into());
    }
    if !locked.is_empty() {
        notes.push(format!(
            "Locked on the board, so KiCad will not swap or remove them unless \"Override locks\" is ticked: {}.",
            names(&locked)
        ));
    }
    if has("missing_on_board") {
        notes.push("New parts hang on the cursor when the dialog closes. Click beside the board to drop them, then place them.".into());
    }
    if editor_open {
        notes.push("The Schematic Editor is open. This compares the saved schematic, so unsaved changes there are not in the list, while KiCad updates from the editor's copy.".into());
    }

    let hold = if !live {
        Some("KiCad did not send the live board, so this was not compared with what is open. Call this again. If it stays, ask the user to run Tools > Update PCB from Schematic (F8) themselves.")
    } else if netlist.incomplete {
        Some("Part of the schematic could not be read, see problems. Updating now could change or remove the wrong parts. Fix that first.")
    } else if editor_open && !saved_in_kicad {
        Some("KiCad would update from the copy in its open Schematic Editor, which may differ from the saved file. Ask the user to save there or, if edit_schematic changed the file since it was opened, to use File > Revert instead (saving would overwrite that edit). Then call this again with saved_in_kicad=true.")
    } else {
        None
    };
    let problems = l
        .problems
        .iter()
        .chain(&netlist.issues)
        .map(|p| vec![json!(p)])
        .collect();
    // With parts of the schematic missing, a difference may only come from what was not read.
    let up_to_date = if !complete {
        None
    } else if !rows.is_empty() || !cannot_add.is_empty() {
        Some(false)
    } else {
        Some(true)
    };
    Some(json!({
        "up_to_date": up_to_date,
        "changes": table(&["message", "kind"], rows, limit),
        "not_in_schematic": table(&["reference", "value"], extras, limit),
        "notes": notes,
        "problems": table(&["problem"], problems, limit),
        "board_source": l.board_source.as_str(),
        "hold": hold,
    }))
}

pub fn findings(d: &Design, severity: Option<&str>, select: &Select) -> Value {
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let rows = d
        .findings
        .iter()
        .filter(|f| severity.is_none_or(|s| s == f.severity.as_str()))
        .filter(|f| select.matches([f.kind, f.message.as_str()]))
        .map(|f| {
            *kinds.entry(f.kind).or_default() += 1;
            vec![json!(f.message), json!(f.severity.as_str()), json!(f.kind)]
        })
        .collect();
    let mut out = table(&["message", "severity", "kind"], rows, select.limit);
    out["by_kind"] = json!(kinds);
    out
}
