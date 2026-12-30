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
//! to do about them, and listing them would double the answer.

use std::sync::Arc;

use core_model::{ChangeKind, Privilege, Recommendation};
use serde::Serialize;

use super::args::Args;
use super::format::{cut, plural};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most tweaks listed.
const MAX_TWEAKS: usize = 300;
/// Most installed apps listed.
const MAX_APPS: usize = 300;
/// Longest description kept.
const MAX_DESCRIPTION: usize = 160;

/// `system_debloat_state`.
pub struct DebloatState {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl DebloatState {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_debloat_state",
                "Debloat state",
                "The app's debloat catalog with the live state of this PC: every tweak \
                 (registry values, scheduled tasks) and whether it is in effect, and the \
                 removable bundled apps that are installed. Nothing is changed. Descriptions \
                 are left out unless `includeDescriptions` is true, to keep the answer short.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "includeDescriptions": {
                            "type": "boolean",
                            "default": false,
                            "description": "Also return each tweak's description (a much longer answer)."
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
    tweaks: Vec<Tweak>,
    tweaks_total: usize,
    tweaks_in_effect: usize,
    /// Catalog apps that are installed and could be removed; null when the
    /// installed apps could not be listed.
    removable_apps_installed: Option<Vec<App>>,
    /// Apps in the catalog, installed or not.
    apps_in_catalog: usize,
    truncated: bool,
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
        let args = Args::parse(args, &["includeDescriptions"])?;
        let descriptions = args.flag("includeDescriptions", false)?;
        ctx.check_cancelled()?;
        let catalog = self.source.debloat_catalog();
        let active = self.source.debloat_in_effect();
        ctx.check_cancelled()?;
        let installed = self.source.installed_apps();
        ctx.check_cancelled()?;

        let (apps, tweaks): (Vec<_>, Vec<_>) = catalog
            .iter()
            .partition(|item| item.kind == ChangeKind::Appx);
        let in_effect = tweaks
            .iter()
            .filter(|item| active.contains(&item.id))
            .count();
        let removable: Option<Vec<App>> = installed.as_ref().map(|list| {
            apps.iter()
                .filter(|item| core_debloat::app_installed(&item.target, list))
                .map(|item| App {
                    // Ids are what a later apply tool takes; never cut them.
                    id: item.id.clone(),
                    name: cut(&item.name, 120),
                    recommendation: item.recommendation,
                    needs_admin: item.privilege == Privilege::Elevated,
                })
                .collect()
        });
        let removable_count = removable.as_ref().map(Vec::len);
        let truncated = tweaks.len() > MAX_TWEAKS || removable_count.is_some_and(|n| n > MAX_APPS);
        let data = Data {
            tweaks: tweaks
                .iter()
                .take(MAX_TWEAKS)
                .map(|item| Tweak {
                    id: item.id.clone(),
                    name: cut(&item.name, 120),
                    category: cut(&item.category, 60),
                    description: descriptions.then(|| cut(&item.description, MAX_DESCRIPTION)),
                    kind: item.kind,
                    recommendation: item.recommendation,
                    needs_admin: item.privilege == Privilege::Elevated,
                    windows11_only: item.windows11_only,
                    in_effect: active.contains(&item.id),
                })
                .collect(),
            tweaks_total: tweaks.len(),
            tweaks_in_effect: in_effect,
            removable_apps_installed: removable.map(|mut list| {
                list.truncate(MAX_APPS);
                list
            }),
            apps_in_catalog: apps.len(),
            truncated,
        };
        let apps = match removable_count {
            Some(count) => format!(
                "{} installed",
                plural(count, "removable app is", "removable apps are")
            ),
            None => "the installed apps could not be listed".to_owned(),
        };
        let summary = format!(
            "{in_effect} of {} in effect; {apps}.",
            plural(tweaks.len(), "tweak", "tweaks")
        );
        done(summary, data)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;

    fn call_with(fake: Fake, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match DebloatState::new(Arc::new(fake)).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    fn call(fake: Fake) -> crate::ToolResult {
        call_with(fake, serde_json::json!({})).unwrap()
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
        assert_eq!(result.data["appsInCatalog"], 2);
        assert_eq!(result.data["tweaksTotal"], 2);
        assert_eq!(result.data["truncated"], false);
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
    }

    #[test]
    fn descriptions_only_when_asked() {
        assert!(
            call(Fake::default()).data["tweaks"][0]
                .get("description")
                .is_none()
        );
        let args = serde_json::json!({ "includeDescriptions": true });
        let result = call_with(Fake::default(), args).unwrap();
        assert_eq!(result.data["tweaks"][0]["description"], "Does telemetry.");
        let error = call_with(
            Fake::default(),
            serde_json::json!({ "includeDescriptions": "yes" }),
        )
        .unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn the_catalog_is_bounded() {
        let catalog = (0..600)
            .map(|i| {
                fake::item(
                    &format!("t{i}"),
                    ChangeKind::Registry,
                    "HKCU",
                    Privilege::Standard,
                )
            })
            .collect();
        let result = call(Fake {
            catalog,
            ..Fake::default()
        });
        assert_eq!(result.data["tweaks"].as_array().unwrap().len(), MAX_TWEAKS);
        assert_eq!(result.data["truncated"], true);
        // Counts still cover the whole catalog.
        assert_eq!(result.data["tweaksTotal"], 600);
    }
}
