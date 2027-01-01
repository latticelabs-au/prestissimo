//! The claude.ai relay, PC side (docs/remote-mcp.md). It runs inside the player
//! (`prestissimo --headless`), on threads of its own, while claude.ai is connected: it keeps an
//! outbound WebSocket to the user's own Cloudflare Worker and answers the MCP messages claude.ai
//! sends through it with the same handler `prestissimo-mcp` serves over stdio ([`host::Host`]).

pub mod config;
pub mod host;
pub mod link;
pub mod log;
pub mod sys;
