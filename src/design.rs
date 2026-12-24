//! Merges the schematic and the board into one design model and checks
//! that they agree.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::board::{Board, Footprint};
use crate::netlist::{Component, Net, Netlist};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub severity: Severity,
    pub kind: &'static str,
    pub message: String,
}

/// One part, as the schematic and the board each see it.
#[derive(Debug, Clone)]
pub struct Part {
    pub reference: String,
    pub schematic: Option<Component>,
    pub board: Option<Footprint>,
    /// On the board without a symbol that belongs there, and not marked as board only.
    pub extra: bool,
}

#[derive(Debug, Clone)]
pub struct NetView {
    pub name: String,
    pub schematic: Option<Net>,
    /// Pads on the board that carry this net, as (reference, pad).
    pub board_pads: Vec<(String, String)>,
    pub track_count: usize,
    pub track_length_mm: f64,
    pub via_count: usize,
    pub zone_layers: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Design {
    pub netlist: Option<Netlist>,
    pub board: Board,
    pub parts: BTreeMap<String, Part>,
    pub nets: BTreeMap<String, NetView>,
    pub findings: Vec<Finding>,
}

fn auto_named(net: &str) -> bool {
    net.starts_with("Net-(") || net.starts_with("unconnected-(")
}

fn footprint_name(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(_, name)| name)
}

/// True when KiCad sees another footprint on the board than the schematic asks for. Like KiCad,
/// a schematic name without a library matches that footprint from any library.
pub fn footprint_differs(c: &Component, f: &Footprint) -> bool {
    if c.footprint.contains(':') {
        f.footprint != c.footprint
    } else {
        !c.footprint.is_empty() && footprint_name(&f.footprint) != c.footprint
    }
}

/// True when the footprint is linked to one of the symbol's units, which is how KiCad pairs them.
pub fn linked(c: &Component, f: &Footprint) -> bool {
    c.paths().any(|p| p == f.path)
}

/// The footprint of each component, by index. Links go first, for every symbol. A reference only
/// counts for footprints that are linked to no symbol: after renumbering, the footprint that still
/// shows a symbol's reference can be another symbol's part.
fn pair(components: &[Component], footprints: &[Footprint]) -> Vec<Option<usize>> {
    let mut owner: HashMap<&str, usize> = HashMap::new();
    for (i, c) in components.iter().enumerate() {
        for p in c.paths() {
            owner.entry(p).or_insert(i);
        }
    }
    let mut hits: Vec<Option<usize>> = vec![None; components.len()];
    let mut by_ref: HashMap<&str, usize> = HashMap::new();
    for (i, f) in footprints.iter().enumerate() {
        let Some(&o) = owner.get(f.path.as_str()) else {
            by_ref.entry(f.reference.as_str()).or_insert(i);
            continue;
        };
        // KiCad places a footprint for each design variant, all with one link. Compare the one
        // the symbol itself asks for.
        let c = &components[o];
        if hits[o]
            .is_none_or(|old| footprint_differs(c, &footprints[old]) && !footprint_differs(c, f))
        {
            hits[o] = Some(i);
        }
    }
    for (hit, c) in hits.iter_mut().zip(components) {
        if hit.is_none() {
            *hit = by_ref.remove(c.reference.as_str());
        }
    }
    hits
}

pub fn natural(reference: &str) -> (String, u64, String) {
    let k = crate::netlist::natural_key(reference, "");
    (k.0, k.1, k.2)
}

pub fn build(netlist: Option<Netlist>, board: Board) -> Design {
    let mut findings = Vec::new();
    let mut parts: BTreeMap<String, Part> = BTreeMap::new();

    let mut used = vec![false; board.footprints.len()];
    let mut linked_paths: HashSet<&str> = HashSet::new();
    if let Some(nl) = &netlist {
        linked_paths = nl.components.iter().flat_map(Component::paths).collect();
        let hits = pair(&nl.components, &board.footprints);
        for (c, hit) in nl.components.iter().zip(hits) {
            if let Some(i) = hit {
                used[i] = true;
            }
            let fp = hit.map(|i| board.footprints[i].clone());
            let excluded = !c.on_board && fp.as_ref().is_some_and(|f| !f.board_only);
            match &fp {
                // KiCad skips such symbols, so it changes nothing here and sees an unused footprint.
                Some(f) if !c.on_board => {
                    if excluded {
                        findings.push(Finding {
                            severity: Severity::Warning,
                            kind: "extra_on_board",
                            message: format!(
                                "{} ({}) is on the board, but its symbol is excluded from the board.",
                                f.reference, f.value
                            ),
                        });
                    }
                }
                None if c.on_board && c.footprint.is_empty() => findings.push(Finding {
                    severity: Severity::Error,
                    kind: "cannot_add",
                    message: format!(
                        "{} ({}) is not on the board and has no footprint assigned in the schematic, so KiCad cannot add it.",
                        c.reference, c.value
                    ),
                }),
                None if c.on_board => findings.push(Finding {
                    severity: Severity::Error,
                    kind: "missing_on_board",
                    message: format!(
                        "{} ({}) is in the schematic but not on the board.",
                        c.reference, c.value
                    ),
                }),
                Some(f) => {
                    if f.reference != c.reference {
                        findings.push(Finding {
                            severity: Severity::Warning,
                            kind: "reference_mismatch",
                            message: format!(
                                "Schematic {} is {} on the board. Update the PCB from the schematic.",
                                c.reference, f.reference
                            ),
                        });
                    }
                    if f.value != c.value {
                        findings.push(Finding {
                            severity: Severity::Warning,
                            kind: "value_mismatch",
                            message: format!(
                                "{} is {} in the schematic but {} on the board.",
                                c.reference, c.value, f.value
                            ),
                        });
                    }
                    if footprint_differs(c, f) {
                        // Same footprint from a library with another nickname
                        // (common after a project is moved) is only a note.
                        let same_name =
                            footprint_name(&f.footprint) == footprint_name(&c.footprint);
                        findings.push(Finding {
                            severity: if same_name {
                                Severity::Info
                            } else {
                                Severity::Warning
                            },
                            kind: "footprint_mismatch",
                            message: format!(
                                "{} uses footprint {} in the schematic but {} on the board.",
                                c.reference, c.footprint, f.footprint
                            ),
                        });
                    }
                }
                None => {}
            }
            if c.footprint.is_empty() && c.on_board && fp.is_some() {
                findings.push(Finding {
                    severity: Severity::Warning,
                    kind: "no_footprint",
                    message: format!(
                        "{} has no footprint assigned in the schematic.",
                        c.reference
                    ),
                });
            }
            parts.insert(
                c.reference.clone(),
                Part {
                    reference: c.reference.clone(),
                    schematic: Some(c.clone()),
                    board: fp,
                    extra: excluded,
                },
            );
        }
    }
    for (i, f) in board.footprints.iter().enumerate() {
        if used[i] {
            continue;
        }
        let extra = netlist.is_some()
            && !f.board_only
            && !f.reference.is_empty()
            && !linked_paths.contains(f.path.as_str());
        if extra {
            findings.push(Finding {
                severity: Severity::Warning,
                kind: "extra_on_board",
                message: format!(
                    "{} ({}) is on the board but not in the schematic.",
                    f.reference, f.value
                ),
            });
        }
        if linked_paths.contains(f.path.as_str()) {
            findings.push(Finding {
                severity: Severity::Info,
                kind: "second_footprint",
                message: format!(
                    "{} has a further footprint {} linked to the same symbol. That is right for a design variant, otherwise one is left over.",
                    f.reference, f.footprint
                ),
            });
        }
        let key = if parts.contains_key(&f.reference) {
            format!("{}#{i}", f.reference)
        } else {
            f.reference.clone()
        };
        parts.insert(
            key,
            Part {
                reference: f.reference.clone(),
                schematic: None,
                board: Some(f.clone()),
                extra,
            },
        );
    }

    // Pad lookup by schematic reference, so renamed parts still line up.
    let mut pad_net: HashMap<(String, String), String> = HashMap::new();
    let mut nets: BTreeMap<String, NetView> = BTreeMap::new();
    // Per board net, its pads by schematic reference. Leaves out footprints without a symbol.
    let mut symbol_pads: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    let view = |name: &str| NetView {
        name: name.to_string(),
        schematic: None,
        board_pads: Vec::new(),
        track_count: 0,
        track_length_mm: 0.0,
        via_count: 0,
        zone_layers: Vec::new(),
    };
    for p in parts.values() {
        if let Some(f) = &p.board {
            for pad in &f.pads {
                if p.schematic.is_some() {
                    pad_net.insert((p.reference.clone(), pad.number.clone()), pad.net.clone());
                    symbol_pads
                        .entry(&pad.net)
                        .or_default()
                        .push((&p.reference, &pad.number));
                }
                if !pad.net.is_empty() {
                    nets.entry(pad.net.clone())
                        .or_insert_with(|| view(&pad.net))
                        .board_pads
                        .push((f.reference.clone(), pad.number.clone()));
                }
            }
        }
    }
    for (name, c) in &board.copper {
        let v = nets.entry(name.clone()).or_insert_with(|| view(name));
        v.track_count = c.track_count;
        v.track_length_mm = c.track_length_mm;
        v.via_count = c.via_count;
        v.zone_layers = c.zone_layers.clone();
        v.zone_layers.sort();
        v.zone_layers.dedup();
    }

    if let Some(nl) = &netlist {
        let mut renamed = Vec::new();
        for net in &nl.nets {
            let mut on_board: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for n in &net.nodes {
                let Some(part) = parts.get(&n.reference) else {
                    continue;
                };
                if part.board.is_none() {
                    continue;
                }
                match pad_net.get(&(n.reference.clone(), n.pin.clone())) {
                    Some(b) => on_board
                        .entry(b.as_str())
                        .or_default()
                        .push(format!("{}.{}", n.reference, n.pin)),
                    None => findings.push(Finding {
                        severity: Severity::Warning,
                        kind: "missing_pad",
                        message: format!(
                            "Pin {}.{} has no matching pad on the board footprint.",
                            n.reference, n.pin
                        ),
                    }),
                }
            }
            let connected = on_board.keys().filter(|k| !k.is_empty()).count();
            // KiCad gives each pad of an unconnected stack its own net on the board.
            let stack = on_board.keys().all(|k| k.starts_with("unconnected-("));
            if net.nodes.len() > 1 && !stack && (connected > 1 || on_board.contains_key("")) {
                let detail: Vec<String> = on_board
                    .iter()
                    .map(|(b, pads)| {
                        format!(
                            "{} on {}",
                            pads.join(", "),
                            if b.is_empty() { "no net" } else { b }
                        )
                    })
                    .collect();
                findings.push(Finding {
                    severity: Severity::Error,
                    kind: "net_mismatch",
                    message: format!(
                        "Net {} is split on the board: {}.",
                        net.name,
                        detail.join("; ")
                    ),
                });
            } else if connected == 1 {
                let b = *on_board.keys().next().unwrap();
                if b != net.name && !(auto_named(b) && auto_named(&net.name)) {
                    renamed.push(format!("{} is {} on the board", net.name, b));
                }
            }
            nets.entry(net.name.clone())
                .or_insert_with(|| view(&net.name))
                .schematic = Some(net.clone());
        }
        // The other direction: one board net must not join several schematic nets.
        let mut pin_net: HashMap<(&str, &str), &str> = HashMap::new();
        for net in &nl.nets {
            for n in &net.nodes {
                pin_net.insert((n.reference.as_str(), n.pin.as_str()), net.name.as_str());
            }
        }
        for board_net in nets.keys() {
            let Some(pads) = symbol_pads.get(board_net.as_str()) else {
                continue;
            };
            let mut sch: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for &(r, pad) in pads {
                let name = pin_net.get(&(r, pad)).copied().unwrap_or("");
                sch.entry(name).or_default().push(format!("{r}.{pad}"));
            }
            let joined = sch.keys().filter(|k| !k.is_empty()).count();
            if joined > 1 {
                let detail: Vec<String> = sch
                    .iter()
                    .filter(|(k, _)| !k.is_empty())
                    .map(|(k, pads)| format!("{} from {k}", pads.join(", ")))
                    .collect();
                findings.push(Finding {
                    severity: Severity::Error,
                    kind: "nets_joined_on_board",
                    message: format!(
                        "Board net {board_net} joins nets that are separate in the schematic: {}.",
                        detail.join("; ")
                    ),
                });
            }
        }
        if !renamed.is_empty() {
            findings.push(Finding {
                severity: Severity::Info,
                kind: "net_renamed",
                message: format!(
                    "{} nets have other names on the board, usually because the PCB was not updated from the schematic: {}.",
                    renamed.len(),
                    renamed.join("; ")
                ),
            });
        }
        for issue in &nl.issues {
            findings.push(Finding {
                severity: Severity::Info,
                kind: "schematic",
                message: issue.clone(),
            });
        }
    } else {
        findings.push(Finding {
            severity: Severity::Info,
            kind: "no_schematic",
            message: "No schematic was read, so the board was not checked against it.".into(),
        });
    }

    findings.sort();
    Design {
        netlist,
        board,
        parts,
        nets,
        findings,
    }
}
