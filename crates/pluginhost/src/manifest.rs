//! `manifest.toml`: what a plugin says about itself.

use serde::Deserialize;

/// A plugin's `manifest.toml`. Unknown fields are ignored, so newer manifests still read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    /// Lowercase letters, digits, `-` and `_`, starting with a letter or digit. Also the folder's
    /// name and `prestissimo <id>`, so never a name Prestissimo or Windows uses itself.
    pub id: String,
    /// Shown in the mode label, Settings and the marketplace.
    pub name: String,
    pub version: String,
    /// The plugin API version it was built against.
    pub api: u32,
    pub author: String,
    pub description: String,
    pub repository: String,
    /// The DLL's file name in the plugin's folder, when it is not `<id>.dll`.
    #[serde(default)]
    pub dll: Option<String>,
    /// Whether it has a mode of its own.
    #[serde(default)]
    pub mode: bool,
}

impl Manifest {
    /// Reads a manifest. The error is one sentence, without a line break.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let manifest: Manifest = toml::from_str(text).map_err(|e| format!("manifest.toml could not be read: {}", one_line(e.message())))?;
        if !valid_id(&manifest.id) {
            return Err(format!("manifest.toml has the id \"{}\", but an id is lowercase letters, digits, - and _ only, starting with a letter or digit.", manifest.id));
        }
        if reserved_id(&manifest.id) {
            return Err(format!("manifest.toml has the id \"{}\", which Prestissimo or Windows uses itself.", manifest.id));
        }
        for (field, value) in [("name", &manifest.name), ("version", &manifest.version)] {
            if value.trim().is_empty() {
                return Err(format!("manifest.toml has an empty {field}."));
            }
        }
        if let Some(dll) = &manifest.dll {
            if !valid_dll(dll) {
                return Err(format!("manifest.toml names the DLL \"{dll}\", but it must be a file name in the plugin's folder."));
            }
        }
        Ok(manifest)
    }

    /// The DLL's file name in the plugin's folder.
    pub fn dll_name(&self) -> String {
        self.dll.clone().unwrap_or_else(|| format!("{}.dll", self.id))
    }
}

/// Whether `id` may be a plugin's id, by the rules [`Manifest::parse`] holds a manifest to: the
/// marketplace and the command line apply the same ones. The error is one sentence.
pub fn check_id(id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!("\"{id}\" is not a plugin id: an id is lowercase letters, digits, - and _ only, starting with a letter or digit."));
    }
    if reserved_id(id) {
        return Err(format!("\"{id}\" is not a plugin id: Prestissimo or Windows uses that name itself."));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    let first_ok = id.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    first_ok && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Ids a plugin cannot have:
/// - `apple-music`, the source name watchers see for Apple Music;
/// - Prestissimo's subcommands, since `prestissimo <id>` starts in a plugin's mode;
/// - Windows' device names, which cannot be folder names.
fn reserved_id(id: &str) -> bool {
    const NAMES: [&str; 9] = ["apple-music", "setup", "connect", "signin", "plugin", "con", "prn", "aux", "nul"];
    let numbered = |prefix: &str| id.strip_prefix(prefix).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    NAMES.contains(&id) || numbered("com") || numbered("lpt")
}

/// A plain file name: no folders, no drive, nothing that climbs out of the plugin's folder.
fn valid_dll(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':']) && name.to_ascii_lowercase().ends_with(".dll")
}

fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = joined.trim_end_matches('.');
    format!("{trimmed}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "id = \"fixture\"\nname = \"Fixture\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"a\"\ndescription = \"d\"\nrepository = \"https://example.com\"\n";

    #[test]
    fn a_full_manifest_reads_with_its_defaults() {
        let m = Manifest::parse(FULL).unwrap();
        assert_eq!((m.id.as_str(), m.api, m.mode, m.dll.as_deref()), ("fixture", 1, false, None));
        assert_eq!(m.dll_name(), "fixture.dll");
        let m = Manifest::parse(&format!("{FULL}dll = \"Other.DLL\"\nmode = true\nnewer = \"ignored\"\n")).unwrap();
        assert_eq!((m.dll_name().as_str(), m.mode), ("Other.DLL", true));
    }

    #[test]
    fn bad_ids_dll_names_and_missing_fields_are_one_sentence_errors() {
        for bad in [
            FULL.replace("\"fixture\"", "\"Fixture\""),
            FULL.replace("\"fixture\"", "\"two words\""),
            FULL.replace("\"fixture\"", "\"\""),
            FULL.replace("\"fixture\"", "\"--headless\""),
            FULL.replace("\"fixture\"", "\"_x\""),
            FULL.replace("name = \"Fixture\"\n", ""),
            FULL.replace("api = 1", "api = \"one\""),
            format!("{FULL}dll = \"..\\\\x.dll\"\n"),
            format!("{FULL}dll = \"C:x.dll\"\n"),
            format!("{FULL}dll = \"x.exe\"\n"),
            "[[[".into(),
        ] {
            let e = Manifest::parse(&bad).unwrap_err();
            assert!(e.ends_with('.') && !e.contains('\n'), "{e:?}");
        }
    }

    #[test]
    fn check_id_holds_the_manifests_rules() {
        for id in ["fixture", "a", "9lives", "last-fm_2", "com10"] {
            assert_eq!(check_id(id), Ok(()), "{id}");
            assert!(Manifest::parse(&FULL.replace("\"fixture\"", &format!("\"{id}\""))).is_ok(), "{id}");
        }
        for id in ["", "Con", "con", "..\\x", "../x", "_x", "-x", "two words", "apple-music", "plugin", "lpt1", &"a".repeat(65)] {
            let e = check_id(id).unwrap_err();
            assert!(e.ends_with('.') && !e.contains('\n'), "{e:?}");
            assert!(Manifest::parse(&FULL.replace("\"fixture\"", &format!("{id:?}"))).is_err(), "{id}");
        }
    }

    #[test]
    fn ids_that_prestissimo_or_windows_use_are_refused_in_one_sentence() {
        for id in ["apple-music", "setup", "connect", "signin", "plugin", "con", "prn", "aux", "nul", "com0", "com1", "com9", "lpt0", "lpt1", "lpt9"] {
            let e = Manifest::parse(&FULL.replace("\"fixture\"", &format!("\"{id}\""))).unwrap_err();
            assert_eq!(e, format!("manifest.toml has the id \"{id}\", which Prestissimo or Windows uses itself."));
        }
        // Names that only look like them are fine.
        for id in ["apple-music-2", "setups", "console", "com10", "lpt", "nul1"] {
            let m = Manifest::parse(&FULL.replace("\"fixture\"", &format!("\"{id}\""))).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(m.id, id);
        }
    }
}
