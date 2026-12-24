//! How the app asks servers for something: under one name, with time limits.

use std::time::Duration;

/// Names no person or computer.
pub const USER_AGENT: &str = concat!("MediaFerry/", env!("CARGO_PKG_VERSION"));

const CONNECT: Duration = Duration::from_secs(15);
const STALL: Duration = Duration::from_secs(30);

/// Gives up when a server takes 15 s to pick up. After that `total` limits the
/// whole exchange; without it (large downloads) only 30 s with nothing
/// arriving ends it.
pub fn agent(total: impl Into<Option<Duration>>) -> ureq::AgentBuilder {
    let agent = ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(CONNECT);
    match total.into() {
        Some(total) => agent.timeout(total),
        None => agent.timeout_read(STALL).timeout_write(STALL),
    }
}
