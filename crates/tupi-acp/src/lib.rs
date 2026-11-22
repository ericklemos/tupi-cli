mod catalog;
mod session;

pub use catalog::{AgentId, DetectedAgent, detect};
pub use session::{AcpError, McpStdio, ProcessSpec, open};
