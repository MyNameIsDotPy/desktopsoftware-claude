// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Random ids for runs and plans.
//!
//! Ids are random version 4 UUIDs in their hyphenated lower-case string form
//! (e.g. `0f8fad5b-d9cb-469f-a165-70867728950e`). They are unguessable, so a
//! plan id an agent sees cannot be used to guess other plans, and they are
//! validated when parsed, so text from an agent or the store that is not an
//! id never becomes one.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A string that is not a valid id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{0}\" is not a valid id.")]
pub struct IdError(pub String);

fn parse_uuid(raw: &str) -> Result<String, IdError> {
    let parsed = uuid::Uuid::parse_str(raw).map_err(|_| IdError(raw.to_string()))?;
    let canonical = parsed.hyphenated().to_string();
    // Only the canonical form is accepted, so one id has one spelling.
    if canonical == raw {
        Ok(canonical)
    } else {
        Err(IdError(raw.to_string()))
    }
}

macro_rules! random_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// A new random id.
            pub fn new() -> Self {
                Self(uuid::Uuid::new_v4().hyphenated().to_string())
            }

            /// Parses an id from its string form; only canonical
            /// lower-case hyphenated UUIDs are accepted.
            pub fn parse(raw: &str) -> Result<Self, IdError> {
                parse_uuid(raw).map(Self)
            }

            /// The string form.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(raw: String) -> Result<Self, IdError> {
                Self::parse(&raw)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
    };
}

random_id!(
    /// The id of one agent run (a conversation started by the app).
    RunId
);

random_id!(
    /// The id of one stored plan; approval refers to it (with the hash).
    PlanId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_ids_are_unique_and_parse_back() {
        let a = PlanId::new();
        let b = PlanId::new();
        assert_ne!(a, b);
        assert_eq!(PlanId::parse(a.as_str()).unwrap(), a);
    }

    #[test]
    fn invalid_ids_are_refused() {
        assert!(RunId::parse("").is_err());
        assert!(RunId::parse("../../etc").is_err());
        let upper = RunId::new().as_str().to_uppercase();
        assert!(RunId::parse(&upper).is_err());
        let json = serde_json::json!("not-an-id");
        assert!(serde_json::from_value::<PlanId>(json).is_err());
    }

    #[test]
    fn serialises_as_plain_string() {
        let id = RunId::new();
        let json = serde_json::to_value(&id).unwrap();
        assert_eq!(json, serde_json::json!(id.as_str()));
        assert_eq!(serde_json::from_value::<RunId>(json).unwrap(), id);
    }
}
