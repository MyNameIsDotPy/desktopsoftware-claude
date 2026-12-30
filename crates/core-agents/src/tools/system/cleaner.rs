// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_cleaner_scan`: what each cleaner category would free.
//!
//! Uses the cleaner's dry run ([`core_cleaner::plan`]), which only walks
//! the category's folders; nothing is cleaned (`execute` is never called).
//! File paths are not returned: only counts and sizes.

use std::sync::Arc;

use core_model::CleanTarget;
use serde::Serialize;

use super::args::Args;
use super::format::{bytes, cut, plural};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most running apps named per category.
const MAX_APPS: usize = 10;

/// The category ids agents use: the cleaner's own slugs.
fn slugs() -> Vec<&'static str> {
    CleanTarget::ALL
        .iter()
        .map(|target| target.slug())
        .collect()
}

/// `system_cleaner_scan`.
pub struct CleanerScan {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl CleanerScan {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_cleaner_scan",
                "Cleaner scan",
                "What each cleaner category (temporary files, browser caches, Recycle Bin...) \
                 would free, as a dry run: bytes and file count, the running apps that lock its \
                 files, and whether cleaning it needs administrator rights. Nothing is cleaned. \
                 Scanning every category can take a while; `categories` limits it.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "categories": {
                            "type": "array",
                            "items": { "type": "string", "enum": slugs() },
                            "minItems": 1,
                            "uniqueItems": true,
                            "description": "Only these categories (all when left out)."
                        }
                    },
                    "additionalProperties": false
                }),
            ),
            source,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    categories: Vec<Category>,
    total_bytes: u64,
    /// Whether the app runs as administrator.
    elevated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Category {
    id: &'static str,
    label: &'static str,
    bytes: u64,
    files: usize,
    /// Files left out (too recent, locked, links...).
    skipped: usize,
    /// Running apps that lock files here; close them first.
    running_apps: Vec<String>,
    /// Cleaning it needs administrator rights.
    needs_admin: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
}

impl Tool for CleanerScan {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["categories"])?;
        let picked = args.choice_list("categories", &slugs())?;
        let targets: Vec<CleanTarget> = match picked {
            Some(picked) => picked
                .iter()
                .filter_map(|slug| CleanTarget::ALL.into_iter().find(|t| t.slug() == *slug))
                .collect(),
            None => CleanTarget::ALL.to_vec(),
        };
        let elevated = self.source.is_elevated();
        let mut categories = Vec::with_capacity(targets.len());
        for target in targets {
            ctx.check_cancelled()?;
            let plan = self.source.clean_plan(target);
            let needs_admin = target.requires_admin();
            categories.push(Category {
                id: target.slug(),
                label: target.label(),
                bytes: plan.total_bytes,
                files: plan.files.len(),
                skipped: plan.skipped.len(),
                running_apps: plan
                    .running_apps
                    .iter()
                    .take(MAX_APPS)
                    .map(|app| cut(app, 60))
                    .collect(),
                needs_admin,
                note: (needs_admin && !elevated).then_some(
                    "Needs administrator rights to clean; without them the scan may miss files.",
                ),
            });
        }
        ctx.check_cancelled()?;
        let total_bytes = categories.iter().map(|category| category.bytes).sum();
        let summary = summary(&categories, total_bytes);
        done(
            summary,
            Data {
                categories,
                total_bytes,
                elevated,
            },
        )
    }
}

fn summary(categories: &[Category], total: u64) -> String {
    let mut summary = format!(
        "{} could free {}",
        plural(categories.len(), "category", "categories"),
        bytes(total)
    );
    if let Some(largest) = categories
        .iter()
        .filter(|category| category.bytes > 0)
        .max_by_key(|category| category.bytes)
    {
        summary.push_str(&format!(
            " (largest: {}, {})",
            largest.label,
            bytes(largest.bytes)
        ));
    }
    let blocked = categories
        .iter()
        .filter(|category| !category.running_apps.is_empty())
        .count();
    if blocked > 0 {
        summary.push_str(&format!(
            "; {} locked by running apps",
            plural(blocked, "category is", "categories are")
        ));
    }
    let admin = categories
        .iter()
        .filter(|category| category.needs_admin)
        .count();
    if admin > 0 {
        summary.push_str(&format!(
            "; {} administrator rights",
            plural(admin, "needs", "need")
        ));
    }
    summary.push('.');
    summary
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;
    use serde_json::json;

    fn call(fake: &Arc<Fake>, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match CleanerScan::new(fake.clone()).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn scans_every_category_by_default() {
        let fake = Arc::new(Fake::default());
        let result = call(&fake, json!({})).unwrap();
        assert_eq!(fake.planned.lock().unwrap().as_slice(), CleanTarget::ALL);
        let categories = result.data["categories"].as_array().unwrap();
        assert_eq!(categories.len(), CleanTarget::ALL.len());
        assert_eq!(result.data["totalBytes"], 5_300);
        let temp = &categories[0];
        assert_eq!(temp["id"], "user-temp");
        assert_eq!(temp["bytes"], 300);
        assert_eq!(temp["files"], 2);
        assert_eq!(temp["needsAdmin"], false);
        assert!(temp.get("note").is_none());
        // No file paths go back to the model.
        assert!(!result.data.to_string().contains("C:\\\\Temp"));
        assert_eq!(
            result.summary,
            "17 categories could free 5.2 KB (largest: Google Chrome cache, 4.9 KB); \
             1 category is locked by running apps; 5 need administrator rights."
        );
    }

    #[test]
    fn admin_categories_carry_a_note_when_not_elevated() {
        let fake = Arc::new(Fake::default());
        let result = call(
            &fake,
            json!({ "categories": ["windows-temp", "chrome-cache"] }),
        )
        .unwrap();
        assert_eq!(
            fake.planned.lock().unwrap().as_slice(),
            [CleanTarget::WindowsTemp, CleanTarget::ChromeCache]
        );
        let categories = result.data["categories"].as_array().unwrap();
        assert_eq!(categories[0]["needsAdmin"], true);
        assert!(
            categories[0]["note"]
                .as_str()
                .unwrap()
                .contains("administrator")
        );
        assert_eq!(categories[1]["runningApps"][0], "chrome.exe");

        let elevated = Arc::new(Fake {
            elevated: true,
            ..Fake::default()
        });
        let result = call(&elevated, json!({ "categories": ["windows-temp"] })).unwrap();
        assert!(result.data["categories"][0].get("note").is_none());
        assert_eq!(result.data["elevated"], true);
    }

    #[test]
    fn unknown_or_repeated_categories_are_refused() {
        let fake = Arc::new(Fake::default());
        for args in [
            json!({ "categories": ["system32"] }),
            json!({ "categories": ["user-temp", "user-temp"] }),
            json!({ "categories": [] }),
            json!({ "categories": "user-temp" }),
        ] {
            let error = call(&fake, args.clone()).unwrap_err();
            assert!(
                matches!(error, ToolError::InvalidArgs(_)),
                "{args}: {error}"
            );
        }
        assert!(fake.planned.lock().unwrap().is_empty());
    }

    #[test]
    fn schema_lists_every_category() {
        let tool = CleanerScan::new(Arc::new(Fake::default()));
        let items = &tool.spec().input_schema["properties"]["categories"]["items"]["enum"];
        assert_eq!(items.as_array().unwrap().len(), CleanTarget::ALL.len());
    }

    #[test]
    fn nothing_to_free_is_said_plainly() {
        let fake = Arc::new(Fake {
            plans: Vec::new(),
            ..Fake::default()
        });
        let result = call(&fake, json!({ "categories": ["user-temp"] })).unwrap();
        assert_eq!(result.summary, "1 category could free 0 B.");
    }
}
