// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The MCP server: the app's tools for AI agents over Streamable HTTP
//! (ADR-002, ADR-005).
//!
//! [`McpServer::start`] binds `127.0.0.1` only (never every interface) and
//! serves the MCP protocol with the official Rust SDK (`rmcp`) behind an
//! [axum] router with these guards, in order:
//!
//! 1. request body at most 1 MB (413);
//! 2. `Host` must be `127.0.0.1:<port>` or `localhost:<port>`, and an
//!    `Origin`, when present, `http://127.0.0.1:<port>` or
//!    `http://localhost:<port>` (403; DNS rebinding and web pages);
//! 3. `Authorization: Bearer <token>`, resolved by the app's [`TokenAuth`]
//!    on every request, so a revoked token fails at once (401, never saying
//!    which part was wrong);
//! 4. `Content-Type: application/json` on POST (415).
//!
//! No CORS headers are ever sent. The protocol side answers only the basics
//! (`initialize`, `ping`) plus `tools/list` and `tools/call` over the
//! engine's registry: **there is no approve, deny or undo path of any
//! kind**. Those exist only in the user's own window. A tool call runs
//! through [`Engine::call_tool`] with the session's source and wait mode; it
//! is cancelled when the client disconnects or sends
//! `notifications/cancelled`.
//!
//! The app (task T1.10) constructs the server, starts it on its tokio
//! runtime and calls [`RunningServer::shutdown`] on exit.

mod auth;
mod handler;
mod http;

#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

pub use auth::{Session, TokenAuth, TokenTable, constant_time_eq};
pub use handler::{CHANGE_SUFFIX, annotations_for};

use crate::engine::Engine;
use crate::policy::PathPolicy;
use crate::tool::Source;

/// The default port (`agents.mcpPort`).
pub const DEFAULT_PORT: u16 = 47615;

/// How many ports after the configured one are tried when it is taken.
pub const PORT_ATTEMPTS: u16 = 20;

/// The largest request body accepted: 1 MB.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// The path the MCP endpoint is served at.
pub const MCP_PATH: &str = "/mcp";

/// How the server listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpConfig {
    /// The first port to try; `0` lets the system choose (tests).
    pub port: u16,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self { port: DEFAULT_PORT }
    }
}

/// Gives each tool call the path policy in force for its caller.
pub trait PolicySource: Send + Sync {
    /// The policy for a call by `source`, as it is now.
    fn snapshot(&self, source: &Source) -> Arc<PathPolicy>;
}

/// The same policy for every caller.
#[derive(Debug, Clone)]
pub struct FixedPolicy(pub Arc<PathPolicy>);

impl PolicySource for FixedPolicy {
    fn snapshot(&self, _source: &Source) -> Arc<PathPolicy> {
        self.0.clone()
    }
}

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// Every port tried was taken or refused.
    #[error(
        "The MCP server could not listen on 127.0.0.1, ports {first} to {last}: {message}. Choose another port in Settings."
    )]
    NoPort {
        /// The first port tried.
        first: u16,
        /// The last port tried.
        last: u16,
        /// The last error.
        message: String,
    },
    /// The listener's address could not be read.
    #[error("The MCP server could not start: {0}.")]
    Io(#[from] std::io::Error),
}

/// Starts the MCP server.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpServer;

impl McpServer {
    /// Binds `127.0.0.1` on `config.port`, or one of the next
    /// [`PORT_ATTEMPTS`] ports if it is taken, and starts serving on the
    /// current tokio runtime. [`RunningServer::addr`] tells the port chosen.
    pub async fn start(
        config: McpConfig,
        engine: Arc<Engine>,
        auth: Arc<dyn TokenAuth>,
        policy: Arc<dyn PolicySource>,
    ) -> Result<RunningServer, McpError> {
        let listener = bind(config.port).await?;
        let addr = listener.local_addr()?;
        let shutdown = tokio_util::sync::CancellationToken::new();
        let router = http::router(addr.port(), engine, auth, policy, shutdown.clone());
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await;
            if let Err(error) = served {
                tracing::warn!(%error, "the MCP server stopped with an error");
            }
        });
        tracing::info!(port = addr.port(), "MCP server listening on 127.0.0.1");
        Ok(RunningServer {
            addr,
            shutdown,
            task,
        })
    }
}

/// Binds loopback on `port` or the next free one.
async fn bind(port: u16) -> Result<tokio::net::TcpListener, McpError> {
    let last = if port == 0 {
        0
    } else {
        port.saturating_add(PORT_ATTEMPTS)
    };
    let mut message = String::new();
    for candidate in port..=last {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, candidate));
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(error) => message = error.to_string(),
        }
    }
    Err(McpError::NoPort {
        first: port,
        last,
        message,
    })
}

/// A started server.
#[derive(Debug)]
pub struct RunningServer {
    addr: SocketAddr,
    shutdown: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    /// Where it listens (always `127.0.0.1`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The endpoint URL clients connect to.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}{MCP_PATH}", self.addr.port())
    }

    /// Stops accepting requests, cancels the calls in flight (their waits
    /// end as cancelled) and waits for the server to stop.
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}
