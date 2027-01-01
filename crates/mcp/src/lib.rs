//! prestissimo-mcp as a library: the tools, the MCP server, and the claude.ai relay link, shared by
//! `prestissimo-mcp` (stdio) and the player (`prestissimo --headless`), which runs the relay.

pub mod dispatch;
pub mod player;
pub mod relay;
pub mod server;
pub mod tools;

/// Where songs come from: the library and the catalogue (crates/sources, shared with the
/// player's plugin host).
pub use prestissimo_sources as sources;

/// Serializes the tests that measure wall-clock budgets, so a measurement never shares the CPU
/// with another heavy test of this binary (cargo runs tests on parallel threads).
#[cfg(test)]
pub(crate) fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
