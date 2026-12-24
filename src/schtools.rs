//! What the schematic tools do: find the project, plan and save an edit, and
//! describe a sheet. Everything goes in and out as JSON.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::netlist;
use crate::project::{self, Inputs};
use crate::rules::Rules;
use crate::schematic::iu_to_mm;
use crate::symlib::{self, Kind, Libraries, Machine};
use crate::{draw, footlib, schfile};

pub struct Context {
    pub machine: Machine,
    pub inputs: Inputs,
}

const REVERT: &str = "The Schematic Editor still shows the old version. In it, use File > Revert before doing anything else: saving there first would overwrite this edit.";

impl Context {
    fn dir(&self) -> Option<PathBuf> {
        project::project_dir(&self.inputs)
    }

    fn root(&self) -> Result<PathBuf, String> {
        let dir = self
            .dir()
            .ok_or("No project is open in KiCad. Give the project's path.")?;
        project::locate(&self.inputs, "kicad_sch").ok_or_else(|| {
            format!(
                "There is no root schematic in {}. Use create_schematic to start one.",
                dir.display()
            )
        })
    }

    fn libraries(&self) -> Libraries {
        symlib::libraries(&self.machine, self.dir().as_deref())
    }

    fn footprints(&self) -> Libraries {
        symlib::libraries_of(&self.machine, self.dir().as_deref(), Kind::Footprints)
    }

    fn rules(&self) -> Rules {
        project::locate(&self.inputs, "kicad_pro")
            .map(|p| Rules::load(Some(&p)))
            .unwrap_or_default()
    }

    pub fn search_footprints(&self, query: &str, limit: usize) -> Value {
        footlib::search(&self.footprints(), query, limit)
    }

    pub fn footprint(&self, id: &str, limit: usize) -> Result<Value, String> {
        footlib::describe(&self.footprints(), &self.rules(), id, limit)
    }

    /// Copies a footprint into the library named after the project.
    pub fn copy_footprint(&self, request: &Value, dry_run: bool) -> Result<Value, String> {
        let dir = self
            .dir()
            .ok_or("No project is open in KiCad. Give the project's path.")?;
        let name = project::locate(&self.inputs, "kicad_pro")
            .and_then(|p| Some(p.file_stem()?.to_string_lossy().into_owned()))
            .ok_or_else(|| format!("There is no KiCad project in {}.", dir.display()))?;
        footlib::copy(
            &self.footprints(),
            &self.rules(),
            &dir,
            &name,
            request,
            dry_run,
        )
    }

    pub fn search(&self, query: &str, limit: usize) -> Value {
        symlib::search(&self.libraries(), query, limit)
    }

    pub fn symbol(&self, lib_id: &str) -> Result<Value, String> {
        symlib::load(&self.libraries(), lib_id).map(|s| symlib::describe(&s))
    }

    /// Starts a schematic in a new folder under `folder`, or in the open project.
    pub fn create(
        &self,
        name: Option<&str>,
        folder: Option<&str>,
        title: Option<&str>,
        paper: &str,
    ) -> Result<Value, String> {
        let (dir, name) = match (folder, name) {
            (Some(f), Some(n)) => {
                let f = PathBuf::from(f);
                if !f.is_absolute() {
                    return Err(format!("{} is not a full path.", f.display()));
                }
                // Asking for .../amp with the name amp means that folder, not amp/amp.
                let same = f.file_name().is_some_and(|x| x.to_string_lossy() == n);
                (if same { f } else { f.join(n) }, n.to_string())
            }
            (Some(_), None) => return Err("Give the new project a name.".into()),
            (None, _) => {
                let dir = self
                    .dir()
                    .ok_or("Give the folder to make the project in.")?;
                if let Some(p) = project::locate(&self.inputs, "kicad_sch") {
                    return Err(format!(
                        "The open project already has a schematic, {}. Use edit_schematic to change it, or give a folder to start another project.",
                        p.display()
                    ));
                }
                let own = project::name(&self.inputs)
                    .or(name.map(String::from))
                    .ok_or("Give the project a name.")?;
                (dir, own)
            }
        };
        let path = schfile::create(&dir, &name, title, paper, self.machine.version)?;
        Ok(json!({
            "summary": format!("Created {}.", path.display()),
            "project": path.with_extension("kicad_pro").display().to_string(),
            "file": path.display().to_string(),
            "next": "Pass this project path to the other schematic tools. The user opens it in KiCad with File > Open Project.",
        }))
    }

    pub fn edit(&self, request: &Value, dry_run: bool, saved: bool) -> Result<Value, String> {
        let root = self.root()?;
        let open = schfile::is_open(&root);
        if open && !saved && !dry_run {
            return Err(format!(
                "{} is open in KiCad's Schematic Editor, which would lose unsaved work or overwrite this edit. Ask the user to save it there, then call this again with saved_in_kicad=true. If the editor is closed, a crash left the lock file behind and saved_in_kicad=true is also right.",
                root.display()
            ));
        }
        let o = draw::plan(&self.libraries(), &root, request)?;
        let mut report = o.report;
        report["file"] = json!(o.file.display().to_string());
        report["applied"] = json!(!dry_run);
        if let Some(w) = report["warnings"].as_array_mut() {
            w.extend(
                footlib::unknown(&self.footprints(), request)
                    .into_iter()
                    .map(Value::from),
            );
        }
        if !dry_run {
            let what = report["summary"].as_str().unwrap_or("").to_string();
            schfile::save(&root, &o.file, &o.before, &o.text, &what)?;
            report["undo"] = json!("undo_schematic_edit takes this back.");
            if open {
                report["next"] = json!(REVERT);
            }
        }
        Ok(report)
    }

    pub fn undo(&self, saved: bool) -> Result<Value, String> {
        let root = self.root()?;
        let open = schfile::is_open(&root);
        if open && !saved {
            return Err("The schematic is open in KiCad's Schematic Editor. Ask the user to save or revert it there, then call this again with saved_in_kicad=true.".into());
        }
        let mut v = schfile::undo(&root)?;
        if open {
            v["next"] = json!(REVERT);
        }
        Ok(v)
    }

    /// The parts of a sheet with positions, pins and nets.
    pub fn read(&self, sheet: Option<&str>, references: &[String]) -> Result<Value, String> {
        read(&self.root()?, sheet, references)
    }
}

/// What a pin marked as unused shows instead of a net.
const NO_CONNECT: &str = "(no connect)";

fn read(root: &Path, sheet: Option<&str>, references: &[String]) -> Result<Value, String> {
    let project = netlist::load(root)?;
    let (name, paths) = draw::find_sheet(&project, sheet)?;
    let net = netlist::build(&project);
    let nets = draw::nets_by_pin(&net);
    let file = project
        .files()
        .find(|(n, _)| **n == name)
        .map(|(_, f)| f)
        .ok_or("The sheet could not be read.")?;
    let scene = crate::scene::Scene::read(file, &paths[0]);
    let wanted =
        |r: &str| references.is_empty() || references.iter().any(|x| x.eq_ignore_ascii_case(r));
    let mut parts: Vec<_> = scene
        .parts
        .iter()
        .filter(|p| !p.power && wanted(&p.reference))
        .collect();
    parts.sort_by_key(|p| (netlist::natural_key(&p.reference, ""), p.unit));
    let shown: Vec<Value> = parts
        .iter()
        .take(150)
        .map(|p| {
            let sym = file.symbols.iter().find(|s| s.uuid == p.uuid);
            let pins: Vec<Vec<Value>> = p
                .pins
                .iter()
                .map(|x| {
                    let id = nets.get(&(p.reference.clone(), x.number.clone()));
                    let name = Some(&x.name).filter(|n| !n.is_empty() && *n != "~");
                    let mut net = id.map(|&i| net.nets[i].name.as_str());
                    // A marked pin that is on a net all the same shows the net.
                    if scene.no_connects.contains(&x.at)
                        && net.is_none_or(|n| n.starts_with("unconnected-("))
                    {
                        net = Some(NO_CONNECT);
                    }
                    vec![json!(x.number), json!(name), json!(net)]
                })
                .collect();
            let mut v = json!({
                "reference": p.reference,
                "unit": p.unit,
                "lib_id": p.lib_id,
                "value": p.value,
                "footprint": sym.map(|s| &s.footprint),
                "x_mm": iu_to_mm(p.at.0),
                "y_mm": iu_to_mm(p.at.1),
                "rotation_deg": p.turn.angle,
                "pins": pins,
            });
            if p.turn.mirror_x || p.turn.mirror_y {
                v["mirror"] = json!(if p.turn.mirror_x { "x" } else { "y" });
            }
            if sym.is_some_and(|s| s.dnp) {
                v["dnp"] = json!(true);
            }
            v
        })
        .collect();
    let mut sheets: Vec<Value> = Vec::new();
    for (f, _, path) in project.sheets() {
        sheets.push(json!({ "path": path, "file": f }));
    }
    let mut out = json!({
        "file": root.with_file_name(&name).display().to_string(),
        "paper": file.paper,
        "sheets": sheets,
        "part_count": parts.len(),
        "pin_columns": ["number", "name", "net"],
        "parts": shown,
        "open_in_kicad": schfile::is_open(root),
    });
    if parts.len() > 150 {
        out["truncated"] =
            json!("Only the first 150 parts are listed. Ask for the others by reference.");
    }
    if let Some(e) = scene.extent() {
        out["drawn_area_mm"] = json!({
            "left": iu_to_mm(e.l), "top": iu_to_mm(e.t), "right": iu_to_mm(e.r), "bottom": iu_to_mm(e.b),
        });
    }
    Ok(out)
}

/// Turns one of KiCad's SVG plots into a PNG, cropped to what is drawn.
pub fn picture(svg: &str, width: u32) -> Result<Vec<u8>, String> {
    use resvg::{tiny_skia, usvg};
    let fail = |e: &dyn std::fmt::Display| format!("Could not draw the schematic: {e}");
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &usvg::Resolvers::default())
        .map_err(|e| fail(&e))?;
    let size = tree.size();
    // KiCad's plot is one page; find what is drawn on a small copy first.
    let draw = |scale: f32, l: f32, t: f32, w: u32, h: u32| {
        let mut map = tiny_skia::Pixmap::new(w.max(1), h.max(1))?;
        map.fill(tiny_skia::Color::WHITE);
        let at = tiny_skia::Transform::from_translate(-l, -t).post_scale(scale, scale);
        resvg::render(&tree, at, &mut map.as_mut());
        Some(map)
    };
    let small = 800.0 / size.width();
    let (sw, sh) = (800, (size.height() * small).ceil() as u32);
    let map = draw(small, 0.0, 0.0, sw, sh).ok_or("The page is too large to draw.")?;
    let blank = map.pixel(0, 0);
    let (mut l, mut t, mut r, mut b) = (sw, sh, 0, 0);
    for y in 0..sh {
        for x in 0..sw {
            if map.pixel(x, y) != blank {
                (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
            }
        }
    }
    if l > r {
        return Err("The sheet is empty.".into());
    }
    let pad = 8;
    let (l, t) = (l.saturating_sub(pad), t.saturating_sub(pad));
    let (w, h) = ((r + pad).min(sw) - l, (b + pad).min(sh) - t);
    // Fill the width asked for, but do not blow up a small drawing or draw a tower.
    let scale = (width as f32 / w as f32)
        .min(width as f32 * 1.2 / h as f32)
        .min(5.0);
    let map = draw(
        small * scale,
        l as f32 / small,
        t as f32 / small,
        (w as f32 * scale) as u32,
        (h as f32 * scale) as u32,
    )
    .ok_or("The page is too large to draw.")?;
    map.encode_png().map_err(|e| fail(&e))
}
