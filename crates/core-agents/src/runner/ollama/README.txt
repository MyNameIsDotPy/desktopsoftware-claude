crates/core-agents/src/runner/ollama/
=====================================

The app's own agent runner against a local Ollama server (ADR-015): the HTTP
client (T3.1) and the tool loop (T3.2). Blocking API over async reqwest on a private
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
  runner.rs     OllamaRunner (Runner, no process: a worker thread) and
                OllamaHandle (events over a channel, cancel, wait)
  tool_loop.rs  the loop: chat -> tool calls through the Engine -> tool
                messages; 30 steps, 16 KB per tool answer, context trimming,
                cancel
  prompt.rs     the system prompt
  error.rs      OllamaError, readable sentences
  mock.rs       tests only: a tiny HTTP/1.1 server on 127.0.0.1
  loop_tests.rs tests of the loop with a scripted fake model (mock
                /api/chat) and the real registry in a temp folder, plus one
                ignored live test
  tests.rs      tests against the mock server, plus one ignored live test
                (cargo test -p core-agents runner::ollama::tests::live -- --ignored)
