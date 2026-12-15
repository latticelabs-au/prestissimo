//! Where a plugin installed here came from, kept in its folder as `source.toml`, so an update comes
//! only from there:
//!
//! - From the plugin list ([`Source::List`]): updates come from the list alone, and only while
//!   the list's entry for its id is from the same repository. A plugin the list no longer has is
//!   not updated.
//! - By `owner/repo` ([`Source::Repo`]): from the list when its entry is from that repository,
//!   otherwise from that repository's latest release.
//! - No `source.toml` (installed by hand): from the list when its entry is from the repository the
//!   plugin's own manifest names, and from nowhere else.
//!
//! "The same repository" is GitHub's: a repository keeps its id (GitHub's number for it) when it
//! is renamed or moves to another owner, and its address changes. The list gives each entry's id
//! (`repo_id`), and an install from the list records it, so a plugin whose repository was renamed
//! still updates from the list, under the new address. Where either side has no id (an install
//! by `owner/repo` or by hand), the addresses must match ([`Home`]).
//!
//! So an update never swaps a plugin for another repository's with the same id, and never comes
//! from an address only a downloaded manifest named.

use super::IndexEntry;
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
    /// From the plugin list, whose entry had this repository, and GitHub's id for it when the list
    /// gave one.
    List { repository: String, repo_id: Option<u64> },
    /// By `owner/repo`: this repository's latest release.
    Repo(String),
}

#[derive(Deserialize)]
struct SourceFile {
    from: String,
    repository: String,
    #[serde(default)]
    repo_id: Option<u64>,
}

impl Source {
    /// The repository it came from, `https://github.com/<owner>/<repo>`.
    pub fn repository(&self) -> &str {
        match self {
            Source::List { repository, .. } | Source::Repo(repository) => repository,
        }
    }

    /// GitHub's id for the repository it came from, when the plugin list gave one.
    pub fn repo_id(&self) -> Option<u64> {
        match self {
            Source::List { repo_id, .. } => *repo_id,
            Source::Repo(_) => None,
        }
    }

    /// The repository it came from, as a [`Home`].
    pub fn home(&self) -> Home {
        Home { repository: self.repository().to_owned(), repo_id: self.repo_id() }
    }

    /// The file's text.
    pub(crate) fn text(&self) -> String {
        let from = match self {
            Source::List { .. } => "list",
            Source::Repo(_) => "repository",
        };
        // The repository is a sound GitHub address (letters, digits, -, _, . and /), so it needs
        // no escaping.
        let mut text = format!("# Where Prestissimo installed this plugin from. Updates come only from there.\nfrom = \"{from}\"\nrepository = \"{}\"\n", self.repository());
        if let Some(id) = self.repo_id() {
            text.push_str(&format!("# GitHub's id for the repository, which stays the same when it is renamed.\nrepo_id = {id}\n"));
        }
        text
    }

    fn parse(text: &str) -> Option<Source> {
        let file: SourceFile = toml::from_str(text).ok()?;
        super::github_repo(&file.repository)?;
        match file.from.as_str() {
            "list" => Some(Source::List { repository: file.repository, repo_id: file.repo_id.filter(|&id| id > 0) }),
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

/// The repository a plugin's updates come from: its address, and GitHub's id for it when known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Home {
    /// `https://github.com/<owner>/<repo>`, or empty when nothing names one.
    pub repository: String,
    /// GitHub's id for the repository, which stays the same when it is renamed or moves to
    /// another owner. Known for a plugin installed from the plugin list.
    pub repo_id: Option<u64>,
}

impl Home {
    /// The repository at this address, its id unknown.
    pub fn at(repository: &str) -> Home {
        Home { repository: repository.to_owned(), repo_id: None }
    }

    /// An installed plugin's: the repository it was installed from, or, installed by hand, the
    /// one its manifest names.
    pub fn of(manifest: &Manifest, source: Option<&Source>) -> Home {
        source.map_or_else(|| Home::at(&manifest.repository), Source::home)
    }

    /// The repository a plugin list's entry comes from.
    pub fn of_entry(entry: &IndexEntry) -> Home {
        Home { repository: entry.repository.clone(), repo_id: entry.repo_id }
    }

    /// Whether the plugin list's `entry` comes from this repository (see [`Home::is`]).
    pub fn lists(&self, entry: &IndexEntry) -> bool {
        self.is(&entry.repository, entry.repo_id)
    }

    /// Whether the repository at `repository`, with GitHub's id `repo_id` when known, is this one:
    /// by GitHub's id when both sides have one, so a renamed repository is still itself and a new
    /// repository at an old address is not; by address otherwise.
    pub fn is(&self, repository: &str, repo_id: Option<u64>) -> bool {
        match (self.repo_id, repo_id) {
            (Some(ours), Some(theirs)) => ours == theirs,
            _ => same_repository(&self.repository, repository),
        }
    }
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
        let sources = [
            Source::List { repository: "https://github.com/alice/prestissimo-recent".into(), repo_id: None },
            Source::List { repository: "https://github.com/alice/prestissimo-recent".into(), repo_id: Some(123_456_789) },
            Source::Repo("https://github.com/Bob/x.rs".into()),
        ];
        for source in sources {
            assert_eq!(Source::parse(&source.text()), Some(source));
        }
        for bad in ["", "from = \"list\"", "from = \"elsewhere\"\nrepository = \"https://github.com/a/b\"", "from = \"list\"\nrepository = \"https://example.com/a/b\"", "from = \"list\"\nrepository = \"https://github.com/a/b\"\nrepo_id = \"x\"", "[[["] {
            assert_eq!(Source::parse(bad), None, "{bad}");
        }
        assert_eq!(Source::parse("from = \"list\"\nrepository = \"https://github.com/a/b\"\nrepo_id = 0"), Some(Source::List { repository: "https://github.com/a/b".into(), repo_id: None }), "0 is no id");
        assert!(same_repository("https://github.com/Alice/Recent", "https://github.com/alice/recent/"));
        assert!(!same_repository("https://github.com/alice/recent", "https://github.com/grace/recent"));
        assert!(!same_repository("", ""));
    }

    #[test]
    fn a_repository_is_itself_by_githubs_id_when_both_sides_have_one_and_by_address_otherwise() {
        let installed = Home { repository: "https://github.com/alice/recent".into(), repo_id: Some(1001) };
        // Renamed, or moved to another owner: the same id under a new address.
        assert!(installed.is("https://github.com/alice/recent-player", Some(1001)));
        assert!(installed.is("https://github.com/bob/recent", Some(1001)));
        // A new repository at the old address is another one.
        assert!(!installed.is("https://github.com/alice/recent", Some(2002)));
        // No id on one side: the address alone.
        assert!(installed.is("https://github.com/Alice/Recent/", None));
        assert!(!installed.is("https://github.com/alice/recent-player", None));
        let by_hand = Home::at("https://github.com/alice/recent");
        assert!(by_hand.is("https://github.com/alice/recent", Some(1001)));
        assert!(!by_hand.is("https://github.com/alice/recent-player", Some(1001)));
        assert!(!Home::default().is("", None), "an empty address is no repository");
    }
}
