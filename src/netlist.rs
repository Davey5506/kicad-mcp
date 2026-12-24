//! Loads a schematic hierarchy and works out its components and nets.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::bus;
use crate::schematic::{self, LabelKind, Pt, SheetFile};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub reference: String,
    pub value: String,
    pub footprint: String,
    pub lib_id: String,
    /// The footprint path this symbol has on the board, such as `/sheet-uuid/symbol-uuid`.
    pub board_path: String,
    /// The same path for each further unit. KiCad accepts a footprint linked to any of them.
    pub other_paths: Vec<String>,
    /// Human readable sheet path, such as `/` or `/power/`.
    pub sheet: String,
    pub fields: Vec<(String, String)>,
    pub in_bom: bool,
    pub on_board: bool,
    pub dnp: bool,
}

impl Component {
    /// Every link that ties a footprint to this part.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.board_path)
            .chain(&self.other_paths)
            .map(String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NetNode {
    pub reference: String,
    pub pin: String,
    pub pin_name: String,
    pub pin_type: String,
}

#[derive(Debug, Clone)]
pub struct Net {
    pub name: String,
    pub nodes: Vec<NetNode>,
    pub labels: Vec<String>,
    pub no_connect: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Netlist {
    pub root_file: String,
    pub title: String,
    pub file_version: String,
    pub sheet_count: usize,
    pub components: Vec<Component>,
    pub nets: Vec<Net>,
    pub issues: Vec<String>,
    /// A sheet or symbol could not be read, so parts and nets may be missing here.
    pub incomplete: bool,
}

/// One placement of a sheet file in the hierarchy.
struct SheetInstance {
    /// uuid chain, such as `/root/sheet`.
    path: String,
    /// Human readable, such as `/` or `/power/`.
    name: String,
    file: String,
    depth: usize,
    parent: Option<(usize, usize)>, // (instance index, sheet ref index in parent file)
}

pub struct Project {
    files: HashMap<String, SheetFile>,
    instances: Vec<SheetInstance>,
    root_file: String,
    issues: Vec<String>,
    incomplete: bool,
}

impl Project {
    pub fn root_file(&self) -> &str {
        &self.root_file
    }

    /// Every placement of every sheet: (file, uuid path, readable path), root first.
    pub fn sheets(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.instances
            .iter()
            .map(|i| (i.file.as_str(), i.path.as_str(), i.name.as_str()))
    }

    pub fn files(&self) -> impl Iterator<Item = (&String, &SheetFile)> {
        self.files.iter()
    }
}

/// Reads the root schematic and every sheet below it.
pub fn load(root: &Path) -> Result<Project, String> {
    load_with(root, &crate::source::Files)
}

/// Walks the sheet hierarchy from `root`, getting each sheet's text from `source`.
pub fn load_with(root: &Path, source: &dyn crate::source::SheetSource) -> Result<Project, String> {
    let dir = root.parent().map(Path::to_path_buf).unwrap_or_default();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} is not a file", root.display()))?;
    let read = |name: &str| -> Result<SheetFile, String> {
        let text = source.read(&dir, name)?;
        schematic::parse_sheet(&text).map_err(|e| format!("{}: {e}", dir.join(name).display()))
    };
    let mut files = HashMap::new();
    files.insert(root_name.clone(), read(&root_name)?);
    let mut issues = Vec::new();
    let mut incomplete = false;
    let root_uuid = files[&root_name].uuid.clone();
    let mut instances = vec![SheetInstance {
        path: format!("/{root_uuid}"),
        name: "/".into(),
        file: root_name.clone(),
        depth: 0,
        parent: None,
    }];
    let mut i = 0;
    while i < instances.len() {
        let file = instances[i].file.clone();
        let sheets = files[&file].sheets.clone();
        for (k, s) in sheets.iter().enumerate() {
            if instances[i].path.split('/').any(|u| u == s.uuid) || instances.len() > 10_000 {
                issues.push(format!(
                    "Sheet {} is part of a loop and was skipped.",
                    s.name
                ));
                continue;
            }
            if !files.contains_key(&s.file) {
                match read(&s.file) {
                    Ok(f) => {
                        files.insert(s.file.clone(), f);
                    }
                    Err(e) => {
                        incomplete = true;
                        issues.push(e);
                        continue;
                    }
                }
            }
            let parent = &instances[i];
            instances.push(SheetInstance {
                path: format!("{}/{}", parent.path, s.uuid),
                name: format!("{}{}/", parent.name, s.name),
                file: s.file.clone(),
                depth: parent.depth + 1,
                parent: Some((i, k)),
            });
        }
        i += 1;
    }
    Ok(Project {
        files,
        instances,
        root_file: root_name,
        issues,
        incomplete,
    })
}

/// The bus wires of one sheet, grouped into connected buses.
struct BusGroups {
    dsu: std::cell::RefCell<Dsu>,
    wires: Vec<(Pt, Pt)>,
    /// Endpoints, for sheet pins and labels that are not on a wire.
    ends: HashMap<Pt, usize>,
}

impl BusGroups {
    fn new(file: &SheetFile) -> Self {
        let mut dsu = Dsu::new();
        let mut ends: HashMap<Pt, usize> = HashMap::new();
        for &(a, b) in &file.buses {
            let w = dsu.add();
            for p in [a, b] {
                let e = *ends.entry(p).or_insert_with(|| dsu.add());
                dsu.union(e, w);
            }
        }
        // A bus end that lands on another bus joins it.
        let wires = file.buses.clone();
        for (&p, &e) in &ends {
            for (w, &seg) in wires.iter().enumerate() {
                if on_segment(p, seg) {
                    let ws = ends[&seg.0];
                    let _ = w;
                    dsu.union(e, ws);
                }
            }
        }
        Self {
            dsu: std::cell::RefCell::new(dsu),
            wires,
            ends,
        }
    }

    fn is_bus_at(&self, p: Pt) -> bool {
        self.wires.iter().any(|&w| on_segment(p, w))
    }

    /// The bus group at `p`, or a new group of its own when no bus is there.
    fn group_at(&self, p: Pt, anywhere: bool) -> usize {
        let mut dsu = self.dsu.borrow_mut();
        if let Some(&e) = self.ends.get(&p) {
            return dsu.find(e);
        }
        if anywhere {
            if let Some(seg) = self.wires.iter().find(|&&seg| on_segment(p, seg)) {
                let e = self.ends[&seg.0];
                return dsu.find(e);
            }
        }
        dsu.add()
    }
}

struct Dsu {
    parent: Vec<usize>,
}

impl Dsu {
    fn new() -> Self {
        Self { parent: Vec::new() }
    }
    fn add(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.parent.len() - 1
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.parent[a.max(b)] = a.min(b);
        }
    }
}

/// Lower ranks name a net first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Driver {
    GlobalPower(String),
    GlobalLabel(String),
    LocalPower(String),
    LocalLabel(usize, String),
    HierLabel(usize, String),
    SheetPin(usize, String),
}

impl Driver {
    fn name(&self) -> String {
        match self {
            Driver::GlobalPower(n) | Driver::GlobalLabel(n) | Driver::LocalPower(n) => n.clone(),
            Driver::LocalLabel(_, n) | Driver::SheetPin(_, n) | Driver::HierLabel(_, n) => {
                n.clone()
            }
        }
    }
}

fn on_segment(p: Pt, (a, b): (Pt, Pt)) -> bool {
    let cross =
        (b.0 - a.0) as i128 * (p.1 - a.1) as i128 - (b.1 - a.1) as i128 * (p.0 - a.0) as i128;
    cross == 0
        && p.0 >= a.0.min(b.0)
        && p.0 <= a.0.max(b.0)
        && p.1 >= a.1.min(b.1)
        && p.1 <= a.1.max(b.1)
}

struct PinNode {
    set: usize,
    node: NetNode,
    /// Pins of power symbols name a net but are not part of it.
    power: bool,
    /// KiCad's preference when a pin names a net: (passive, unnamed, name).
    rank: (bool, bool, String),
    unconnected_name: String,
}

pub fn build(project: &Project) -> Netlist {
    let mut dsu = Dsu::new();
    let mut issues = project.issues.clone();
    let mut incomplete = project.incomplete;
    let mut pins: Vec<PinNode> = Vec::new();
    let mut drivers: Vec<(usize, Driver)> = Vec::new();
    let mut labels_of: Vec<(usize, String)> = Vec::new();
    let mut no_connects: Vec<usize> = Vec::new();
    let mut global_names: HashMap<String, usize> = HashMap::new();
    // (instance, label text) -> set, for hierarchical labels
    let mut hier: HashMap<(usize, String), usize> = HashMap::new();
    // (instance, sheet ref index, pin name) -> set, for sheet pins
    let mut sheet_pins: Vec<(usize, usize, String, usize)> = Vec::new();
    let mut components: BTreeMap<String, Component> = BTreeMap::new();
    let mut units: HashMap<String, Vec<u32>> = HashMap::new();
    // (instance, name) -> set, for local labels and local bus members
    let mut local_names: HashMap<(usize, String), usize> = HashMap::new();
    // (instance, bus group, member key) -> set
    let mut bus_keys: HashMap<(usize, usize, String), usize> = HashMap::new();
    // (instance, sheet ref index, pin text) -> bus group in the parent
    let mut bus_sheet_pins: Vec<(usize, usize, String, usize)> = Vec::new();
    // (child instance, hier label text) -> bus group in the child
    let mut bus_hier: HashMap<(usize, String), usize> = HashMap::new();
    // (instance, bus group, set of the wire) of every bus entry
    let mut entries: Vec<(usize, usize, usize)> = Vec::new();
    // (instance, bus group) -> member lists of the bus labels on it
    let mut group_labels: HashMap<(usize, usize), Vec<Vec<bus::Member>>> = HashMap::new();

    // Bus aliases apply to the whole project, wherever they are defined.
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    for f in project.files.values() {
        for (k, v) in &f.bus_aliases {
            aliases.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    // (instance, name) of every global label and power pin
    let mut globals_on: Vec<(usize, String, usize)> = Vec::new();
    let mut global = |dsu: &mut Dsu, ii: usize, name: &str, set: usize| {
        let g = *global_names
            .entry(name.to_string())
            .or_insert_with(|| dsu.add());
        dsu.union(g, set);
        globals_on.push((ii, name.to_string(), g));
    };

    for (ii, inst) in project.instances.iter().enumerate() {
        let file = &project.files[&inst.file];
        // Buses: connect bus wires, then find which group each bus item sits on.
        let groups = BusGroups::new(file);
        // Every point that can carry a connection gets a set.
        let mut at_point: HashMap<Pt, usize> = HashMap::new();
        let mut point = |dsu: &mut Dsu, p: Pt| *at_point.entry(p).or_insert_with(|| dsu.add());
        // Wire ends, junctions and labels join a wire anywhere along it.
        // Pins and sheet pins join only at a wire's end, as in KiCad.
        let mut taps: Vec<Pt> = Vec::new();
        let wire_sets: Vec<usize> = file.wires.iter().map(|_| dsu.add()).collect();
        for (w, &(a, b)) in file.wires.iter().enumerate() {
            let pa = point(&mut dsu, a);
            let pb = point(&mut dsu, b);
            dsu.union(pa, wire_sets[w]);
            dsu.union(pb, wire_sets[w]);
            taps.push(a);
            taps.push(b);
        }
        for &j in &file.junctions {
            point(&mut dsu, j);
            taps.push(j);
        }
        for &nc in &file.no_connects {
            let s = point(&mut dsu, nc);
            no_connects.push(s);
        }
        for &(a, b) in &file.bus_entries {
            for (on_bus, on_wire) in [(a, b), (b, a)] {
                if groups.is_bus_at(on_bus) {
                    let g = groups.group_at(on_bus, true);
                    entries.push((ii, g, point(&mut dsu, on_wire)));
                    taps.push(on_wire);
                }
            }
        }
        for label in &file.labels {
            if bus::is_bus(&label.text) {
                let g = groups.group_at(label.at, true);
                let members = bus::members(&label.text, &aliases);
                if label.kind == LabelKind::Hierarchical {
                    bus_hier.insert((ii, label.text.clone()), g);
                } else {
                    group_labels
                        .entry((ii, g))
                        .or_default()
                        .push(members.clone());
                }
                for m in members {
                    let key = *bus_keys
                        .entry((ii, g, m.key.clone()))
                        .or_insert_with(|| dsu.add());
                    let net = match label.kind {
                        LabelKind::Global => {
                            let s = dsu.add();
                            global(&mut dsu, ii, &m.name, s);
                            drivers.push((s, Driver::GlobalLabel(m.name.clone())));
                            s
                        }
                        _ => {
                            let s = *local_names
                                .entry((ii, m.name.clone()))
                                .or_insert_with(|| dsu.add());
                            if label.kind == LabelKind::Local {
                                drivers.push((
                                    s,
                                    Driver::LocalLabel(
                                        inst.depth,
                                        format!("{}{}", inst.name, escape(&m.name)),
                                    ),
                                ));
                            } else {
                                drivers.push((
                                    s,
                                    Driver::HierLabel(
                                        inst.depth,
                                        format!("{}{}", inst.name, escape(&m.name)),
                                    ),
                                ));
                            }
                            s
                        }
                    };
                    dsu.union(key, net);
                }
                continue;
            }
            let s = point(&mut dsu, label.at);
            taps.push(label.at);
            labels_of.push((s, label.text.clone()));
            match label.kind {
                LabelKind::Global => {
                    global(&mut dsu, ii, &label.text, s);
                    drivers.push((s, Driver::GlobalLabel(label.text.clone())));
                }
                LabelKind::Local => {
                    let l = *local_names
                        .entry((ii, label.text.clone()))
                        .or_insert_with(|| dsu.add());
                    dsu.union(l, s);
                    drivers.push((
                        s,
                        Driver::LocalLabel(
                            inst.depth,
                            format!("{}{}", inst.name, escape(&label.text)),
                        ),
                    ));
                }
                LabelKind::Hierarchical => {
                    // A hierarchical label also joins local labels of the same name.
                    let h = *local_names
                        .entry((ii, label.text.clone()))
                        .or_insert_with(|| dsu.add());
                    hier.insert((ii, label.text.clone()), h);
                    dsu.union(h, s);
                    drivers.push((
                        s,
                        Driver::HierLabel(
                            inst.depth,
                            format!("{}{}", inst.name, escape(&label.text)),
                        ),
                    ));
                }
            }
        }
        for (k, sheet) in file.sheets.iter().enumerate() {
            for pin in &sheet.pins {
                if bus::is_bus(&pin.name) {
                    bus_sheet_pins.push((ii, k, pin.name.clone(), groups.group_at(pin.at, true)));
                    continue;
                }
                let s = point(&mut dsu, pin.at);
                sheet_pins.push((ii, k, pin.name.clone(), s));
                drivers.push((
                    s,
                    Driver::SheetPin(inst.depth, format!("{}{}", inst.name, escape(&pin.name))),
                ));
            }
        }
        for sym in &file.symbols {
            let Some(lib) = file.lib_symbols.get(sym.cache_key()) else {
                incomplete = true;
                issues.push(format!(
                    "Symbol {} uses {} which is missing from the sheet's library cache.",
                    sym.reference, sym.lib_id
                ));
                continue;
            };
            let instance = sym.instances.iter().find(|i| i.path == inst.path);
            let reference = instance.map_or(sym.reference.clone(), |i| i.reference.clone());
            let unit = instance.map_or(sym.unit, |i| i.unit);
            for p in lib.pins_for(unit, sym.body_style) {
                let s = point(&mut dsu, sym.transform(p.at));
                // Only power input pins name a net. A PWR_FLAG is a power symbol
                // too, but its pin is a power output and must not join flags together.
                // Power symbols take their net name from their value, so newer
                // libraries leave the pin name empty.
                let global_power =
                    p.kind == "power_in" && (lib.power || (p.hidden && !p.name.is_empty()));
                if global_power && lib.power && lib.power_local {
                    let key = format!("\u{0}power:{}", sym.value);
                    let l = *local_names.entry((ii, key)).or_insert_with(|| dsu.add());
                    dsu.union(l, s);
                    drivers.push((s, Driver::LocalPower(format!("{}{}", inst.name, sym.value))));
                } else if global_power && lib.power {
                    global(&mut dsu, ii, &sym.value, s);
                    drivers.push((s, Driver::GlobalPower(sym.value.clone())));
                } else if global_power {
                    // Hidden power pins join the global net named after the pin.
                    global(&mut dsu, ii, &p.name, s);
                    drivers.push((s, Driver::GlobalPower(p.name.clone())));
                }
                // KiCad shows a pin name in a net name only when it adds something.
                let named = !p.name.is_empty() && p.name != "~" && p.name != p.number;
                let unit_ref = if lib.unit_count > 1 {
                    format!("{reference}{}", unit_letter(unit))
                } else {
                    reference.clone()
                };
                let (net_name, unconnected_name) = if named {
                    (
                        format!("Net-({unit_ref}-{})", p.name),
                        format!("unconnected-({unit_ref}-{}-Pad{})", p.name, p.number),
                    )
                } else {
                    (
                        format!("Net-({unit_ref}-Pad{})", p.number),
                        format!("unconnected-({unit_ref}-Pad{})", p.number),
                    )
                };
                pins.push(PinNode {
                    set: s,
                    node: NetNode {
                        reference: reference.clone(),
                        pin: p.number.clone(),
                        pin_name: p.name.clone(),
                        pin_type: p.kind.clone(),
                    },
                    power: lib.power || reference.starts_with('#'),
                    rank: (p.kind == "passive", !named, net_name),
                    unconnected_name,
                });
            }
            if !lib.power && !reference.starts_with('#') {
                let board_path = format!(
                    "{}/{}",
                    inst.path
                        .splitn(3, '/')
                        .nth(2)
                        .map_or(String::new(), |rest| format!("/{rest}")),
                    sym.uuid
                );
                let seen = units.entry(reference.clone()).or_default();
                if let Some(c) = components.get_mut(&reference) {
                    // The units of one part can come from library symbols with different names.
                    if !seen.contains(&unit) {
                        c.other_paths.push(board_path.clone());
                    } else {
                        incomplete = true;
                        issues.push(format!(
                            "Reference {reference} is used by more than one symbol, so only the first was read."
                        ));
                    }
                }
                seen.push(unit);
                components
                    .entry(reference.clone())
                    .or_insert_with(|| Component {
                        reference: reference.clone(),
                        value: sym.value.clone(),
                        footprint: sym.footprint.clone(),
                        lib_id: sym.lib_id.clone(),
                        board_path,
                        other_paths: Vec::new(),
                        sheet: inst.name.clone(),
                        fields: sym.fields.clone(),
                        in_bom: sym.in_bom,
                        on_board: sym.on_board,
                        dnp: sym.dnp,
                    });
            }
        }
        // Anything lying on a wire joins it. Index wires by line for speed.
        let mut horizontal: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut vertical: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut diagonal: Vec<usize> = Vec::new();
        for (w, &(a, b)) in file.wires.iter().enumerate() {
            if a.1 == b.1 {
                horizontal.entry(a.1).or_default().push(w);
            } else if a.0 == b.0 {
                vertical.entry(a.0).or_default().push(w);
            } else {
                diagonal.push(w);
            }
        }
        taps.sort_unstable();
        taps.dedup();
        for p in taps {
            let s = at_point[&p];
            let candidates = horizontal
                .get(&p.1)
                .into_iter()
                .flatten()
                .chain(vertical.get(&p.0).into_iter().flatten())
                .chain(diagonal.iter());
            for &w in candidates {
                if on_segment(p, file.wires[w]) {
                    dsu.union(s, wire_sets[w]);
                }
            }
        }
    }

    // A global label or power symbol joins the labels of the same name on its sheet.
    for (ii, name, g) in globals_on {
        if let Some(&l) = local_names.get(&(ii, name)) {
            dsu.union(g, l);
        }
    }

    // Sheet pins meet the hierarchical labels of the child sheet.
    for (ci, child) in project.instances.iter().enumerate() {
        let Some((pi, k)) = child.parent else {
            continue;
        };
        for (ii, kk, name, s) in &sheet_pins {
            if *ii == pi && *kk == k {
                match hier.get(&(ci, name.clone())) {
                    Some(&h) => dsu.union(*s, h),
                    None => issues.push(format!(
                        "Sheet pin {name} on {} has no matching hierarchical label.",
                        child.name
                    )),
                }
            }
        }
    }

    // Bus sheet pins meet the bus hierarchical labels of the child sheet, member by member.
    for (ci, child) in project.instances.iter().enumerate() {
        let Some((pi, k)) = child.parent else {
            continue;
        };
        for (ii, kk, name, g) in &bus_sheet_pins {
            if *ii != pi || *kk != k {
                continue;
            }
            let Some(&cg) = bus_hier.get(&(ci, name.clone())) else {
                issues.push(format!(
                    "Bus sheet pin {name} on {} has no matching hierarchical label.",
                    child.name
                ));
                continue;
            };
            let pin_members = bus::members(name, &aliases);
            let parent_keys = parent_bus_keys(&pin_members, group_labels.get(&(pi, *g)));
            for (m, pkey) in pin_members.iter().zip(parent_keys) {
                let parent = *bus_keys.entry((pi, *g, pkey)).or_insert_with(|| dsu.add());
                // Without a label on it, the bus is named by its sheet pins: a wire
                // that leaves it with a member's name is that member.
                if !group_labels.contains_key(&(pi, *g)) {
                    if let Some(&l) = local_names.get(&(pi, m.name.clone())) {
                        let mut taken = entries.iter().filter(|e| (e.0, e.1) == (pi, *g));
                        if taken.any(|e| dsu.find(e.2) == dsu.find(l)) {
                            dsu.union(parent, l);
                        }
                    }
                }
                let inner = *bus_keys
                    .entry((ci, cg, m.key.clone()))
                    .or_insert_with(|| dsu.add());
                dsu.union(parent, inner);
            }
        }
    }

    // Group into nets.
    let mut by_root: BTreeMap<usize, Net> = BTreeMap::new();
    let mut best: HashMap<usize, Driver> = HashMap::new();
    for (s, d) in drivers {
        let r = dsu.find(s);
        match best.get(&r) {
            Some(cur) if *cur <= d => {}
            _ => {
                best.insert(r, d);
            }
        }
    }
    let mut first_pin: HashMap<usize, &PinNode> = HashMap::new();
    for p in &pins {
        let r = dsu.find(p.set);
        let net = by_root.entry(r).or_insert_with(|| Net {
            name: String::new(),
            nodes: Vec::new(),
            labels: Vec::new(),
            no_connect: false,
        });
        if !p.power {
            net.nodes.push(p.node.clone());
            let cur = first_pin.entry(r).or_insert(p);
            if p.rank < cur.rank {
                *cur = p;
            }
        }
    }
    for (s, text) in labels_of {
        if let Some(net) = by_root.get_mut(&dsu.find(s)) {
            if !net.labels.contains(&text) {
                net.labels.push(text);
            }
        }
    }
    for s in no_connects {
        if let Some(net) = by_root.get_mut(&dsu.find(s)) {
            net.no_connect = true;
        }
    }
    let mut nets: Vec<Net> = Vec::new();
    for (r, mut net) in by_root {
        if net.nodes.is_empty() {
            continue;
        }
        net.nodes.sort_by(|a, b| {
            natural_key(&a.reference, &a.pin).cmp(&natural_key(&b.reference, &b.pin))
        });
        // Shared pins of multi-unit parts appear once per unit.
        net.nodes
            .dedup_by(|a, b| a.reference == b.reference && a.pin == b.pin);
        net.name = match best.get(&r) {
            Some(d) => d.name(),
            None => {
                let p = first_pin[&r];
                if net.nodes.len() == 1 {
                    p.unconnected_name.clone()
                } else {
                    p.rank.2.clone()
                }
            }
        };
        nets.push(net);
    }
    nets.sort_by(|a, b| a.name.cmp(&b.name));

    let root = &project.files[&project.root_file];
    Netlist {
        root_file: project.root_file.clone(),
        title: root.title.clone(),
        file_version: root.version.clone(),
        sheet_count: project.instances.len(),
        components: components.into_values().collect(),
        nets,
        issues,
        incomplete,
    }
}

/// Which member of the parent's bus each member of a bus sheet pin meets.
/// Members match by key when a bus label on the same bus has it; otherwise
/// the pin's members map by position onto a label of the bus, as KiCad does
/// when `IO[8..15]` feeds a sheet pin `IO[0..7]`.
fn parent_bus_keys(pin: &[bus::Member], labels: Option<&Vec<Vec<bus::Member>>>) -> Vec<String> {
    let Some(labels) = labels.filter(|l| !l.is_empty()) else {
        return pin.iter().map(|m| m.key.clone()).collect();
    };
    let has_key = |k: &str| labels.iter().any(|l| l.iter().any(|m| m.key == k));
    if pin.iter().any(|m| has_key(&m.key)) {
        return pin.iter().map(|m| m.key.clone()).collect();
    }
    let label = labels
        .iter()
        .find(|l| l.len() == pin.len())
        .unwrap_or(&labels[0]);
    pin.iter()
        .enumerate()
        .map(|(i, m)| {
            label
                .get(i)
                .map_or_else(|| m.key.clone(), |l| l.key.clone())
        })
        .collect()
}

/// Unit 1 is `A`, 26 is `Z`, 27 is `AA`.
fn unit_letter(unit: u32) -> String {
    let mut n = unit.max(1);
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// KiCad writes a `/` inside a sheet-scoped name as `{slash}`.
fn escape(name: &str) -> String {
    name.replace('/', "{slash}")
}

/// Sorts `R2` before `R10` and pin `2` before `10`.
pub fn natural_key(reference: &str, pin: &str) -> (String, u64, String, u64, String) {
    fn split(s: &str) -> (String, u64, String) {
        let prefix: String = s.chars().take_while(|c| !c.is_ascii_digit()).collect();
        let rest = &s[prefix.len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let tail = rest[digits.len()..].to_string();
        (prefix, digits.parse().unwrap_or(0), tail)
    }
    let (a, b, c) = split(reference);
    let (_, d, e) = split(pin);
    (a, b, c, d, e)
}
