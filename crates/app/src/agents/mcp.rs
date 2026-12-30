// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Starts and stops `core_agents`' MCP server on Tauri's async runtime.
//!
//! [`ServerControl`] owns the running server. Starting replaces a running
//! one; a server that fails to start leaves the app working and its error
//! in [`ServerStatus::error`]. The status is readable at any time without
//! waiting for a start or stop in progress.

use std::sync::{Arc, Mutex};

use core_agents::engine::Engine;
use core_agents::mcp::{McpConfig, McpServer, PolicySource, RunningServer, TokenAuth};
use serde::Serialize;

/// Where the MCP server is; also the payload of `agents://server`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    /// Whether the server should run (`agents.enabled`).
    pub enabled: bool,
    /// Whether it listens now.
    pub running: bool,
    /// The port it listens on (it may be after the configured one if that
    /// was taken).
    pub port: Option<u16>,
    /// `http://127.0.0.1:<port>/mcp` while it runs.
    pub url: Option<String>,
    /// Why it could not start, as a sentence.
    pub error: Option<String>,
}

/// The running MCP server, if any.
#[derive(Default)]
pub struct ServerControl {
    running: tauri::async_runtime::Mutex<Option<RunningServer>>,
    status: Mutex<ServerStatus>,
}

impl std::fmt::Debug for ServerControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerControl")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl ServerControl {
    /// Where the server is now.
    pub fn status(&self) -> ServerStatus {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn set_status(&self, status: ServerStatus) -> ServerStatus {
        *self.status.lock().unwrap_or_else(|p| p.into_inner()) = status.clone();
        status
    }

    /// Records that the server can't start for `error`, without trying.
    pub fn refuse(&self, enabled: bool, error: String) -> ServerStatus {
        self.set_status(ServerStatus {
            enabled,
            error: Some(error),
            ..ServerStatus::default()
        })
    }

    /// Stops a running server, then starts one on `port` (or the next free
    /// port). Must run on Tauri's async runtime.
    pub async fn start(
        &self,
        port: u16,
        engine: Arc<Engine>,
        auth: Arc<dyn TokenAuth>,
        policy: Arc<dyn PolicySource>,
    ) -> ServerStatus {
        let mut slot = self.running.lock().await;
        if let Some(old) = slot.take() {
            old.shutdown().await;
        }
        match McpServer::start(McpConfig { port }, engine, auth, policy).await {
            Ok(server) => {
                let status = ServerStatus {
                    enabled: true,
                    running: true,
                    port: Some(server.addr().port()),
                    url: Some(server.url()),
                    error: None,
                };
                *slot = Some(server);
                self.set_status(status)
            }
            Err(error) => {
                tracing::warn!(%error, "the MCP server could not start");
                self.set_status(ServerStatus {
                    enabled: true,
                    error: Some(error.to_string()),
                    ..ServerStatus::default()
                })
            }
        }
    }

    /// Stops the server if it runs; `enabled` is what the status says
    /// about the setting afterwards.
    pub async fn stop(&self, enabled: bool) -> ServerStatus {
        let mut slot = self.running.lock().await;
        if let Some(server) = slot.take() {
            server.shutdown().await;
            tracing::info!("MCP server stopped");
        }
        self.set_status(ServerStatus {
            enabled,
            ..ServerStatus::default()
        })
    }
}
