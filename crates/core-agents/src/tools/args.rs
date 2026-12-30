// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Strict argument parsing for the tools (`system`, `projects`, `shell`).
//!
//! Arguments come from a model and are untrusted: anything not in the
//! tool's schema is refused with a readable sentence instead of being
//! ignored, so a typo (`sort_by` for `sortBy`) is noticed.

use serde_json::{Map, Value};

use crate::error::ToolError;

/// Longest argument name quoted back in an error message.
const MAX_QUOTED: usize = 40;

/// A tool's named arguments, checked against the names it accepts.
#[derive(Debug)]
pub(crate) struct Args {
    map: Map<String, Value>,
}

impl Args {
    /// Parses `value` (an object, or `null` for none) and refuses every name
    /// not in `allowed`.
    pub fn parse(value: Value, allowed: &[&str]) -> Result<Self, ToolError> {
        let map = match value {
            Value::Null => Map::new(),
            Value::Object(map) => map,
            other => {
                return Err(invalid(format!(
                    "expected an object of named arguments, got {}.",
                    kind(&other)
                )));
            }
        };
        if let Some(name) = map.keys().find(|name| !allowed.contains(&name.as_str())) {
            let takes = if allowed.is_empty() {
                "this tool takes no arguments".to_owned()
            } else {
                format!("this tool takes: {}", allowed.join(", "))
            };
            return Err(invalid(format!(
                "unknown argument \"{}\"; {takes}.",
                quoted(name)
            )));
        }
        Ok(Self { map })
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.map.get(name).filter(|value| !value.is_null())
    }

    /// Whether `name` was given (and is not `null`).
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// A list of distinct non-empty texts of at most `max_chars` each, at
    /// least one and at most `max_items`; `None` when absent.
    pub fn text_list(
        &self,
        name: &str,
        max_items: usize,
        max_chars: usize,
    ) -> Result<Option<Vec<String>>, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let items = value.as_array().ok_or_else(|| {
            invalid(format!(
                "\"{name}\" must be a list of texts, got {}.",
                kind(value)
            ))
        })?;
        if items.is_empty() || items.len() > max_items {
            return Err(invalid(format!(
                "\"{name}\" must list from 1 to {max_items} items."
            )));
        }
        let mut out: Vec<String> = Vec::with_capacity(items.len());
        for item in items {
            let text = item
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.chars().count() <= max_chars)
                .ok_or_else(|| {
                    invalid(format!(
                        "\"{name}\" has {}, which is not a text of 1 to {max_chars} characters.",
                        short(item)
                    ))
                })?;
            if out.iter().any(|seen| seen == text) {
                return Err(invalid(format!(
                    "\"{name}\" lists \"{}\" twice.",
                    quoted(text)
                )));
            }
            out.push(text.to_owned());
        }
        Ok(Some(out))
    }

    /// A whole number from 1 to `max`, or `default` when absent.
    pub fn limit(&self, name: &str, default: usize, max: usize) -> Result<usize, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        let bad = || {
            invalid(format!(
                "\"{name}\" must be a whole number from 1 to {max} (got {}).",
                short(value)
            ))
        };
        let number = value.as_u64().ok_or_else(bad)?;
        match usize::try_from(number) {
            Ok(number) if (1..=max).contains(&number) => Ok(number),
            _ => Err(bad()),
        }
    }

    /// `true` or `false`, or `default` when absent.
    pub fn flag(&self, name: &str, default: bool) -> Result<bool, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        value.as_bool().ok_or_else(|| {
            invalid(format!(
                "\"{name}\" must be true or false, got {}.",
                kind(value)
            ))
        })
    }

    /// A non-empty text of at most `max_chars` characters, trimmed.
    pub fn text(&self, name: &str, max_chars: usize) -> Result<Option<String>, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let text = value
            .as_str()
            .ok_or_else(|| invalid(format!("\"{name}\" must be a text, got {}.", kind(value))))?
            .trim();
        if text.is_empty() {
            return Err(invalid(format!("\"{name}\" must not be empty.")));
        }
        if text.chars().count() > max_chars {
            return Err(invalid(format!(
                "\"{name}\" must be at most {max_chars} characters long."
            )));
        }
        Ok(Some(text.to_owned()))
    }

    /// One of `choices`, or `default` when absent.
    pub fn choice(
        &self,
        name: &str,
        choices: &[&'static str],
        default: &'static str,
    ) -> Result<&'static str, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        value
            .as_str()
            .and_then(|text| choices.iter().find(|choice| **choice == text).copied())
            .ok_or_else(|| {
                invalid(format!(
                    "\"{name}\" must be one of {} (got {}).",
                    choices.join(", "),
                    short(value)
                ))
            })
    }

    /// A list of distinct texts, each one of `choices`; `None` when absent.
    pub fn choice_list(
        &self,
        name: &str,
        choices: &[&'static str],
    ) -> Result<Option<Vec<&'static str>>, ToolError> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let items = value.as_array().ok_or_else(|| {
            invalid(format!(
                "\"{name}\" must be a list of texts, got {}.",
                kind(value)
            ))
        })?;
        if items.is_empty() {
            return Err(invalid(format!(
                "\"{name}\" must name at least one item; leave it out for all."
            )));
        }
        let mut picked: Vec<&'static str> = Vec::new();
        for item in items {
            let choice = item
                .as_str()
                .and_then(|text| choices.iter().find(|choice| **choice == text).copied())
                .ok_or_else(|| {
                    invalid(format!(
                        "\"{name}\" has {}, which is not one of {}.",
                        short(item),
                        choices.join(", ")
                    ))
                })?;
            if picked.contains(&choice) {
                return Err(invalid(format!("\"{name}\" lists \"{choice}\" twice.")));
            }
            picked.push(choice);
        }
        Ok(Some(picked))
    }
}

fn invalid(message: String) -> ToolError {
    ToolError::InvalidArgs(message)
}

/// The JSON type of `value`, for messages.
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "nothing",
        Value::Bool(_) => "true or false",
        Value::Number(_) => "a number",
        Value::String(_) => "a text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// `value` as short JSON, for messages (model input is quoted, not trusted).
fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > MAX_QUOTED {
        format!("{}...", text.chars().take(MAX_QUOTED).collect::<String>())
    } else {
        text
    }
}

fn quoted(name: &str) -> String {
    if name.chars().count() > MAX_QUOTED {
        format!("{}...", name.chars().take(MAX_QUOTED).collect::<String>())
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(result: Result<impl std::fmt::Debug, ToolError>) -> String {
        result.unwrap_err().to_string()
    }

    #[test]
    fn null_and_empty_object_mean_no_arguments() {
        assert!(Args::parse(Value::Null, &[]).is_ok());
        assert!(Args::parse(json!({}), &[]).is_ok());
    }

    #[test]
    fn refuses_non_objects_and_unknown_names() {
        let error = message(Args::parse(json!([1]), &["limit"]));
        assert!(error.contains("got a list"), "{error}");
        let error = message(Args::parse(
            json!({ "sort_by": "cpu" }),
            &["sortBy", "limit"],
        ));
        assert_eq!(
            error,
            "The arguments are not valid: unknown argument \"sort_by\"; this tool takes: sortBy, limit."
        );
        let error = message(Args::parse(json!({ "x": 1 }), &[]));
        assert!(error.contains("takes no arguments"), "{error}");
        let long = "a".repeat(500);
        let error = message(Args::parse(json!({ long: 1 }), &[]));
        assert!(error.len() < 200, "{error}");
    }

    #[test]
    fn limits_are_whole_numbers_in_range() {
        let args = |value: Value| Args::parse(json!({ "limit": value }), &["limit"]).unwrap();
        assert_eq!(
            Args::parse(json!({}), &["limit"])
                .unwrap()
                .limit("limit", 25, 200)
                .unwrap(),
            25
        );
        assert_eq!(args(json!(null)).limit("limit", 25, 200).unwrap(), 25);
        assert_eq!(args(json!(1)).limit("limit", 25, 200).unwrap(), 1);
        assert_eq!(args(json!(200)).limit("limit", 25, 200).unwrap(), 200);
        for bad in [
            json!(0),
            json!(201),
            json!(-3),
            json!(2.5),
            json!("10"),
            json!(true),
        ] {
            let error = message(args(bad.clone()).limit("limit", 25, 200));
            assert!(error.contains("from 1 to 200"), "{bad}: {error}");
        }
    }

    #[test]
    fn texts_are_trimmed_non_empty_and_bounded() {
        let args = |value: Value| Args::parse(json!({ "filter": value }), &["filter"]).unwrap();
        assert_eq!(
            args(json!("  xbox "))
                .text("filter", 10)
                .unwrap()
                .as_deref(),
            Some("xbox")
        );
        assert!(message(args(json!("   ")).text("filter", 10)).contains("must not be empty"));
        assert!(message(args(json!("x".repeat(11))).text("filter", 10)).contains("at most 10"));
        assert!(message(args(json!(5)).text("filter", 10)).contains("must be a text"));
    }

    #[test]
    fn flags_are_booleans() {
        let args = |value: Value| Args::parse(json!({ "f": value }), &["f"]).unwrap();
        assert!(args(json!(true)).flag("f", false).unwrap());
        assert!(args(json!(null)).flag("f", true).unwrap());
        assert!(message(args(json!("yes")).flag("f", false)).contains("true or false"));
    }

    #[test]
    fn choices_are_exact() {
        let args = |value: Value| Args::parse(json!({ "sortBy": value }), &["sortBy"]).unwrap();
        let choices = ["cpu", "memory"];
        assert_eq!(
            args(json!("memory"))
                .choice("sortBy", &choices, "cpu")
                .unwrap(),
            "memory"
        );
        assert_eq!(
            args(json!(null)).choice("sortBy", &choices, "cpu").unwrap(),
            "cpu"
        );
        let error = message(args(json!("CPU")).choice("sortBy", &choices, "cpu"));
        assert!(error.contains("one of cpu, memory"), "{error}");
    }

    #[test]
    fn choice_lists_are_distinct_known_items() {
        let args = |value: Value| Args::parse(json!({ "c": value }), &["c"]).unwrap();
        let choices = ["a", "b"];
        assert_eq!(
            args(json!(["b", "a"])).choice_list("c", &choices).unwrap(),
            Some(vec!["b", "a"])
        );
        assert_eq!(args(json!(null)).choice_list("c", &choices).unwrap(), None);
        assert!(message(args(json!([])).choice_list("c", &choices)).contains("at least one"));
        assert!(message(args(json!(["a", "a"])).choice_list("c", &choices)).contains("twice"));
        assert!(message(args(json!(["z"])).choice_list("c", &choices)).contains("not one of a, b"));
        assert!(message(args(json!("a")).choice_list("c", &choices)).contains("list of texts"));
    }
}
