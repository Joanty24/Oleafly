pub const MCP_BACKGROUND_FLAG: &str = "--mcp-background";

pub mod bridge;
pub mod clients;
pub(crate) mod server;
pub mod tools;

pub use oleafly_research::mcp::protocol::{ToolAnnotations, ToolMeta};
pub use tools::{McpToolSet, ToolContext, ToolError, ToolLimits};
