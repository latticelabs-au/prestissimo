//! The template repo's GUIDE.md is this repo's docs/plugins.md, byte for byte, so a plugin author
//! reads the same guide in the template as here.

use std::path::Path;

#[test]
fn the_templates_guide_is_docs_plugins_md() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let docs = std::fs::read(repo.join("docs").join("plugins.md")).expect("docs/plugins.md reads");
    let guide = std::fs::read(repo.join("templates").join("prestissimo-plugin").join("GUIDE.md")).expect("templates/prestissimo-plugin/GUIDE.md reads");
    assert!(docs == guide, "templates/prestissimo-plugin/GUIDE.md is not docs/plugins.md: copy docs/plugins.md over it.");
}
