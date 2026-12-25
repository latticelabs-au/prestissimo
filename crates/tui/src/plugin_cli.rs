//! `prestissimo plugin <command>`: installing, updating, removing and listing plugins from the
//! command line, as Settings › Plugins does.
//!
//! - `list`: each plugin in the plugins folder, its version, on or off, and a newer version when
//!   the plugin list kept on this PC has one. It never reaches the network.
//! - `install <id>`: from the plugin list (fetched, or kept for a day). `install <owner/repo>`: the
//!   latest release of that GitHub repository, for a plugin not in the list (yet).
//! - `update [<id>]`: one plugin, or every one installed, each from where it came from: the
//!   plugin list, or the repository it was installed from (prestissimo_pluginhost's market).
//! - `remove <id>`: the plugin's files. Its data and settings stay.
//!
//! Each answers in plain lines and gives 0. A failure gives 1 and says why in a sentence; anything
//! else prints the usage and gives 2. What changes takes effect once Prestissimo restarts (quit it with q or from its icon, then open it again).
//! What it prints holds no control characters: a downloaded manifest's name or version could
//! hold a terminal's escape sequences, and each becomes a space.

use crate::plugins_dll::plugin_key;
use prestissimo_pluginhost::market::{Home, Index, Installed, Market, Removed};
use prestissimo_pluginhost::{check_id, discover};
use std::io::Write;
use std::path::Path;
use std::time::SystemTime;

const USAGE: &str = "Usage: prestissimo plugin <command>
  list                   the plugins installed, on or off, and newer versions known
  install <id>           a plugin from the plugin list
  install <owner/repo>   the latest release of a plugin's GitHub repository
  update [<id>]          one plugin, or every one installed
  remove <id>            a plugin's files (its settings stay)
What changes takes effect once Prestissimo restarts (quit it with q or from its icon, then open it again).
";

/// `prestissimo plugin <args>`, with the standard plugins folder, plugin list and state file,
/// printing to stdout. `args` are the words after `plugin`. Returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let Some(market) = Market::standard() else {
        let _ = writeln!(out, "Plugins are off: %LOCALAPPDATA% is not set to a full path.");
        return 1;
    };
    run_with(args, &market, &crate::state::state_path(), &mut out)
}

/// [`run`] with the market, the player's state file (which holds the plugins turned off) and
/// where to print given.
pub fn run_with(args: &[String], market: &Market, state: &Path, out: &mut dyn Write) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let said = match words[..] {
        ["list"] => Ok(list(market, state)),
        ["install", what] => install_plugin(market, what).map(line).map_err(line),
        ["update"] => update_all(market),
        ["update", id] => update_plugin(market, id).map(line).map_err(line),
        ["remove", id] => remove_plugin(market, id).map(line).map_err(line),
        _ => {
            let _ = out.write_all(USAGE.as_bytes());
            return 2;
        }
    };
    let (lines, code) = match said {
        Ok(lines) => (lines, 0),
        Err(lines) => (lines, 1),
    };
    let _ = out.write_all(printable(&lines).as_bytes());
    code
}

/// `text` with each control character but a line break made a space, so nothing it holds (a
/// release manifest's name, say) reaches the terminal as an escape sequence.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect()
}

/// Every plugin folder, from the disk and the plugin list kept: never the network.
fn list(market: &Market, state: &Path) -> String {
    let found = discover(market.root());
    if found.is_empty() {
        return "No plugins are installed.\n".into();
    }
    let off = crate::state::load_plugins_off(state);
    let kept = market.cached();
    let mut lines = String::new();
    for f in &found {
        let key = plugin_key(f);
        let line = match &f.manifest {
            Err(why) => format!("{key}: {why}"),
            Ok(m) => {
                let on = if off.iter().any(|o| o.eq_ignore_ascii_case(&key)) { "off" } else { "on" };
                // Only the list's plugin from the repository this one came from is its update.
                let listed = kept.as_ref().and_then(|k| k.index.listed_from(&m.id, &Home::of(m, f.source.as_ref())));
                let newer = listed.filter(|e| prestissimo_pluginhost::market::newer(&e.version, &m.version));
                match newer {
                    Some(e) => format!("{} {} ({}), {on}. Version {} is out.", m.name, m.version, m.id, e.version),
                    None => format!("{} {} ({}), {on}.", m.name, m.version, m.id),
                }
            }
        };
        lines.push_str(&line);
        lines.push('\n');
    }
    lines
}

/// Installs plugin `what`: an id from the plugin list, or `owner/repo`. What happened, in a
/// sentence (Settings' worker says the same).
pub fn install_plugin(market: &Market, what: &str) -> Result<String, String> {
    let installed = if what.contains('/') {
        market.install_repo(what)?
    } else {
        check_id(what)?;
        let index = fetch(market)?;
        let entry = index.get(what).ok_or_else(|| format!("No plugin {what} is in the plugin list."))?;
        market.install(entry)?
    };
    Ok(format!("Installed {} {}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).", installed.name, installed.version))
}

/// Replaces the plugin installed as `id` (by hand, or from another repository) with the plugin
/// list's, in a sentence. Its settings stay.
pub fn replace_plugin(market: &Market, id: &str) -> Result<String, String> {
    check_id(id)?;
    let index = fetch(market)?;
    let entry = index.get(id).ok_or_else(|| format!("No plugin {id} is in the plugin list."))?;
    let done = market.replace(entry)?;
    Ok(format!("Replaced {id} with {} {}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).", done.name, done.version))
}

/// Updates plugin `id`, in a sentence.
pub fn update_plugin(market: &Market, id: &str) -> Result<String, String> {
    check_id(id)?;
    market.installed(id)?;
    let index = fetch(market)?;
    update_one(market, id, &index)
}

/// Every plugin installed, each said on its line. A failure gives 1, after the others ran.
fn update_all(market: &Market) -> Result<String, String> {
    let ids: Vec<String> = discover(market.root()).into_iter().filter_map(|f| f.manifest.ok()).map(|m| m.id).collect();
    if ids.is_empty() {
        return Ok("No plugins are installed.\n".into());
    }
    let index = fetch(market).map_err(line)?;
    let mut lines = String::new();
    let mut failed = false;
    for id in ids {
        let said = update_one(market, &id, &index).unwrap_or_else(|why| {
            failed = true;
            why
        });
        lines.push_str(&line(said));
    }
    if failed {
        Err(lines)
    } else {
        Ok(lines)
    }
}

fn update_one(market: &Market, id: &str, index: &Index) -> Result<String, String> {
    match market.update(id, index)? {
        Some(Installed { name, version, before: Some(before), .. }) => Ok(format!("Updated {name} from {before} to {version}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).")),
        Some(Installed { name, version, before: None, .. }) => Ok(format!("Installed {name} {version}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).")),
        None => {
            let m = market.installed(id)?;
            Ok(format!("{} {} is the newest.", m.name, m.version))
        }
    }
}

/// Removes plugin `id`, in a sentence: gone now, or at the next start while it is loaded.
pub fn remove_plugin(market: &Market, id: &str) -> Result<String, String> {
    check_id(id)?;
    let name = market.installed(id).map_or_else(|_| id.to_owned(), |m| m.name);
    match market.remove(id)? {
        Removed::Gone => Ok(format!("Removed {name}.")),
        Removed::AtNextStart => Ok(format!("{name} goes once Prestissimo restarts (quit it with q or from its icon, then open it again).")),
    }
}

/// The plugin list, fetched or kept.
fn fetch(market: &Market) -> Result<Index, String> {
    market.index(SystemTime::now()).map(|f| f.index)
}

fn line(text: String) -> String {
    format!("{text}\n")
}
