// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Checking the Ollama address (ADR-015, ADR-016).
//!
//! By default only `http://` on a loopback host is accepted: exactly
//! `127.0.0.1`, `localhost` or `[::1]`, any port. Anything else (another
//! host, another `127.x` address, `https://` on loopback) is refused unless
//! `allow_remote` is set, which also allows `https://`. The address may not
//! carry a user name, password, query, fragment or path.

use reqwest::Url;

use super::error::{OllamaError, cut};

/// The address Ollama listens on out of the box.
pub const DEFAULT_ADDRESS: &str = "http://127.0.0.1:11434";

/// Longest address accepted.
const ADDRESS_MAX: usize = 512;

/// Whether `url`'s host is one of the three loopback names allowed by
/// default.
pub fn is_loopback(url: &Url) -> bool {
    // The URL parser lowercases host names, writes IPv6 hosts in brackets
    // and normalises IPv4 forms (`0x7f.1` becomes `127.0.0.1`).
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Parses and checks `address`, returning the base URL (always ending in
/// `/`, so API paths join under it).
pub fn parse_address(address: &str, allow_remote: bool) -> Result<Url, OllamaError> {
    let trimmed = address.trim();
    let invalid = |reason: &str| OllamaError::InvalidAddress {
        address: cut(trimmed, 100),
        reason: reason.to_owned(),
    };
    if trimmed.is_empty() {
        return Err(invalid("it is empty."));
    }
    if trimmed.len() > ADDRESS_MAX {
        return Err(invalid("it is too long."));
    }
    if !trimmed.contains("://") {
        return Err(invalid(
            "it must start with http://, e.g. http://127.0.0.1:11434.",
        ));
    }
    let url = Url::parse(trimmed).map_err(|_| invalid("it isn't a web address."))?;
    let scheme_ok = match url.scheme() {
        "http" => true,
        "https" => allow_remote,
        _ => false,
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("it must not contain a user name or password."));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("it must not contain ? or #."));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(invalid(
            "it must be only the scheme, host and port, without a path.",
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("it has no host."));
    }
    if !allow_remote && !is_loopback(&url) {
        return Err(OllamaError::RemoteNotAllowed(cut(trimmed, 100)));
    }
    if !scheme_ok {
        return Err(if allow_remote {
            invalid("it must start with http:// or https://.")
        } else {
            invalid("it must start with http://.")
        });
    }
    Ok(url)
}

/// The base URL as shown in messages: without the trailing `/`.
pub fn display(url: &Url) -> String {
    url.as_str().trim_end_matches('/').to_owned()
}
