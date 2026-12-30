// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_debloat_state`: which catalog tweaks are in effect and which
//! removable apps are installed.
//!
//! Reads the registry and scheduled tasks ([`core_debloat::in_effect`]) and
//! lists the installed Appx packages ([`core_debloat::installed_apps`], a
//! read-only `Get-AppxPackage`). Nothing is applied.
//!
//! Catalog apps that are not installed are only counted: there is nothing
//! to do about them, and listing them would double the answer. The whole
//! catalog does not fit in 16 KB (ADR-015), so the lists take `limit` and
//! `category`, and the answer names the categories to ask for next.

use std::sync::Arc;

use core_model::{ChangeKind, DebloatItem, Privilege, Recommendation};
use serde::Serialize;

use super::args::Args;
use super::format::{LIST_BUDGET, cut, plural, take_within};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Tweaks and apps listed (each) when `limit` is not given.
const DEFAULT_LIMIT: usize = 50;
/// Most tweaks and apps listed (each), fewer when they don't fit in 16 KB.
const MAX_LIMIT: usize = 200;
/// Longest description kept.
const MAX_DESCRIPTION: usize = 160;
/// Bytes of JSON for the tweaks; the apps and categories get the rest.
const TWEAK_BUDGET: usize = LIST_BUDGET * 2 / 3;
/// Bytes of JSON for the installed apps.
const APP_BUDGET: usize = LIST_BUDGET - TWEAK_BUDGET;

/// The catalog's categories, sorted, each once.
fn categories_of(catalog: &[DebloatItem]) -> Vec<String> {
    let mut categories: Vec<String> = catalog.iter().map(|item| item.category.clone()).collect();
    categories.sort();
    categories.dedup();
    categories
}

/// `system_debloat_state`.
pub struct DebloatState {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl DebloatState {
    /// The tool over `source`. Reads the catalog once (built into the app)
    /// to list its categories in the schema.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        let categories = categories_of(&source.debloat_catalog());
        Self {
            spec: read_spec(
                "system_debloat_state",
                "Debloat state",
                "The app's debloat catalog with the live state of this PC: tweaks (registry \
                 values, scheduled tasks) and whether each is in effect, and the removable \
                 bundled apps that are installed. Nothing is changed. The catalog is long: the \
                 lists are cut at `limit` and to keep the answer under 16 KB (`truncated`); \
                 ask for one `category` at a time to see the rest. Descriptions only with \
                 `includeDescriptions`.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "category": {
                            "type": "string",
                            "enum": categories,
                            "description": "Only the tweaks and apps of this catalog category."
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_LIMIT,
                            "default": DEFAULT_LIMIT,
                            "description": "Most tweaks, and most apps, to return."
                        },
                        "includeDescriptions": {
                            "type": "boolean",
                            "default": false,
                            "description": "Also return each tweak's description (a longer answer)."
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
    /// The category asked for, if any.
    category: Option<String>,
    tweaks: Vec<Tweak>,
    /// Tweaks in the catalog (in the category, if one was asked for).
    tweaks_total: usize,
    tweaks_in_effect: usize,
    /// Catalog apps that are installed and could be removed; null when the
    /// installed apps could not be listed.
    removable_apps_installed: Option<Vec<App>>,
    /// Installed removable apps, listed or not; null when unknown.
    removable_apps_total: Option<usize>,
    /// Apps in the catalog (in the category), installed or not.
    apps_in_catalog: usize,
    /// Whether a list was cut; ask by `category` to see the rest.
    truncated: bool,
    /// Every category of the catalog, for `category`.
    categories: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Tweak {
    id: String,
    name: String,
    category: String,
    /// Only with `includeDescriptions`.
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    kind: ChangeKind,
    recommendation: Recommendation,
    needs_admin: bool,
    windows11_only: bool,
    in_effect: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct App {
    id: String,
    name: String,
    recommendation: Recommendation,
    needs_admin: bool,
}

impl Tool for DebloatState {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["category", "limit", "includeDescriptions"])?;
        let wanted = args.text("category", 100)?;
        let limit = args.limit("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
        let descriptions = args.flag("includeDescriptions", false)?;
        ctx.check_cancelled()?;
        let catalog = self.source.debloat_catalog();
        let categories = categories_of(&catalog);
        // Checked against the catalog itself; any case is accepted.
        let category = match wanted {
            Some(wanted) => Some(
                categories
                    .iter()
                    .find(|known| known.eq_ignore_ascii_case(&wanted))
                    .cloned()
                    .ok_or_else(|| {
                        ToolError::InvalidArgs(format!(
                            "\"category\" must be one of {} (got \"{}\").",
                            categories.join(", "),
                            cut(&wanted, 40)
                        ))
                    })?,
            ),
            None => None,
        };
        let active = self.source.debloat_in_effect();
        ctx.check_cancelled()?;
        let installed = self.source.installed_apps();
        ctx.check_cancelled()?;

        let (apps, tweaks): (Vec<_>, Vec<_>) = catalog
            .iter()
            .filter(|item| category.as_ref().is_none_or(|c| &item.category == c))
            .partition(|item| item.kind == ChangeKind::Appx);
        let in_effect = tweaks
            .iter()
            .filter(|item| active.contains(&item.id))
            .count();
        let installed_apps: Option<Vec<&&DebloatItem>> = installed.as_ref().map(|list| {
            apps.iter()
                .filter(|item| core_debloat::app_installed(&item.target, list))
                .collect()
        });
        let removable_total = installed_apps.as_ref().map(Vec::len);
        let removable = installed_apps.map(|found| {
            take_within(
                found.into_iter().map(|item| App {
                    // Ids are what a later apply tool takes; never cut them.
                    id: item.id.clone(),
                    name: cut(&item.name, 120),
                    recommendation: item.recommendation,
                    needs_admin: item.privilege == Privilege::Elevated,
                }),
                limit,
                APP_BUDGET,
            )
        });
        let listed = take_within(
            tweaks.iter().map(|item| Tweak {
                id: item.id.clone(),
                name: cut(&item.name, 120),
                category: cut(&item.category, 60),
                description: descriptions.then(|| cut(&item.description, MAX_DESCRIPTION)),
                kind: item.kind,
                recommendation: item.recommendation,
                needs_admin: item.privilege == Privilege::Elevated,
                windows11_only: item.windows11_only,
                in_effect: active.contains(&item.id),
            }),
            limit,
            TWEAK_BUDGET,
        );
        let apps_cut = match (&removable, removable_total) {
            (Some(list), Some(total)) => list.len() < total,
            _ => false,
        };
        let truncated = listed.len() < tweaks.len() || apps_cut;

        let apps_text = match removable_total {
            Some(count) => format!(
                "{} installed",
                plural(count, "removable app is", "removable apps are")
            ),
            None => "the installed apps could not be listed".to_owned(),
        };
        let mut summary = format!(
            "{in_effect} of {} in effect; {apps_text}",
            plural(tweaks.len(), "tweak", "tweaks")
        );
        if let Some(category) = &category {
            summary = format!("{}: {summary}", cut(category, 60));
        }
        if truncated {
            summary.push_str(&format!(
                "; showing {} tweaks and {} apps, ask by category for the rest",
                listed.len(),
                removable.as_ref().map_or(0, Vec::len)
            ));
        }
        summary.push('.');
        let data = Data {
            category,
            tweaks: listed,
            tweaks_total: tweaks.len(),
            tweaks_in_effect: in_effect,
            removable_apps_installed: removable,
            removable_apps_total: removable_total,
            apps_in_catalog: apps.len(),
            truncated,
            categories: categories.iter().map(|c| cut(c, 60)).collect(),
        };
        done(summary, data)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::super::format::MAX_OUTPUT;
    use super::*;
    use serde_json::json;

    fn call_with(fake: Fake, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match DebloatState::new(Arc::new(fake)).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    fn call(fake: Fake) -> crate::ToolResult {
        call_with(fake, json!({})).unwrap()
    }

    /// 400 tweaks in four categories and 300 installed apps.
    fn big() -> Fake {
        let mut catalog: Vec<DebloatItem> = (0..400)
            .map(|i| {
                let mut item = fake::item(
                    &format!("tweak-{i}"),
                    ChangeKind::Registry,
                    "HKCU",
                    Privilege::Standard,
                );
                item.category = format!("Category {}", i % 4);
                item.name = format!("A fairly long tweak name number {i}");
                item.description = "d".repeat(500);
                item
            })
            .collect();
        catalog.extend((0..300).map(|i| {
            fake::item(
                &format!("app-{i}"),
                ChangeKind::Appx,
                &format!("Vendor.App{i}"),
                Privilege::Standard,
            )
        }));
        Fake {
            catalog,
            installed: Some((0..300).map(|i| format!("vendor.app{i}x")).collect()),
            ..Fake::default()
        }
    }

    #[test]
    fn tweaks_have_their_state_and_installed_apps_are_listed() {
        let result = call(Fake::default());
        assert_eq!(
            result.summary,
            "1 of 2 tweaks in effect; 1 removable app is installed."
        );
        let tweaks = result.data["tweaks"].as_array().unwrap();
        assert_eq!(tweaks.len(), 2);
        assert_eq!(tweaks[0]["id"], "telemetry");
        assert_eq!(tweaks[0]["inEffect"], true);
        assert_eq!(tweaks[0]["kind"], "registry");
        assert_eq!(tweaks[1]["inEffect"], false);
        assert_eq!(tweaks[1]["kind"], "scheduledTask");
        assert_eq!(tweaks[1]["needsAdmin"], true);
        let apps = result.data["removableAppsInstalled"].as_array().unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0]["id"], "solitaire");
        assert_eq!(result.data["removableAppsTotal"], 1);
        assert_eq!(result.data["appsInCatalog"], 2);
        assert_eq!(result.data["tweaksTotal"], 2);
        assert_eq!(result.data["truncated"], false);
        assert_eq!(
            result.data["categories"],
            json!(["Bundled apps", "Privacy"])
        );
        assert!(result.data["category"].is_null());
    }

    #[test]
    fn unknown_installed_apps_claim_nothing() {
        let result = call(Fake {
            installed: None,
            ..Fake::default()
        });
        assert_eq!(
            result.summary,
            "1 of 2 tweaks in effect; the installed apps could not be listed."
        );
        assert!(result.data["removableAppsInstalled"].is_null());
        assert!(result.data["removableAppsTotal"].is_null());
    }

    #[test]
    fn category_filters_tweaks_and_apps() {
        let result = call_with(Fake::default(), json!({ "category": "bundled APPS" })).unwrap();
        assert_eq!(result.data["category"], "Bundled apps");
        assert_eq!(result.data["tweaks"].as_array().unwrap().len(), 0);
        assert_eq!(result.data["appsInCatalog"], 2);
        assert_eq!(result.data["removableAppsTotal"], 1);
        assert_eq!(
            result.summary,
            "Bundled apps: 0 of 0 tweaks in effect; 1 removable app is installed."
        );
        let result = call_with(Fake::default(), json!({ "category": "Privacy" })).unwrap();
        assert_eq!(result.data["tweaksTotal"], 2);
        assert_eq!(result.data["appsInCatalog"], 0);
        assert_eq!(result.data["removableAppsTotal"], 0);
    }

    #[test]
    fn category_is_checked_against_the_catalog() {
        let error = call_with(Fake::default(), json!({ "category": "Kernel" })).unwrap_err();
        assert_eq!(
            error.to_string(),
            "The arguments are not valid: \"category\" must be one of Bundled apps, Privacy \
             (got \"Kernel\")."
        );
        let tool = DebloatState::new(Arc::new(Fake::default()));
        assert_eq!(
            tool.spec().input_schema["properties"]["category"]["enum"],
            json!(["Bundled apps", "Privacy"])
        );
    }

    #[test]
    fn descriptions_only_when_asked() {
        assert!(
            call(Fake::default()).data["tweaks"][0]
                .get("description")
                .is_none()
        );
        let args = json!({ "includeDescriptions": true });
        let result = call_with(Fake::default(), args).unwrap();
        assert_eq!(result.data["tweaks"][0]["description"], "Does telemetry.");
        let error =
            call_with(Fake::default(), json!({ "includeDescriptions": "yes" })).unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn limit_applies_to_tweaks_and_apps() {
        let result = call_with(big(), json!({ "limit": 3 })).unwrap();
        assert_eq!(result.data["tweaks"].as_array().unwrap().len(), 3);
        assert_eq!(
            result.data["removableAppsInstalled"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(result.data["truncated"], true);
        // Counts still cover the whole catalog.
        assert_eq!(result.data["tweaksTotal"], 400);
        assert_eq!(result.data["removableAppsTotal"], 300);
        assert!(
            result.summary.ends_with("ask by category for the rest."),
            "{}",
            result.summary
        );
        for bad in [json!({ "limit": 0 }), json!({ "limit": 201 })] {
            assert!(matches!(
                call_with(big(), bad),
                Err(ToolError::InvalidArgs(_))
            ));
        }
    }

    #[test]
    fn every_answer_fits_in_16_kb() {
        for args in [
            json!({}),
            json!({ "limit": MAX_LIMIT }),
            json!({ "limit": MAX_LIMIT, "includeDescriptions": true }),
            json!({ "category": "Category 1", "limit": MAX_LIMIT, "includeDescriptions": true }),
        ] {
            let result = call_with(big(), args.clone()).unwrap();
            let size = result.data.to_string().len() + result.summary.len();
            assert!(size < MAX_OUTPUT, "{args}: {size} bytes");
            assert_eq!(result.data["truncated"], true, "{args}");
        }
    }
}
