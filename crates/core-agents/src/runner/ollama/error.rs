// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`OllamaError`]: why a call to Ollama failed, as a readable sentence.
//!
//! The messages are shown to the user (and, through the tool loop, maybe to
//! the model), so they never contain a prompt, a reply or a Rust debug
//! string. Text the server sent back is cut to [`SERVER_TEXT_MAX`] bytes.

use std::time::Duration;

/// Most bytes of an error message from the server kept in an error.
pub const SERVER_TEXT_MAX: usize = 300;

/// Why a call to Ollama failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OllamaError {
    /// The configured address can't be used (wrong form or scheme).
    #[error("The Ollama address \"{address}\" isn't valid: {reason}")]
    InvalidAddress {
        /// The address as configured (cut).
        address: String,
        /// Why, as a sentence.
        reason: String,
    },
    /// The address isn't on this PC and remote addresses aren't allowed.
    #[error(
        "The Ollama address \"{0}\" isn't on this PC. Only http://127.0.0.1, \
         http://localhost or http://[::1] (any port) can be used unless remote \
         Ollama addresses are allowed in Settings."
    )]
    RemoteNotAllowed(String),
    /// Nothing answered at the address.
    #[error("Ollama isn't running at {0}. Start Ollama and try again.")]
    NotRunning(String),
    /// The server doesn't have the model.
    #[error(
        "The model \"{0}\" isn't installed in Ollama. Pull it with `ollama pull {0}` and try again."
    )]
    ModelNotFound(String),
    /// The server answered with an HTTP error, or sent an error in the
    /// stream.
    #[error("Ollama couldn't do this: {0}")]
    Server(String),
    /// The server's answer couldn't be read.
    #[error("Ollama sent an answer this app couldn't read: {0}")]
    BadResponse(String),
    /// The request took longer than the overall limit.
    #[error("Ollama didn't finish within {} s, so the request was stopped.", .0.as_secs())]
    Timeout(Duration),
    /// The server sent nothing for longer than the idle limit.
    #[error("Ollama sent nothing for {} s, so the request was stopped.", .0.as_secs())]
    Idle(Duration),
    /// The cancel flag was set.
    #[error("The request to Ollama was cancelled.")]
    Cancelled,
    /// Any other transport problem.
    #[error("The connection to Ollama at {address} failed: {message}")]
    Connection {
        /// The base address.
        address: String,
        /// What went wrong.
        message: String,
    },
}

/// `text` cut to at most `max` bytes at a character boundary, with `...`
/// when something was cut; control characters become spaces.
pub(crate) fn cut(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim();
    if clean.len() <= max {
        return clean.to_owned();
    }
    let mut end = max;
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &clean[..end])
}
