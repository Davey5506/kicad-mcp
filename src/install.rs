//! Adds the server to Claude Desktop's config. Rust decides where the file is
//! and how to merge the entry; Python reads and writes the file.

use serde_json::{json, Map, Value};

/// Facts about the machine, gathered by Python.
#[derive(Debug, Default, Clone)]
pub struct Machine {
    /// `sys.platform`: win32, darwin or linux.
    pub platform: String,
    pub appdata: Option<String>,
    pub home: Option<String>,
    /// Claude Desktop installed from the Microsoft Store keeps its config in
    /// a package folder: `%LOCALAPPDATA%\Packages\Claude_*`. Those that exist.
    pub store_packages: Vec<String>,
}

fn join(base: &str, parts: &[&str], sep: char) -> String {
    let mut out = base.trim_end_matches(['/', '\\']).to_string();
    for p in parts {
        out.push(sep);
        out.push_str(p);
    }
    out
}

/// Where Claude Desktop reads its config on this machine.
pub fn config_path(m: &Machine) -> Result<String, String> {
    const FILE: &str = "claude_desktop_config.json";
    match m.platform.as_str() {
        "win32" => {
            if let Some(pkg) = m.store_packages.first() {
                return Ok(join(pkg, &["LocalCache", "Roaming", "Claude", FILE], '\\'));
            }
            let appdata = m.appdata.as_deref().ok_or("APPDATA is not set.")?;
            Ok(join(appdata, &["Claude", FILE], '\\'))
        }
        "darwin" => {
            let home = m.home.as_deref().ok_or("The home folder is unknown.")?;
            Ok(join(
                home,
                &["Library", "Application Support", "Claude", FILE],
                '/',
            ))
        }
        _ => {
            let home = m.home.as_deref().ok_or("The home folder is unknown.")?;
            Ok(join(home, &[".config", "Claude", FILE], '/'))
        }
    }
}

/// The Python that Claude Desktop should start. KiCad runs plugins with
/// `pythonw.exe`, which has no console streams of its own; the server talks
/// over them, so use the `python.exe` beside it.
pub fn server_python(executable: &str) -> String {
    const WINDOWED: &str = "pythonw.exe";
    match executable.len().checked_sub(WINDOWED.len()) {
        Some(at)
            if executable.is_char_boundary(at)
                && executable[at..].eq_ignore_ascii_case(WINDOWED) =>
        {
            format!("{}python.exe", &executable[..at])
        }
        _ => executable.to_string(),
    }
}

/// Adds or replaces `mcpServers.<name>` in the config text, keeping every
/// other setting. Returns the new text and whether an entry was replaced.
pub fn merge(
    existing: Option<&str>,
    name: &str,
    command: &str,
    args: &[String],
) -> Result<(String, bool), String> {
    let mut root: Value = match existing.map(str::trim) {
        None | Some("") => json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!(
                "The Claude Desktop config is not valid JSON ({e}). Fix it or move it aside first."
            )
        })?,
    };
    let obj = root
        .as_object_mut()
        .ok_or("The Claude Desktop config is not a JSON object.")?;
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers
        .as_object_mut()
        .ok_or("mcpServers in the Claude Desktop config is not an object.")?;
    let entry = json!({ "command": command, "args": args });
    let replaced = servers.insert(name.to_string(), entry).is_some();
    let mut text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok((text, replaced))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_per_platform() {
        let win = Machine {
            platform: "win32".into(),
            appdata: Some(r"C:\Users\d\AppData\Roaming".into()),
            ..Default::default()
        };
        assert_eq!(
            config_path(&win).unwrap(),
            r"C:\Users\d\AppData\Roaming\Claude\claude_desktop_config.json"
        );
        let store = Machine {
            store_packages: vec![r"C:\Users\d\AppData\Local\Packages\Claude_abc".into()],
            ..win
        };
        assert!(config_path(&store)
            .unwrap()
            .ends_with(r"Claude_abc\LocalCache\Roaming\Claude\claude_desktop_config.json"));
        let mac = Machine {
            platform: "darwin".into(),
            home: Some("/Users/d/".into()),
            ..Default::default()
        };
        assert_eq!(
            config_path(&mac).unwrap(),
            "/Users/d/Library/Application Support/Claude/claude_desktop_config.json"
        );
        assert!(config_path(&Machine {
            platform: "win32".into(),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn server_uses_console_python() {
        assert_eq!(
            server_python(r"C:\env\Scripts\pythonw.exe"),
            r"C:\env\Scripts\python.exe"
        );
        assert_eq!(server_python(r"C:\é\PythonW.EXE"), r"C:\é\python.exe");
        for same in [r"C:\env\python.exe", "/env/bin/python", "é", ""] {
            assert_eq!(server_python(same), same);
        }
    }

    #[test]
    fn merge_keeps_other_settings() {
        let old = r#"{"globalShortcut": "Ctrl+Space", "mcpServers": {"other": {"command": "x"}, "kicad": {"command": "old"}}}"#;
        let (text, replaced) = merge(
            Some(old),
            "kicad",
            r"C:\py\python.exe",
            &["-m".into(), "kicad_mcp".into()],
        )
        .unwrap();
        assert!(replaced);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["globalShortcut"], "Ctrl+Space");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            v["mcpServers"]["kicad"],
            json!({"command": r"C:\py\python.exe", "args": ["-m", "kicad_mcp"]})
        );
        let (fresh, replaced) = merge(None, "kicad", "py", &[]).unwrap();
        assert!(!replaced && fresh.contains("mcpServers"));
        assert!(merge(Some("{oops"), "kicad", "py", &[]).is_err());
        assert!(merge(Some("[]"), "kicad", "py", &[]).is_err());
    }
}
