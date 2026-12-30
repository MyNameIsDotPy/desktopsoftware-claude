// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The wire protocol between the app and the elevated helper.
//!
//! Every message is one **frame**: a 4-byte little-endian length, then that
//! many bytes of UTF-8 JSON (one [`Frame`]). A frame is at most
//! [`MAX_FRAME`] bytes. A frame that is empty, too long, cut short, not
//! JSON, of an unknown type or with unknown fields ends the session: the
//! reader gets a [`FrameError`] and both sides close the pipe.
//!
//! A session, in order:
//!
//! ```text
//! app    -> helper  Hello { version, nonce }        the nonce whose hash the
//!                                                   helper got on its command line
//! app    -> helper  Plan { plan, steps }            the approved plan and the
//!                                                   indices of its admin steps
//! helper -> app     Ready { steps }                 plan accepted (or Error)
//! app    -> helper  Run { index }                   } any number, one at a time,
//!                 | Undo { index, journal }         } each answered by
//! helper -> app     StepResult { index, ok, .. }    } one StepResult (or Error)
//! app    -> helper  Bye                             the helper exits
//! ```
//!
//! [`Frame::Error`] may come from the helper instead of any answer; the
//! session is over after it.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

use crate::plan::Plan;

/// The protocol version in [`Frame::Hello`]. A helper refuses any other.
pub const PROTOCOL_VERSION: u32 = 1;

/// The longest frame accepted or sent, in bytes (1 MB).
pub const MAX_FRAME: usize = 1024 * 1024;

/// One message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Frame {
    /// App -> helper, first: the protocol version and the nonce (64 hex
    /// characters) whose SHA-256 the helper received on its command line.
    Hello {
        /// [`PROTOCOL_VERSION`].
        version: u32,
        /// The 32-byte nonce, lower-case hex.
        nonce: String,
    },
    /// App -> helper, second: the approved plan and the indices of the
    /// steps the helper may run or undo (its admin steps).
    #[serde(rename_all = "camelCase")]
    Plan {
        /// The plan as stored (with its hash).
        plan: Box<Plan>,
        /// The steps the session may run or undo.
        steps: Vec<u32>,
    },
    /// Helper -> app: the plan passed every check; these steps may be sent.
    Ready {
        /// The accepted step indices.
        steps: Vec<u32>,
    },
    /// App -> helper: perform step `index`.
    Run {
        /// The step.
        index: u32,
    },
    /// App -> helper: undo step `index` from its journal data.
    Undo {
        /// The step.
        index: u32,
        /// What the step's `run` returned when it ran.
        journal: serde_json::Value,
    },
    /// Helper -> app: the result of one `Run` or `Undo`.
    #[serde(rename_all = "camelCase")]
    StepResult {
        /// The step.
        index: u32,
        /// Whether it worked.
        ok: bool,
        /// The journal data of a `Run` that worked (`null` otherwise).
        journal: serde_json::Value,
        /// Why it failed, as a sentence.
        error: Option<String>,
    },
    /// Either side: the session ends because of this (a readable sentence).
    Error {
        /// Why.
        message: String,
    },
    /// App -> helper: the session is over; the helper exits.
    Bye,
}

/// Why a frame could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The other side closed the pipe between frames.
    #[error("The connection was closed.")]
    Closed,
    /// The other side closed the pipe in the middle of a frame.
    #[error("The connection was closed in the middle of a message.")]
    Truncated,
    /// The frame is longer than [`MAX_FRAME`] (or empty).
    #[error("A message of {0} bytes is outside the allowed size.")]
    BadSize(usize),
    /// The frame is not a valid [`Frame`].
    #[error("A message could not be read: {0}")]
    Malformed(String),
    /// Nothing arrived in time.
    #[error("The other side did not answer in time.")]
    Timeout,
    /// The pipe failed.
    #[error("The connection failed: {0}")]
    Io(String),
}

impl From<io::Error> for FrameError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::TimedOut => Self::Timeout,
            io::ErrorKind::UnexpectedEof => Self::Truncated,
            _ => Self::Io(err.to_string()),
        }
    }
}

/// Writes `frame` to `out` and flushes it.
pub fn write_frame(out: &mut impl Write, frame: &Frame) -> Result<(), FrameError> {
    let body = serde_json::to_vec(frame).map_err(|err| FrameError::Malformed(err.to_string()))?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(FrameError::BadSize(body.len()));
    }
    let len = u32::try_from(body.len()).map_err(|_| FrameError::BadSize(body.len()))?;
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(&body);
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

/// Reads one frame from `input`.
pub fn read_frame(input: &mut impl Read) -> Result<Frame, FrameError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        match input.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Err(FrameError::Closed),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(FrameError::BadSize(len));
    }
    let mut body = vec![0u8; len];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|err| FrameError::Malformed(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(frame: &Frame) -> Vec<u8> {
        let mut out = Vec::new();
        write_frame(&mut out, frame).unwrap();
        out
    }

    fn raw(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn frames_round_trip() {
        let frames = [
            Frame::Hello {
                version: PROTOCOL_VERSION,
                nonce: "ab".repeat(32),
            },
            Frame::Plan {
                plan: Box::new(crate::elevated::tests::admin_plan()),
                steps: vec![0],
            },
            Frame::Ready { steps: vec![0, 2] },
            Frame::Run { index: 3 },
            Frame::Undo {
                index: 1,
                journal: json!({ "was": "running" }),
            },
            Frame::StepResult {
                index: 1,
                ok: true,
                journal: json!({ "x": 1 }),
                error: None,
            },
            Frame::StepResult {
                index: 1,
                ok: false,
                journal: serde_json::Value::Null,
                error: Some("No.".into()),
            },
            Frame::Error {
                message: "Stop.".into(),
            },
            Frame::Bye,
        ];
        let mut stream = Vec::new();
        for frame in &frames {
            stream.extend(encode(frame));
        }
        let mut input = stream.as_slice();
        for frame in &frames {
            assert_eq!(&read_frame(&mut input).unwrap(), frame);
        }
        assert_eq!(read_frame(&mut input), Err(FrameError::Closed));
    }

    #[test]
    fn the_wire_form_is_stable() {
        let bytes = encode(&Frame::Run { index: 7 });
        assert_eq!(&bytes[..4], &24u32.to_le_bytes());
        assert_eq!(&bytes[4..], br#"{"type":"run","index":7}"#);
    }

    #[test]
    fn truncated_frames_are_refused() {
        let bytes = encode(&Frame::Bye);
        for cut in 1..bytes.len() {
            let mut input = &bytes[..cut];
            assert_eq!(read_frame(&mut input), Err(FrameError::Truncated), "{cut}");
        }
    }

    #[test]
    fn oversize_and_empty_frames_are_refused() {
        let mut input: &[u8] = &((MAX_FRAME as u32) + 1).to_le_bytes();
        assert_eq!(
            read_frame(&mut input),
            Err(FrameError::BadSize(MAX_FRAME + 1))
        );
        let mut input: &[u8] = &u32::MAX.to_le_bytes();
        assert!(matches!(
            read_frame(&mut input),
            Err(FrameError::BadSize(_))
        ));
        let mut input: &[u8] = &0u32.to_le_bytes();
        assert_eq!(read_frame(&mut input), Err(FrameError::BadSize(0)));
        // Writing one is refused too, before anything is sent.
        let big = Frame::Error {
            message: "x".repeat(MAX_FRAME),
        };
        let mut out = Vec::new();
        assert!(matches!(
            write_frame(&mut out, &big),
            Err(FrameError::BadSize(_))
        ));
        assert!(out.is_empty());
    }

    #[test]
    fn malformed_frames_are_refused() {
        for body in [
            &b"not json"[..],
            br#"{"type":"launch","index":1}"#,
            br#"{"type":"run","index":1,"also":"this"}"#,
            br#"{"type":"run","index":-1}"#,
            br#"{"type":"run"}"#,
            br#"{"index":1}"#,
            b"\xff\xfe",
        ] {
            let bytes = raw(body);
            let mut input = bytes.as_slice();
            assert!(
                matches!(read_frame(&mut input), Err(FrameError::Malformed(_))),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn io_errors_map_to_readable_errors() {
        assert_eq!(
            FrameError::from(io::Error::from(io::ErrorKind::TimedOut)),
            FrameError::Timeout
        );
        assert_eq!(
            FrameError::from(io::Error::from(io::ErrorKind::UnexpectedEof)),
            FrameError::Truncated
        );
    }
}
