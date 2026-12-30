crates/core-agents/src/runner/ollama/
=====================================

The HTTP client for a local Ollama server (ADR-015, task T3.1), used by the
app's own tool loop (T3.2). Blocking API over async reqwest on a private
one-thread tokio runtime (see client.rs for why).

  mod.rs        module docs and re-exports
  address.rs    address check: http:// on 127.0.0.1, localhost or [::1] only,
                unless remote addresses are allowed
  client.rs     OllamaClient: list_models (/api/tags), show (/api/show),
                tool_models (cached 60 s), chat (/api/chat, streamed)
  chat.rs       ChatRequest, ChatMessage, ChatChunk, the NDJSON stream reader
                ChatStream (cancel flag, idle and overall limits)
  models.rs     ModelInfo, ModelDetails, ToolModel and their parsing
  tool_json.rs  ToolSpec -> Ollama's {"type":"function",...} tool format
  error.rs      OllamaError, readable sentences
  mock.rs       tests only: a tiny HTTP/1.1 server on 127.0.0.1
  tests.rs      tests against the mock server, plus one ignored live test
                (cargo test -p core-agents runner::ollama::tests::live -- --ignored)
