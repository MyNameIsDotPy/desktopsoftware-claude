crates/core-agents/src/mcp/
===========================

The MCP server: the app's tools for AI agents over Streamable HTTP on
127.0.0.1 (rmcp + axum). No approve, deny or undo path exists here.

  mod.rs      McpServer::start, RunningServer, McpConfig, PolicySource
              (re-exported from policy/),
              McpError; port choice (loopback only, next 20 ports)
  auth.rs     Session, TokenAuth, TokenTable, constant-time comparison
  http.rs     axum router and guards: body limit, Host/Origin, bearer token,
              JSON content type, cancel on client disconnect
  handler.rs  rmcp ServerHandler: tools/list (annotations by tier) and
              tools/call through Engine::call_tool, progress notifications
  tests.rs    end-to-end tests over real HTTP on a free port
