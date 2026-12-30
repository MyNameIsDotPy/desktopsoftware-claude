// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`OllamaClient`]: the HTTP client for one Ollama server.
//!
//! **Why async `reqwest` behind a blocking API.** The engine is synchronous
//! (a tool call blocks its thread, approvals wait), so the tool loop (T3.2)
//! will run on its own thread and wants plain blocking calls. But
//! `reqwest::blocking` can't be interrupted while it waits for the next
//! bytes, and its only timeout is per read, so a cancel would wait up to the
//! idle limit and there would be no overall limit. So the client owns a
//! small tokio runtime (one worker thread) and wraps each async call in
//! `block_on`, racing it against the cancel flag (checked every 50 ms), the
//! first-chunk and idle limits and the overall limit. Dropping the
//! response closes the connection, which makes Ollama stop generating. ADR-015 names async
//! `reqwest` with rustls; this is that, with a blocking surface.
//!
//! Every request: no proxy (the address is loopback by default, and a proxy
//! must never see it), no redirects (a loopback server can't send the
//! client elsewhere), a generic User-Agent, nothing about the user.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};

use super::address::{display, parse_address};
use super::chat::{ChatLimits, ChatRequest, ChatStream, guarded};
use super::error::{OllamaError, SERVER_TEXT_MAX, cut};
use super::models::{ModelDetails, ModelInfo, ToolModel, parse_show, parse_tags};

/// How long `tool_models` reuses its answer.
pub const TOOL_MODELS_TTL: Duration = Duration::from_secs(60);

/// Most `/api/show` requests in flight at once.
const SHOW_CONCURRENCY: usize = 4;

/// Limit for `/api/tags` and `/api/show`, which answer at once.
const SHORT_TIMEOUT: Duration = Duration::from_secs(30);

/// Limit for connecting.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Most bytes read from a `/api/tags` or `/api/show` answer (a model's
/// licence text can be long).
const BODY_MAX: usize = 8 * 1024 * 1024;

/// Most bytes read from an error answer.
const ERROR_BODY_MAX: usize = 16 * 1024;

fn user_agent() -> String {
    format!(
        "windows-all-in-one-utility/{} (ollama client)",
        env!("CARGO_PKG_VERSION")
    )
}

/// The client's private tokio runtime. Shut down in the background when the
/// last user drops it, so dropping a client from async code never panics.
pub(crate) struct Runtime(Option<tokio::runtime::Runtime>);

impl Runtime {
    fn new() -> Result<Self, OllamaError> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("ollama-http")
            .enable_all()
            .build()
            .map(|rt| Self(Some(rt)))
            .map_err(|e| OllamaError::Connection {
                address: String::new(),
                message: format!("the HTTP runtime could not start ({e})."),
            })
    }

    /// Runs `fut` to completion on this runtime; refuses (instead of
    /// panicking) when called from async code.
    pub(crate) fn block_on<F: std::future::Future>(
        &self,
        fut: F,
    ) -> Result<F::Output, OllamaError> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(OllamaError::Connection {
                address: String::new(),
                message: "the Ollama client was called from async code; call it from a plain \
                          thread."
                    .into(),
            });
        }
        match &self.0 {
            Some(rt) => Ok(rt.block_on(fut)),
            None => Err(OllamaError::Cancelled),
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

/// A readable error for a transport failure talking to `address`.
pub(crate) fn map_reqwest(error: &reqwest::Error, address: &str) -> OllamaError {
    if error.is_connect() {
        OllamaError::NotRunning(address.to_owned())
    } else if error.is_timeout() {
        OllamaError::Timeout(SHORT_TIMEOUT)
    } else if error.is_decode() || error.is_body() {
        OllamaError::BadResponse("the answer was cut off or malformed.".into())
    } else {
        // Without the URL: only the kind of failure.
        let message = std::error::Error::source(error)
            .map(|s| cut(&s.to_string(), SERVER_TEXT_MAX))
            .unwrap_or_else(|| "the request failed.".into());
        OllamaError::Connection {
            address: address.to_owned(),
            message,
        }
    }
}

/// The error for a non-success `status` with `body`; a 404 names `model`.
fn status_error(status: StatusCode, body: &[u8], model: Option<&str>) -> OllamaError {
    if status == StatusCode::NOT_FOUND
        && let Some(model) = model
    {
        return OllamaError::ModelNotFound(cut(model, 200));
    }
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").map(super::chat::error_text))
        .unwrap_or_else(|| cut(&String::from_utf8_lossy(body), SERVER_TEXT_MAX));
    let message = if message.is_empty() {
        format!("HTTP {}.", status.as_u16())
    } else {
        format!("{message} (HTTP {}).", status.as_u16())
    };
    OllamaError::Server(message)
}

/// Reads at most `max` bytes of `response`'s body.
async fn read_capped(
    mut response: reqwest::Response,
    max: usize,
    address: &str,
) -> Result<Vec<u8>, OllamaError> {
    let mut body = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|e| map_reqwest(&e, address))?
    {
        if body.len() + bytes.len() > max {
            return Err(OllamaError::BadResponse("the answer is too large.".into()));
        }
        body.extend_from_slice(&bytes);
    }
    Ok(body)
}

/// The HTTP client for one Ollama server. Cheap to share (`Arc`); every
/// method blocks, so call it from a plain thread, never from async code.
pub struct OllamaClient {
    base: Url,
    address: String,
    http: reqwest::Client,
    rt: Arc<Runtime>,
    cache_ttl: Duration,
    cache: Mutex<Option<(Instant, Vec<ToolModel>)>>,
}

impl std::fmt::Debug for OllamaClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaClient")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl OllamaClient {
    /// A client for `address` (e.g. [`DEFAULT_ADDRESS`](super::DEFAULT_ADDRESS)).
    /// Only `http://` loopback addresses are accepted unless `allow_remote`
    /// is set (see [`parse_address`]).
    pub fn new(address: &str, allow_remote: bool) -> Result<Self, OllamaError> {
        let base = parse_address(address, allow_remote)?;
        let shown = display(&base);
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| OllamaError::Connection {
                address: shown.clone(),
                message: format!("the HTTP client could not start ({e})."),
            })?;
        Ok(Self {
            base,
            address: shown,
            http,
            rt: Arc::new(Runtime::new()?),
            cache_ttl: TOOL_MODELS_TTL,
            cache: Mutex::new(None),
        })
    }

    /// The same client with another cache lifetime for
    /// [`tool_models`](Self::tool_models) (tests).
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// The base address, as shown in messages (`http://127.0.0.1:11434`).
    pub fn address(&self) -> &str {
        &self.address
    }

    fn url(&self, path: &str) -> Url {
        // `path` is one of our constant API paths; joining under the
        // checked base can't fail or leave the host.
        self.base.join(path).unwrap_or_else(|_| self.base.clone())
    }

    /// GET or POST `path` with a short timeout and returns the body; a 404
    /// names `model`.
    async fn short_request(
        &self,
        path: &str,
        body: Option<Value>,
        model: Option<&str>,
    ) -> Result<Vec<u8>, OllamaError> {
        let request = match body {
            Some(body) => self.http.post(self.url(path)).json(&body),
            None => self.http.get(self.url(path)),
        };
        let response = request
            .timeout(SHORT_TIMEOUT)
            .send()
            .await
            .map_err(|e| map_reqwest(&e, &self.address))?;
        let status = response.status();
        if !status.is_success() {
            let body = read_capped(response, ERROR_BODY_MAX, &self.address)
                .await
                .unwrap_or_default();
            return Err(status_error(status, &body, model));
        }
        read_capped(response, BODY_MAX, &self.address).await
    }

    async fn show_async(&self, model: &str) -> Result<ModelDetails, OllamaError> {
        let body = self
            .short_request("api/show", Some(json!({ "model": model })), Some(model))
            .await?;
        parse_show(model, &body).map_err(OllamaError::BadResponse)
    }

    /// The installed models (`/api/tags`).
    pub fn list_models(&self) -> Result<Vec<ModelInfo>, OllamaError> {
        let body = self
            .rt
            .block_on(self.short_request("api/tags", None, None))??;
        parse_tags(&body).map_err(OllamaError::BadResponse)
    }

    /// One model's capabilities, context length and template (`/api/show`).
    pub fn show(&self, model: &str) -> Result<ModelDetails, OllamaError> {
        self.rt.block_on(self.show_async(model))?
    }

    /// The installed models that can call tools, each checked with
    /// `/api/show` (at most four at a time). The answer is reused for
    /// [`TOOL_MODELS_TTL`]. A model that disappears or answers oddly in
    /// between is left out; a server that stops answering is an error.
    pub fn tool_models(&self) -> Result<Vec<ToolModel>, OllamaError> {
        if let Ok(cache) = self.cache.lock()
            && let Some((at, models)) = cache.as_ref()
            && at.elapsed() < self.cache_ttl
        {
            return Ok(models.clone());
        }
        let models = self.list_models()?;
        let checked = self.rt.block_on(async {
            futures::stream::iter(models)
                .map(|info| async move {
                    let details = self.show_async(&info.name).await;
                    (info, details)
                })
                .buffered(SHOW_CONCURRENCY)
                .collect::<Vec<_>>()
                .await
        })?;
        let mut tool_models = Vec::new();
        for (info, details) in checked {
            match details {
                Ok(details) if details.supports_tools() => {
                    tool_models.push(ToolModel { info, details });
                }
                Ok(_)
                | Err(
                    OllamaError::ModelNotFound(_)
                    | OllamaError::BadResponse(_)
                    | OllamaError::Server(_),
                ) => {}
                Err(other) => return Err(other),
            }
        }
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((Instant::now(), tool_models.clone()));
        }
        Ok(tool_models)
    }

    /// Forgets the [`tool_models`](Self::tool_models) answer (after the user
    /// pulls or removes a model).
    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            *cache = None;
        }
    }

    /// Starts a streamed chat (`/api/chat` with `stream: true`). Returns once
    /// Ollama has answered with a success status; the reply then comes from
    /// the [`ChatStream`]. `cancel` is checked while waiting and between
    /// chunks; setting it stops the request.
    pub fn chat(
        &self,
        request: &ChatRequest,
        cancel: Arc<AtomicBool>,
        limits: ChatLimits,
    ) -> Result<ChatStream, OllamaError> {
        let started = Instant::now();
        let overall_until = started + limits.overall;
        let send = self
            .http
            .post(self.url("api/chat"))
            .json(&request.to_body())
            .send();
        let sent = self
            .rt
            .block_on(guarded(send, &cancel, limits.first_chunk, overall_until))?;
        let response = match sent {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return Err(map_reqwest(&error, &self.address)),
            Err(stop) => return Err(stop.into_error(&limits)),
        };
        let status = response.status();
        if !status.is_success() {
            let body = self
                .rt
                .block_on(read_capped(response, ERROR_BODY_MAX, &self.address))?
                .unwrap_or_default();
            return Err(status_error(status, &body, Some(&request.model)));
        }
        Ok(ChatStream {
            rt: Arc::clone(&self.rt),
            response: Some(response),
            address: self.address.clone(),
            cancel,
            limits,
            overall_until,
            buf: Vec::new(),
            pending: Default::default(),
            eof: false,
            got_data: false,
            done: false,
            finished: false,
        })
    }
}
