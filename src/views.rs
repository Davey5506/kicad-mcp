//! The JSON views of a design that the MCP tools return.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::board::Footprint;
use crate::design::{natural, Design, Finding, Part, Severity};
use crate::project::Loaded;

fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn finding(f: &Finding) -> Value {
    json!({ "severity": f.severity.as_str(), "kind": f.kind, "message": f.message })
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
        .take(25)
        .map(finding)
        .collect();
    let notes: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Info)
        .take(10)
        .map(finding)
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

fn footprint_json(f: &Footprint) -> Value {
    json!({
        "reference": f.reference,
        "footprint": f.footprint,
        "value": f.value,
        "layer": f.layer,
        "x_mm": f.x, "y_mm": f.y, "rotation_deg": f.rotation,
        "locked": f.locked, "smd": f.smd, "dnp": f.dnp,
        "pads": f.pads.iter().map(|p| json!({ "pad": p.number, "net": p.net })).collect::<Vec<_>>(),
    })
}

pub fn component(d: &Design, reference: &str) -> Option<Value> {
    let part = d.parts.get(reference).or_else(|| {
        d.parts
            .values()
            .find(|p| p.reference.eq_ignore_ascii_case(reference))
    })?;
    let pins: Vec<Value> = d
        .netlist
        .iter()
        .flat_map(|n| n.nets.iter())
        .flat_map(|net| {
            net.nodes
                .iter()
                .filter(|x| x.reference == part.reference)
                .map(move |x| json!({ "pin": x.pin, "name": x.pin_name, "type": x.pin_type, "net": net.name }))
        })
        .collect();
    let needle = format!("{} ", part.reference);
    let findings: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| {
            f.message.starts_with(&needle) || f.message.contains(&format!("{}.", part.reference))
        })
        .map(finding)
        .collect();
    Some(json!({
        "reference": part.reference,
        "schematic": part.schematic.as_ref().map(|c| json!({
            "value": c.value, "footprint": c.footprint, "lib_id": c.lib_id, "sheet": c.sheet,
            "fields": c.fields.iter().cloned().collect::<BTreeMap<_, _>>(),
            "dnp": c.dnp, "in_bom": c.in_bom, "on_board": c.on_board,
        })),
        "board": part.board.as_ref().map(footprint_json),
        "pins": pins,
        "findings": findings,
    }))
}

pub fn net(d: &Design, name: &str) -> Option<Value> {
    let v = d.nets.get(name)?;
    Some(json!({
        "name": v.name,
        "schematic": v.schematic.as_ref().map(|n| json!({
            "pins": n.nodes.iter().map(|x| json!({ "ref": x.reference, "pin": x.pin, "name": x.pin_name, "type": x.pin_type })).collect::<Vec<_>>(),
            "labels": n.labels,
            "no_connect": n.no_connect,
        })),
        "board": {
            "pads": v.board_pads.iter().map(|(r, p)| format!("{r}.{p}")).collect::<Vec<_>>(),
            "tracks": v.track_count,
            "track_length_mm": round(v.track_length_mm),
            "vias": v.via_count,
            "zone_layers": v.zone_layers,
        },
    }))
}

fn matches(filter: &str, fields: &[&str]) -> bool {
    let f = filter.to_ascii_lowercase();
    f.is_empty() || fields.iter().any(|s| s.to_ascii_lowercase().contains(&f))
}

pub fn list_components(d: &Design, filter: &str, limit: usize) -> Value {
    let rows: Vec<Value> = sorted_parts(d)
        .into_iter()
        .filter(|p| {
            let (v, fp) = match (&p.schematic, &p.board) {
                (Some(c), _) => (c.value.as_str(), c.footprint.as_str()),
                (None, Some(f)) => (f.value.as_str(), f.footprint.as_str()),
                _ => ("", ""),
            };
            matches(filter, &[&p.reference, v, fp])
        })
        .map(|p| {
            json!({
                "reference": p.reference,
                "value": p.schematic.as_ref().map(|c| c.value.as_str()).or(p.board.as_ref().map(|f| f.value.as_str())),
                "footprint": p.board.as_ref().map(|f| f.footprint.as_str()).or(p.schematic.as_ref().map(|c| c.footprint.as_str())),
                "sheet": p.schematic.as_ref().map(|c| c.sheet.as_str()),
                "on_board": p.board.is_some(),
                "layer": p.board.as_ref().map(|f| f.layer.as_str()),
                "x_mm": p.board.as_ref().map(|f| f.x),
                "y_mm": p.board.as_ref().map(|f| f.y),
                "rotation_deg": p.board.as_ref().map(|f| f.rotation),
            })
        })
        .collect();
    let total = rows.len();
    json!({ "total": total, "shown": total.min(limit), "components": rows.into_iter().take(limit).collect::<Vec<_>>() })
}

pub fn list_nets(d: &Design, filter: &str, limit: usize) -> Value {
    let rows: Vec<Value> = d
        .nets
        .values()
        .filter(|v| matches(filter, &[&v.name]))
        .map(|v| {
            json!({
                "name": v.name,
                "pins": v.schematic.as_ref().map_or(v.board_pads.len(), |n| n.nodes.len()),
                "tracks": v.track_count,
                "vias": v.via_count,
                "zones": !v.zone_layers.is_empty(),
            })
        })
        .collect();
    let total = rows.len();
    json!({ "total": total, "shown": total.min(limit), "nets": rows.into_iter().take(limit).collect::<Vec<_>>() })
}

pub fn findings(d: &Design, severity: Option<&str>) -> Value {
    let rows: Vec<Value> = d
        .findings
        .iter()
        .filter(|f| severity.is_none_or(|s| s == f.severity.as_str()))
        .map(finding)
        .collect();
    json!({ "total": rows.len(), "findings": rows })
}
