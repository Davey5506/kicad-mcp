//! Turns the raw facts Python gathers from KiCad into a status report.

use crate::compat::{self, Compatibility, Version};

/// What Python learned from KiCad. Python only collects these, it does not
/// interpret them.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Set when the connection or a call failed.
    pub error: Option<String>,
    pub kicad_version: Option<(Version, String)>,
    pub client_api_version: Option<Version>,
    pub project_name: Option<String>,
    pub project_path: Option<String>,
    pub boards: Vec<String>,
    pub schematics: Vec<String>,
    /// The connector's build when the server started, and the one on disk now.
    pub running: Option<String>,
    pub installed: Option<String>,
}

/// What to tell the user when the server that runs is not the one installed.
pub fn outdated(running: Option<&str>, installed: Option<&str>) -> Option<String> {
    let (running, installed) = (running?, installed?);
    (running != installed).then(|| {
        format!(
            "This connector is build {running}, but build {installed} is installed now. Ask the \
             user to quit and reopen Claude Desktop to load the installed one. If they did not \
             just update the plugin, it may be an older one: they should check the plugin in \
             KiCad's Plugin and Content Manager first."
        )
    })
}

#[derive(Debug, Clone)]
pub struct Status {
    pub connected: bool,
    /// True when the server can start reading and editing the design.
    pub ready: bool,
    pub kicad_version: Option<String>,
    pub compatibility: Option<Compatibility>,
    pub project_name: Option<String>,
    pub project_path: Option<String>,
    pub boards: Vec<String>,
    pub schematics: Vec<String>,
    pub issues: Vec<String>,
    pub summary: String,
}

pub fn build(facts: Facts) -> Status {
    let mut issues = Vec::new();
    issues.extend(outdated(
        facts.running.as_deref(),
        facts.installed.as_deref(),
    ));

    if let Some(err) = &facts.error {
        issues.push(format!("Could not reach KiCad: {err}"));
        issues.push(if err.contains("is busy") {
            "Ask the user to close any open dialog in KiCad or wait until it is done, then \
             call this again."
                .to_string()
        } else {
            // KiCad itself sent any other error, so it does run.
            let closed = err.contains("Failed to connect") || err.contains("Failed to send");
            let cause = if closed {
                "KiCad is probably not running. "
            } else {
                ""
            };
            format!(
                "{cause}Open KiCad, open a board in the PCB editor and turn on the API in \
                 Preferences > Plugins."
            )
        });
        return Status {
            connected: false,
            ready: false,
            kicad_version: None,
            compatibility: None,
            project_name: None,
            project_path: None,
            boards: Vec::new(),
            schematics: Vec::new(),
            summary: "Not connected to KiCad.".to_string(),
            issues,
        };
    }

    let (compatibility, version_text) = match facts.kicad_version {
        Some((v, full)) => (
            Some(compat::assess(v, facts.client_api_version)),
            Some(full),
        ),
        None => {
            issues.push("KiCad did not report its version.".to_string());
            (None, None)
        }
    };

    let supported = compatibility.as_ref().is_some_and(|c| c.supported);
    if facts.boards.is_empty() {
        issues.push("No board is open in the PCB editor.".to_string());
    }
    if facts.boards.len() > 1 {
        issues.push(format!(
            "{} boards are open. The server works on the first one.",
            facts.boards.len()
        ));
    }

    let ready = supported && !facts.boards.is_empty();
    let summary = match (&version_text, &facts.project_name, ready) {
        (Some(v), Some(p), true) => format!("Connected to KiCad {v} with project {p}."),
        (Some(v), None, true) => format!("Connected to KiCad {v}."),
        (Some(v), _, false) => format!("Connected to KiCad {v}, but not ready."),
        (None, _, _) => "Connected to KiCad, but not ready.".to_string(),
    };

    Status {
        connected: true,
        ready,
        kicad_version: version_text,
        compatibility,
        project_name: facts.project_name,
        project_path: facts.project_path,
        boards: facts.boards,
        schematics: facts.schematics,
        issues,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kicad10() -> Option<(Version, String)> {
        Some((Version::new(10, 0, 4), "10.0.4".to_string()))
    }

    #[test]
    fn error_means_not_connected() {
        let s = build(Facts {
            error: Some("refused".into()),
            ..Default::default()
        });
        assert!(!s.connected);
        assert!(!s.ready);
        assert!(s.issues[0].contains("refused"));
    }

    #[test]
    fn busy_and_closed_get_their_own_advice() {
        let advice = |error: &str| {
            let error = Some(error.into());
            build(Facts {
                error,
                ..Default::default()
            })
            .issues[1]
                .clone()
        };
        assert!(advice("Failed to connect to KiCad: Timed out").contains("not running"));
        assert!(!advice("KiCad returned error: no handler").contains("not running"));
        assert!(advice("KiCad is busy, for example with an open dialog").contains("close any"));
    }

    #[test]
    fn says_when_another_build_is_installed() {
        assert!(outdated(Some("0.1.0+ga"), Some("0.1.0+ga")).is_none());
        // Without an installed version, KiCad is replacing it right now.
        assert!(outdated(Some("0.1.0+ga"), None).is_none());
        // Shown with or without a connection, and the board can still be used.
        for error in [None, Some("refused".to_string())] {
            let s = build(Facts {
                error,
                kicad_version: kicad10(),
                boards: vec!["demo.kicad_pcb".into()],
                running: Some("0.1.0+ga".into()),
                installed: Some("0.1.0+gb".into()),
                ..Default::default()
            });
            assert!(s.issues[0].contains("0.1.0+gb") && s.issues[0].contains("Claude Desktop"));
            assert_eq!(s.ready, s.connected);
        }
    }

    #[test]
    fn ready_with_one_board() {
        let s = build(Facts {
            kicad_version: kicad10(),
            project_name: Some("demo".into()),
            boards: vec!["demo.kicad_pcb".into()],
            ..Default::default()
        });
        assert!(s.connected && s.ready);
        assert!(s.issues.is_empty());
        assert_eq!(s.summary, "Connected to KiCad 10.0.4 with project demo.");
    }

    #[test]
    fn not_ready_without_board() {
        let s = build(Facts {
            kicad_version: kicad10(),
            ..Default::default()
        });
        assert!(s.connected);
        assert!(!s.ready);
        assert!(s.issues.iter().any(|i| i.contains("No board")));
    }

    #[test]
    fn not_ready_on_old_kicad() {
        let s = build(Facts {
            kicad_version: Some((Version::new(8, 0, 0), "8.0.0".into())),
            boards: vec!["a.kicad_pcb".into()],
            ..Default::default()
        });
        assert!(!s.ready);
    }
}
