//! `manifest.toml`: what a plugin says about itself.

use serde::Deserialize;

/// A plugin's `manifest.toml`. Unknown fields are ignored, so newer manifests still read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    /// Lowercase letters, digits, `-` and `_`. Also the folder's name and `prestissimo <id>`.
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
            return Err(format!("manifest.toml has the id \"{}\", but an id is lowercase letters, digits, - and _ only.", manifest.id));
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

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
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
}
