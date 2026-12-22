//! A minimal MCP stdio server used by the mcpm integration tests.
//!
//! Exposes the same two tools as the Python suite's fixture server
//! (`mcp-manager/tests/test_tools.py`): `echo` (description "Echoes input",
//! one string parameter `text`) and `add` (description "Adds numbers", two
//! numeric parameters `a` and `b`). Run it over stdio; it speaks the MCP
//! initialize handshake and `tools/list`.
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    schemars,
    schemars::JsonSchema,
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};

/// Parameters of the `echo` tool: mirrors the Python fixture's `text: str`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct EchoParams {
    /// The text to echo back.
    text: String,
}

/// Parameters of the `add` tool: mirrors the Python fixture's `a: float,
/// b: float`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AddParams {
    /// The first number.
    a: f64,
    /// The second number.
    b: f64,
}

#[derive(Clone)]
struct TestServer {
    tool_router: ToolRouter<TestServer>,
}

impl TestServer {
    fn new() -> Self {
        // The generated router (from `#[tool_router]`) holds the tools;
        // `ToolRouter::default()` would be empty.
        Self {
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for TestServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mcpm-test-server", "0.1.0"))
    }
}

#[tool_router(router = tool_router)]
impl TestServer {
    #[tool(name = "echo", description = "Echoes input")]
    async fn echo(&self, params: Parameters<EchoParams>) -> String {
        params.0.text
    }

    #[tool(name = "add", description = "Adds numbers")]
    async fn add(&self, params: Parameters<AddParams>) -> String {
        format!("{}", params.0.a + params.0.b)
    }
}

#[tokio::main]
async fn main() {
    let service = TestServer::new()
        .serve(rmcp::transport::stdio())
        .await
        .expect("test server should initialize over stdio");
    // Serve until the client closes the connection (or cancels).
    let _ = service.waiting().await;
}