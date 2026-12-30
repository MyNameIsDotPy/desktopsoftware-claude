// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Plans: what a Change or Command tool proposes, and the stored form the
//! user approves (ADR-004).
//!
//! A tool returns a [`PlanDraft`]; the engine turns it into a [`Plan`] with
//! an id, the caller, the tool's name and arguments, timestamps and a
//! content hash. A stored plan is immutable: approval refers to its id *and*
//! hash, so the plan that runs is the plan the user saw.
//!
//! A [`Step`] has a string `kind` (e.g. `"files.move"`) and JSON `params`, so
//! every tool module owns its typed parameters and its
//! [`StepHandler`](crate::StepHandler) without a shared enum.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ToolError;
use crate::fingerprint::Fingerprint;
use crate::ids::PlanId;
use crate::tool::{Risk, Source};

/// How long a plan may wait in Pending: 24 hours, in milliseconds.
pub const PLAN_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// Prefix of the hashed text, so the hash format can change later.
const HASH_DOMAIN: &str = "core-agents/plan/v1\n";

/// One operation of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// Position in the plan, from 0, in order.
    pub index: u32,
    /// The operation kind, `<module>.<operation>` (e.g. `"files.move"`);
    /// a [`StepHandler`](crate::StepHandler) with this kind runs it.
    pub kind: String,
    /// The operation's parameters; their shape belongs to the kind's handler.
    pub params: serde_json::Value,
    /// What the step does, as one sentence for the approval dialog.
    pub describe: String,
    /// The step's risk.
    pub risk: Risk,
    /// Whether the step can be undone.
    pub undoable: bool,
}

/// Whether a plan can be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Undoable {
    /// Every step can be undone.
    Yes,
    /// Some steps can be undone.
    Partly,
    /// Nothing can be undone (e.g. commands).
    No,
}

impl Undoable {
    /// The value that describes `steps`: `Yes` when all are undoable (and
    /// there is at least one), `No` when none is, `Partly` otherwise.
    pub fn from_steps(steps: &[Step]) -> Self {
        let undoable = steps.iter().filter(|s| s.undoable).count();
        if undoable == 0 {
            Self::No
        } else if undoable == steps.len() {
            Self::Yes
        } else {
            Self::Partly
        }
    }
}

/// What a Change or Command tool proposes. Building it must not change the
/// system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDraft {
    /// A human summary ("Move 38 files from Downloads into 5 folders").
    pub summary: String,
    /// The operations, in order.
    pub steps: Vec<Step>,
    /// The state of every path the plan touches, re-checked before each
    /// step.
    pub fingerprints: Vec<Fingerprint>,
    /// Whether any step needs administrator rights.
    pub needs_admin: bool,
    /// Whether the plan can be undone.
    pub undoable: Undoable,
}

impl PlanDraft {
    /// The highest risk of the steps (`Low` for an empty plan).
    pub fn risk(&self) -> Risk {
        self.steps.iter().map(|s| s.risk).max().unwrap_or(Risk::Low)
    }
}

/// A stored plan, as the user approves it. Immutable once stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// The plan's id.
    pub id: PlanId,
    /// Who asked for it.
    pub source: Source,
    /// The tool that built it.
    pub tool: String,
    /// The arguments the tool was called with.
    pub args: serde_json::Value,
    /// A human summary.
    pub summary: String,
    /// The operations, in order.
    pub steps: Vec<Step>,
    /// The state of every path the plan touches.
    pub fingerprints: Vec<Fingerprint>,
    /// Whether any step needs administrator rights.
    pub needs_admin: bool,
    /// Whether the plan can be undone.
    pub undoable: Undoable,
    /// When it was made, in milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// When it expires if not decided ([`PLAN_TTL_MS`] after creation).
    pub expires_ms: i64,
    /// SHA-256 (lower-case hex) of every other field, see
    /// [`Plan::compute_hash`].
    pub hash: String,
}

/// The hashed fields: everything but `hash`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hashed<'a> {
    id: &'a PlanId,
    source: &'a Source,
    tool: &'a str,
    args: &'a serde_json::Value,
    summary: &'a str,
    steps: &'a [Step],
    fingerprints: &'a [Fingerprint],
    needs_admin: bool,
    undoable: Undoable,
    created_ms: i64,
    expires_ms: i64,
}

impl Plan {
    /// Stores `draft` as a new plan with a fresh id, made at `now_ms`,
    /// expiring 24 h later, with its hash. Fails if the plan cannot be
    /// serialised for hashing (see [`Plan::compute_hash`]).
    pub fn new(
        draft: PlanDraft,
        source: Source,
        tool: &str,
        args: serde_json::Value,
        now_ms: i64,
    ) -> Result<Self, ToolError> {
        let mut plan = Self {
            id: PlanId::new(),
            source,
            tool: tool.to_string(),
            args,
            summary: draft.summary,
            steps: draft.steps,
            fingerprints: draft.fingerprints,
            needs_admin: draft.needs_admin,
            undoable: draft.undoable,
            created_ms: now_ms,
            expires_ms: now_ms.saturating_add(PLAN_TTL_MS),
            hash: String::new(),
        };
        plan.hash = plan.compute_hash()?;
        Ok(plan)
    }

    /// SHA-256 over a canonical serialisation of every field but `hash`:
    /// JSON with object keys sorted and no whitespace, so the hash does not
    /// depend on key order or on serde_json's map features.
    ///
    /// Serialisation can fail (e.g. a path that is not valid Unicode), and
    /// then there is no hash: a fallback value would make different plans
    /// hash alike.
    pub fn compute_hash(&self) -> Result<String, ToolError> {
        let hashed = Hashed {
            id: &self.id,
            source: &self.source,
            tool: &self.tool,
            args: &self.args,
            summary: &self.summary,
            steps: &self.steps,
            fingerprints: &self.fingerprints,
            needs_admin: self.needs_admin,
            undoable: self.undoable,
            created_ms: self.created_ms,
            expires_ms: self.expires_ms,
        };
        let value = serde_json::to_value(&hashed).map_err(|err| {
            ToolError::Failed(format!(
                "The plan could not be prepared for approval: {err}."
            ))
        })?;
        let mut text = String::from(HASH_DOMAIN);
        canonical_json(&value, &mut text);
        let digest = Sha256::digest(text.as_bytes());
        Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Whether the stored hash still matches the content. Fails closed: a
    /// plan whose hash cannot be computed does not match.
    pub fn hash_matches(&self) -> bool {
        self.compute_hash().is_ok_and(|hash| hash == self.hash)
    }

    /// Whether the plan has expired at `now_ms`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }

    /// The highest risk of the steps (`Low` for an empty plan).
    pub fn risk(&self) -> Risk {
        self.steps.iter().map(|s| s.risk).max().unwrap_or(Risk::Low)
    }
}

/// Writes `value` as JSON with object keys sorted and no whitespace.
fn canonical_json(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical_json(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn step(index: u32, to: &str) -> Step {
        Step {
            index,
            kind: "files.move".into(),
            params: json!({ "from": "a.txt", "to": to }),
            describe: format!("Move a.txt to {to}"),
            risk: Risk::Medium,
            undoable: true,
        }
    }

    fn plan() -> Plan {
        let draft = PlanDraft {
            summary: "Move one file".into(),
            steps: vec![step(0, "b.txt")],
            fingerprints: vec![],
            needs_admin: false,
            undoable: Undoable::Yes,
        };
        Plan::new(
            draft,
            Source::External {
                client: "test".into(),
            },
            "files_move",
            json!({ "b": 1, "a": 2 }),
            1_000,
        )
        .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn unhashable_plan_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        // A lone surrogate: a valid Windows path that is not valid Unicode.
        let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&[0xD800]));
        let draft = PlanDraft {
            summary: "Odd path".into(),
            steps: vec![step(0, "b.txt")],
            fingerprints: vec![Fingerprint {
                path,
                exists: true,
                is_dir: false,
                size: 1,
                modified_ms: 1,
            }],
            needs_admin: false,
            undoable: Undoable::Yes,
        };
        let source = Source::External {
            client: "test".into(),
        };
        assert!(Plan::new(draft, source, "files_move", Value::Null, 0).is_err());
    }

    #[test]
    fn hash_is_stable() {
        let p = plan();
        assert_eq!(p.hash.len(), 64);
        assert!(p.hash_matches());
        assert_eq!(p.compute_hash(), p.compute_hash());
        // Survives a round trip through the stored form.
        let back: Plan = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back.hash_matches());
        assert_eq!(back.hash, p.hash);
    }

    #[test]
    fn hash_ignores_key_order() {
        let mut p = plan();
        let before = p.compute_hash();
        p.args = json!({ "a": 2, "b": 1 });
        assert_eq!(p.compute_hash(), before);
    }

    #[test]
    fn hash_changes_when_a_step_changes() {
        let mut p = plan();
        p.steps[0] = step(0, "c.txt");
        assert!(!p.hash_matches());
        let mut q = plan();
        q.steps[0].risk = Risk::High;
        assert!(!q.hash_matches());
    }

    #[test]
    fn expires_after_24_hours() {
        let p = plan();
        assert_eq!(p.expires_ms, 1_000 + PLAN_TTL_MS);
        assert!(!p.is_expired(1_000 + PLAN_TTL_MS - 1));
        assert!(p.is_expired(1_000 + PLAN_TTL_MS));
    }

    #[test]
    fn undoable_from_steps() {
        let mut a = step(0, "x");
        let b = step(1, "y");
        assert_eq!(Undoable::from_steps(&[]), Undoable::No);
        assert_eq!(Undoable::from_steps(&[a.clone(), b.clone()]), Undoable::Yes);
        a.undoable = false;
        assert_eq!(Undoable::from_steps(&[a.clone(), b]), Undoable::Partly);
        assert_eq!(Undoable::from_steps(&[a]), Undoable::No);
    }

    #[test]
    fn canonical_json_sorts_nested_keys() {
        let mut out = String::new();
        canonical_json(
            &json!({ "z": [ { "b": 1, "a": "\"q\"" } ], "a": null }),
            &mut out,
        );
        assert_eq!(out, r#"{"a":null,"z":[{"a":"\"q\"","b":1}]}"#);
    }
}
