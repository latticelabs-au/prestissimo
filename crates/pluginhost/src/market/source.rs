//! Where a plugin installed here came from, kept in its folder as `source.toml`, so an update comes
//! only from there:
//!
//! - From the plugin list ([`Source::List`]): updates come from the list alone, and only while
//!   the list's entry for its id has the same repository. A plugin the list no longer has is not
//!   updated.
//! - By `owner/repo` ([`Source::Repo`]): from the list when its entry has that repository,
//!   otherwise from that repository's latest release.
//! - No `source.toml` (installed by hand): from the list when its entry has the repository the
//!   plugin's own manifest names, and from nowhere else.
//!
//! So an update never swaps a plugin for another repository's with the same id, and never comes
//! from an address only a downloaded manifest named.

use crate::manifest::Manifest;
use serde::Deserialize;
use std::path::Path;

/// The file in a plugin's folder that says where it came from.
pub(crate) const SOURCE: &str = "source.toml";
/// [`SOURCE`] being written, renamed into place once the plugin's manifest is.
pub(crate) const NEW_SOURCE: &str = "source.toml.new";

/// Where Prestissimo installed a plugin from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// From the plugin list, whose entry had this repository.
    List(String),
    /// By `owner/repo`: this repository's latest release.
    Repo(String),
}

#[derive(Deserialize)]
struct SourceFile {
    from: String,
    repository: String,
}

impl Source {
    /// The repository it came from, `https://github.com/<owner>/<repo>`.
    pub fn repository(&self) -> &str {
        match self {
            Source::List(r) | Source::Repo(r) => r,
        }
    }

    /// The file's text.
    pub(crate) fn text(&self) -> String {
        let from = match self {
            Source::List(_) => "list",
            Source::Repo(_) => "repository",
        };
        // The repository is a sound GitHub address (letters, digits, -, _, . and /), so it needs
        // no escaping.
        format!("# Where Prestissimo installed this plugin from. Updates come only from there.\nfrom = \"{from}\"\nrepository = \"{}\"\n", self.repository())
    }

    fn parse(text: &str) -> Option<Source> {
        let file: SourceFile = toml::from_str(text).ok()?;
        super::github_repo(&file.repository)?;
        match file.from.as_str() {
            "list" => Some(Source::List(file.repository)),
            "repository" => Some(Source::Repo(file.repository)),
            _ => None,
        }
    }
}

/// The `source.toml` in plugin folder `dir`, when there is a sound one.
pub fn read_source(dir: &Path) -> Option<Source> {
    let text = std::fs::read_to_string(dir.join(SOURCE)).ok()?;
    Source::parse(&text)
}

/// The repository an installed plugin is updated from: the one it was installed from, or, installed
/// by hand, the one its manifest names.
pub fn home<'a>(manifest: &'a Manifest, source: Option<&'a Source>) -> &'a str {
    source.map_or(manifest.repository.as_str(), Source::repository)
}

/// Whether two repository addresses are one repository: GitHub's names are in any case, and a
/// last `/` does not count. An empty address is no repository.
pub fn same_repository(a: &str, b: &str) -> bool {
    let plain = |s: &str| s.trim().trim_end_matches('/').to_ascii_lowercase();
    let (a, b) = (plain(a), plain(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_reads_back_and_repositories_compare_in_any_case() {
        for source in [Source::List("https://github.com/alice/prestissimo-recent".into()), Source::Repo("https://github.com/Bob/x.rs".into())] {
            assert_eq!(Source::parse(&source.text()), Some(source));
        }
        for bad in ["", "from = \"list\"", "from = \"elsewhere\"\nrepository = \"https://github.com/a/b\"", "from = \"list\"\nrepository = \"https://example.com/a/b\"", "[[["] {
            assert_eq!(Source::parse(bad), None, "{bad}");
        }
        assert!(same_repository("https://github.com/Alice/Recent", "https://github.com/alice/recent/"));
        assert!(!same_repository("https://github.com/alice/recent", "https://github.com/grace/recent"));
        assert!(!same_repository("", ""));
    }
}
