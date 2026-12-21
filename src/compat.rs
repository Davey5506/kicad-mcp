//! Decides what a given KiCad version can do through the IPC API.

/// A KiCad release, as reported by the running instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The oldest KiCad release with an IPC API.
pub const MIN_SUPPORTED: Version = Version::new(9, 0, 0);

/// The first release whose IPC API reaches the schematic editor.
pub const FIRST_LIVE_SCHEMATIC: Version = Version::new(11, 0, 0);

/// Where the server gets schematic data from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicSource {
    /// Parse the saved `.kicad_sch` files.
    File,
    /// Ask the running schematic editor over IPC.
    Live,
}

impl SchematicSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SchematicSource::File => "file",
            SchematicSource::Live => "live",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compatibility {
    pub supported: bool,
    pub live_board: bool,
    pub schematic_source: SchematicSource,
    pub notes: Vec<String>,
}

/// Works out what the server can do against `kicad`, given the KiCad
/// version that the installed `kicad-python` was built against.
pub fn assess(kicad: Version, client_api: Option<Version>) -> Compatibility {
    let mut notes = Vec::new();

    if kicad < MIN_SUPPORTED {
        notes.push(format!(
            "KiCad {kicad} has no IPC API. KiCad {MIN_SUPPORTED} or newer is required."
        ));
        return Compatibility {
            supported: false,
            live_board: false,
            schematic_source: SchematicSource::File,
            notes,
        };
    }

    let schematic_source = if kicad >= FIRST_LIVE_SCHEMATIC {
        notes.push(format!(
            "KiCad {kicad} exposes the schematic over IPC. That API is new and may change."
        ));
        SchematicSource::Live
    } else {
        notes.push(format!(
            "KiCad {kicad} exposes only the PCB editor over IPC. The schematic is read from the saved files."
        ));
        SchematicSource::File
    };

    if let Some(api) = client_api {
        if api.major != kicad.major {
            notes.push(format!(
                "kicad-python was built for KiCad {api} but KiCad {kicad} is running. Some calls may fail."
            ));
        }
    }

    Compatibility {
        supported: true,
        live_board: true,
        schematic_source,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kicad_8_is_unsupported() {
        let c = assess(Version::new(8, 0, 9), None);
        assert!(!c.supported);
        assert!(!c.live_board);
    }

    #[test]
    fn kicad_9_and_10_read_schematic_from_file() {
        for v in [Version::new(9, 0, 0), Version::new(10, 0, 4)] {
            let c = assess(v, None);
            assert!(c.supported);
            assert!(c.live_board);
            assert_eq!(c.schematic_source, SchematicSource::File);
        }
    }

    #[test]
    fn kicad_11_uses_live_schematic() {
        let c = assess(Version::new(11, 0, 0), None);
        assert_eq!(c.schematic_source, SchematicSource::Live);
    }

    #[test]
    fn warns_on_client_major_mismatch() {
        let c = assess(Version::new(10, 0, 4), Some(Version::new(9, 0, 3)));
        assert!(c
            .notes
            .iter()
            .any(|n| n.contains("kicad-python was built for")));
        let c = assess(Version::new(10, 0, 4), Some(Version::new(10, 0, 1)));
        assert!(!c
            .notes
            .iter()
            .any(|n| n.contains("kicad-python was built for")));
    }
}
