// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! User settings persisted as JSON under the per-user config directory.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::Manager;

/// Settings shared between the Rust backend and the TypeScript frontend.
/// Field names are camelCase on the wire to match the frontend models.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    /// Accent palette id (`midnight` is the mint palette).
    pub theme: String,
    /// `light`, `dark` or `system`.
    pub mode: String,
    /// `off`, `subtle`, `normal` or `vivid`.
    pub glass_intensity: String,
    /// `full`, `reduced` or `off`.
    pub motion_level: String,
    /// Native window backdrop: `mica`, `acrylic` or `none`.
    pub backdrop: String,
    /// Show a Windows toast when a job finishes while the app is unfocused.
    pub desktop_notifications: bool,
    /// Closing the window hides it to the notification area instead of quitting.
    pub close_to_tray: bool,
    /// `stable`, `beta` or `off`.
    pub update_channel: String,
    /// Check GitHub for a new version a few seconds after launch.
    pub auto_check_updates: bool,
    /// A version the user chose to skip ("Skip this version").
    pub skipped_version: String,
    /// Superseded by `motion_level`; read once for migration, never written.
    #[serde(skip_serializing)]
    pub reduce_motion: bool,
    /// Superseded by `glass_intensity`; read once for migration, never written.
    #[serde(skip_serializing)]
    pub glass_blur: bool,
    pub auto_hide_sidebar: bool,
    pub sidebar_collapsed: bool,
    pub metrics_interval_ms: u32,
    pub network_unit: String,
    pub start_minimized: bool,
    pub start_with_windows: bool,
    pub always_start_as_admin: bool,
    pub log_level: String,
    /// AI agents: allowed folders and the MCP server (`docs/agents/`).
    pub agents: AgentSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "midnight".to_owned(),
            mode: "light".to_owned(),
            glass_intensity: "normal".to_owned(),
            motion_level: "full".to_owned(),
            backdrop: "mica".to_owned(),
            desktop_notifications: true,
            close_to_tray: true,
            update_channel: "stable".to_owned(),
            auto_check_updates: true,
            skipped_version: String::new(),
            reduce_motion: false,
            glass_blur: true,
            auto_hide_sidebar: true,
            sidebar_collapsed: false,
            metrics_interval_ms: 1000,
            network_unit: "bytes".to_owned(),
            start_minimized: false,
            start_with_windows: false,
            always_start_as_admin: false,
            log_level: "info".to_owned(),
            agents: AgentSettings::default(),
        }
    }
}

impl AppSettings {
    /// Folds the legacy boolean toggles into their v2 replacements.
    fn migrated(mut self) -> Self {
        if self.reduce_motion {
            self.motion_level = "reduced".to_owned();
            self.reduce_motion = false;
        }
        if !self.glass_blur {
            self.glass_intensity = "off".to_owned();
            self.glass_blur = true;
        }
        self.agents = self.agents.sanitized();
        self
    }
}

/// The MCP server's default port (ADR-002).
pub const AGENTS_DEFAULT_PORT: u16 = core_agents::mcp::DEFAULT_PORT;
/// The lowest port the MCP server may be set to (no privileged ports).
pub const AGENTS_MIN_PORT: u16 = 1024;
/// How long an agent's change waits for the user by default, in minutes
/// (ADR-005).
pub const AGENTS_DEFAULT_WAIT_MINUTES: u32 = 10;
/// The longest wait that can be set, in minutes.
pub const AGENTS_MAX_WAIT_MINUTES: u32 = 60;

/// One folder agents may use, as stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentRoot {
    /// The folder: absolute, normalised by the path policy.
    pub path: String,
    /// `read` or `readWrite`.
    pub access: core_agents::Access,
}

/// The `agents` object of the settings.
///
/// Reading is lenient per field: one value that doesn't fit falls back to
/// its default instead of resetting the whole object (and with it the
/// user's folders), and a stored root that can't be read is left out.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    /// The allowed folders. `None` until the app first starts the agents
    /// engine, which then stores the defaults (Downloads, Desktop,
    /// Documents) so the user sees them. Changed only through
    /// `agents_roots_set`, which checks every folder.
    pub roots: Option<Vec<AgentRoot>>,
    /// The first port the MCP server tries (1024-65535).
    pub mcp_port: u16,
    /// How long an interactive agent's change waits for Allow (1-60).
    pub approval_wait_minutes: u32,
    /// Whether the MCP server runs.
    pub enabled: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            roots: None,
            mcp_port: AGENTS_DEFAULT_PORT,
            approval_wait_minutes: AGENTS_DEFAULT_WAIT_MINUTES,
            enabled: true,
        }
    }
}

impl AgentSettings {
    /// Values a hand-edited file may hold outside their range go back to
    /// their defaults.
    fn sanitized(mut self) -> Self {
        if self.mcp_port < AGENTS_MIN_PORT {
            self.mcp_port = AGENTS_DEFAULT_PORT;
        }
        if !(1..=AGENTS_MAX_WAIT_MINUTES).contains(&self.approval_wait_minutes) {
            self.approval_wait_minutes = AGENTS_DEFAULT_WAIT_MINUTES;
        }
        self
    }
}

/// One field of a JSON object, if it is there and fits `T`.
fn lenient_field<T: serde::de::DeserializeOwned>(
    map: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Option<T> {
    map.get(name)
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

impl<'de> Deserialize<'de> for AgentSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde_json::Value;
        let Value::Object(map) = Value::deserialize(deserializer)? else {
            return Ok(Self::default());
        };
        let mut settings = Self::default();
        if let Some(Value::Array(items)) = map.get("roots") {
            settings.roots = Some(
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value(item.clone()).ok())
                    .collect(),
            );
        }
        if let Some(port) = lenient_field(&map, "mcpPort") {
            settings.mcp_port = port;
        }
        if let Some(wait) = lenient_field(&map, "approvalWaitMinutes") {
            settings.approval_wait_minutes = wait;
        }
        if let Some(enabled) = lenient_field(&map, "enabled") {
            settings.enabled = enabled;
        }
        Ok(settings.sanitized())
    }
}

/// A change to the `agents` object. The folders are not part of it: they
/// change only through `agents_roots_set`, which checks each one, so a
/// `roots` value sent here is ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSettingsPatch {
    pub mcp_port: Option<u16>,
    pub approval_wait_minutes: Option<u32>,
    pub enabled: Option<bool>,
}

impl AgentSettingsPatch {
    fn validate(&self) -> Result<(), SettingsError> {
        if let Some(port) = self.mcp_port
            && port < AGENTS_MIN_PORT
        {
            return Err(SettingsError::Invalid {
                field: "agents.mcpPort",
                value: port.to_string(),
            });
        }
        if let Some(wait) = self.approval_wait_minutes
            && !(1..=AGENTS_MAX_WAIT_MINUTES).contains(&wait)
        {
            return Err(SettingsError::Invalid {
                field: "agents.approvalWaitMinutes",
                value: wait.to_string(),
            });
        }
        Ok(())
    }

    fn apply(&self, settings: &mut AgentSettings) {
        if let Some(port) = self.mcp_port {
            settings.mcp_port = port;
        }
        if let Some(wait) = self.approval_wait_minutes {
            settings.approval_wait_minutes = wait;
        }
        if let Some(enabled) = self.enabled {
            settings.enabled = enabled;
        }
    }
}

/// Thread-safe settings store managed by Tauri.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    inner: Mutex<AppSettings>,
}

impl SettingsStore {
    /// Loads settings from disk, falling back to defaults if missing or invalid.
    pub fn load(app: &tauri::AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let path = settings_path(app);
        let settings = crate::store::read_settings::<AppSettings>(&path).migrated();
        Ok(Self {
            path,
            inner: Mutex::new(settings),
        })
    }

    pub fn get(&self) -> AppSettings {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Merges non-`None` fields, persists, and returns the new settings.
    pub fn update(&self, patch: SettingsPatch) -> Result<AppSettings, SettingsError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        patch.validate()?;
        let mut next = guard.clone();
        patch.apply(&mut next);
        // What isn't saved isn't in effect either.
        crate::store::write(&self.path, &next)?;
        *guard = next;
        Ok(guard.clone())
    }

    /// Stores the agents' folders, already checked by the path policy
    /// (`agents_roots_set`, and the defaults at first start).
    pub fn set_agent_roots(&self, roots: Vec<AgentRoot>) -> Result<AppSettings, SettingsError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = guard.clone();
        next.agents.roots = Some(roots);
        crate::store::write(&self.path, &next)?;
        *guard = next;
        Ok(guard.clone())
    }

    /// A store on `path` holding `settings`, for tests.
    #[cfg(test)]
    pub(crate) fn for_tests(path: PathBuf, settings: AppSettings) -> Self {
        Self {
            path,
            inner: Mutex::new(settings),
        }
    }
}

/// Partial update: only provided fields change.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    pub theme: Option<String>,
    pub mode: Option<String>,
    pub glass_intensity: Option<String>,
    pub motion_level: Option<String>,
    pub backdrop: Option<String>,
    pub desktop_notifications: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub update_channel: Option<String>,
    pub auto_check_updates: Option<bool>,
    pub skipped_version: Option<String>,
    pub auto_hide_sidebar: Option<bool>,
    pub sidebar_collapsed: Option<bool>,
    pub metrics_interval_ms: Option<u32>,
    pub network_unit: Option<String>,
    pub start_minimized: Option<bool>,
    pub start_with_windows: Option<bool>,
    pub always_start_as_admin: Option<bool>,
    pub log_level: Option<String>,
    pub agents: Option<AgentSettingsPatch>,
}

const THEMES: &[&str] = &[
    "midnight", "blue", "violet", "cyan", "ember", "lime", "amber",
];
const MODES: &[&str] = &["light", "dark", "system"];
const GLASS: &[&str] = &["off", "subtle", "normal", "vivid"];
const MOTION: &[&str] = &["full", "reduced", "off"];
const BACKDROPS: &[&str] = &["mica", "acrylic", "glass", "none"];
const CHANNELS: &[&str] = &["stable", "beta", "off"];

impl SettingsPatch {
    /// Rejects values the frontend could never offer, so a bad patch can't
    /// leave the UI in a state with no matching CSS.
    fn validate(&self) -> Result<(), SettingsError> {
        fn check(
            field: &'static str,
            value: Option<&String>,
            allowed: &[&str],
        ) -> Result<(), SettingsError> {
            match value {
                Some(value) if !allowed.contains(&value.as_str()) => Err(SettingsError::Invalid {
                    field,
                    value: value.clone(),
                }),
                _ => Ok(()),
            }
        }
        check("theme", self.theme.as_ref(), THEMES)?;
        check("mode", self.mode.as_ref(), MODES)?;
        check("glassIntensity", self.glass_intensity.as_ref(), GLASS)?;
        check("motionLevel", self.motion_level.as_ref(), MOTION)?;
        check("backdrop", self.backdrop.as_ref(), BACKDROPS)?;
        check("updateChannel", self.update_channel.as_ref(), CHANNELS)?;
        if let Some(agents) = &self.agents {
            agents.validate()?;
        }
        Ok(())
    }

    fn apply(&self, settings: &mut AppSettings) {
        macro_rules! set {
            ($field:ident) => {
                if let Some(value) = &self.$field {
                    settings.$field = value.clone();
                }
            };
        }
        set!(theme);
        set!(mode);
        set!(glass_intensity);
        set!(motion_level);
        set!(backdrop);
        set!(desktop_notifications);
        set!(close_to_tray);
        set!(update_channel);
        set!(auto_check_updates);
        set!(skipped_version);
        set!(auto_hide_sidebar);
        set!(sidebar_collapsed);
        set!(metrics_interval_ms);
        set!(network_unit);
        set!(start_minimized);
        set!(start_with_windows);
        set!(always_start_as_admin);
        set!(log_level);
        if let Some(agents) = &self.agents {
            agents.apply(&mut settings.agents);
        }
    }
}

/// Error returned by settings operations.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("failed to write settings: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to serialise settings: {0}")]
    Serialise(#[from] serde_json::Error),
    #[error("invalid value \"{value}\" for setting {field}")]
    Invalid { field: &'static str, value: String },
}

/// Whether the saved settings ask to always start elevated. Read straight
/// from the file before Tauri starts (no AppHandle yet), using the same path:
/// `data\settings.json` when portable, else `%APPDATA%\<identifier>`.
pub fn always_start_as_admin_saved() -> bool {
    saved_settings_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<AppSettings>(&text).ok())
        .is_some_and(|settings| settings.always_start_as_admin)
}

/// The settings file, before there is an app to ask: the same file as
/// `settings_path` (`data\settings.json` when portable, else
/// `%APPDATA%\<identifier>\settings.json`, Tauri's config dir).
pub fn saved_settings_path() -> Option<PathBuf> {
    saved_data_dir().map(|data| data.join("settings.json"))
}

/// The same folder as [`crate::data_dir`], before there is an app to ask.
pub fn saved_data_dir() -> Option<PathBuf> {
    match crate::portable_root() {
        Some(root) => Some(root.join("data")),
        None => Some(PathBuf::from(std::env::var_os("APPDATA")?).join(IDENTIFIER)),
    }
}

/// The bundle identifier (tauri.conf.json); Tauri's config dir is named after it.
const IDENTIFIER: &str = "com.rafatahmed210907.windowsallinoneutility";

fn settings_path(app: &tauri::AppHandle) -> PathBuf {
    if let Some(root) = crate::portable_root() {
        return root.join("data").join("settings.json");
    }
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("windows-all-in-one-utility"))
        .join("settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_stable() {
        let settings = AppSettings::default();
        assert_eq!(settings.theme, "midnight");
        assert_eq!(settings.mode, "light");
        assert_eq!(settings.backdrop, "mica");
        assert!(settings.close_to_tray);
        assert_eq!(settings.metrics_interval_ms, 1000);
        assert!(!settings.start_with_windows);
    }

    #[test]
    fn patch_applies_only_provided_fields() {
        let mut settings = AppSettings::default();
        SettingsPatch {
            theme: Some("violet".into()),
            ..Default::default()
        }
        .apply(&mut settings);
        assert_eq!(settings.theme, "violet");
        assert_eq!(settings.metrics_interval_ms, 1000);
    }

    #[test]
    fn settings_round_trip_as_json() {
        let original = AppSettings {
            theme: "ember".into(),
            motion_level: "reduced".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&original).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn legacy_toggles_migrate_to_v2_fields() {
        let legacy: AppSettings =
            serde_json::from_str(r#"{"theme":"violet","reduceMotion":true,"glassBlur":false}"#)
                .unwrap();
        let settings = legacy.migrated();
        assert_eq!(settings.motion_level, "reduced");
        assert_eq!(settings.glass_intensity, "off");
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains("reduceMotion"));
        assert!(!json.contains("glassBlur"));
    }

    #[test]
    fn invalid_enum_values_are_rejected() {
        let patch = SettingsPatch {
            backdrop: Some("rainbow".into()),
            ..Default::default()
        };
        assert!(patch.validate().is_err());
        let ok = SettingsPatch {
            mode: Some("dark".into()),
            ..Default::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn agents_defaults() {
        let agents = AppSettings::default().agents;
        assert_eq!(agents.roots, None);
        assert_eq!(agents.mcp_port, 47615);
        assert_eq!(agents.approval_wait_minutes, 10);
        assert!(agents.enabled);
        let json = serde_json::to_value(&agents).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"roots": null, "mcpPort": 47615, "approvalWaitMinutes": 10, "enabled": true})
        );
    }

    #[test]
    fn old_settings_without_agents_still_load() {
        let old: AppSettings =
            serde_json::from_str(r#"{"theme":"violet","closeToTray":false}"#).unwrap();
        let old = old.migrated();
        assert_eq!(old.theme, "violet");
        assert!(!old.close_to_tray);
        assert_eq!(old.agents, AgentSettings::default());
    }

    #[test]
    fn old_settings_file_loads_through_the_store() {
        let folder =
            std::env::temp_dir().join(format!("app-settings-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("settings.json");
        std::fs::write(&file, r#"{"theme":"ember","logLevel":"debug"}"#).unwrap();
        let settings = crate::store::read_settings::<AppSettings>(&file).migrated();
        assert_eq!(settings.theme, "ember");
        assert_eq!(settings.agents, AgentSettings::default());
        assert!(!folder.join("settings.json.bad").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn agents_round_trip_with_roots() {
        let original = AppSettings {
            agents: AgentSettings {
                roots: Some(vec![AgentRoot {
                    path: r"C:\Users\me\Downloads".into(),
                    access: core_agents::Access::ReadWrite,
                }]),
                mcp_port: 50000,
                approval_wait_minutes: 5,
                enabled: false,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&original).unwrap();
        assert!(json.contains(r#""access":"readWrite""#));
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn one_bad_agents_value_keeps_the_rest() {
        let settings: AppSettings = serde_json::from_str(
            r#"{"agents":{"roots":[{"path":"C:\\A","access":"read"},{"path":5},{"path":"C:\\B","access":"all"}],"mcpPort":"x","approvalWaitMinutes":3,"enabled":false}}"#,
        )
        .unwrap();
        let agents = settings.agents;
        assert_eq!(
            agents.roots,
            Some(vec![AgentRoot {
                path: r"C:\A".into(),
                access: core_agents::Access::Read
            }])
        );
        assert_eq!(agents.mcp_port, 47615);
        assert_eq!(agents.approval_wait_minutes, 3);
        assert!(!agents.enabled);
    }

    #[test]
    fn out_of_range_agents_values_fall_back_on_load() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"agents":{"mcpPort":80,"approvalWaitMinutes":0}}"#).unwrap();
        assert_eq!(settings.agents.mcp_port, 47615);
        assert_eq!(settings.agents.approval_wait_minutes, 10);
        let settings: AppSettings =
            serde_json::from_str(r#"{"agents":{"approvalWaitMinutes":61}}"#).unwrap();
        assert_eq!(settings.agents.approval_wait_minutes, 10);
        let settings: AppSettings = serde_json::from_str(r#"{"agents":[]}"#).unwrap();
        assert_eq!(settings.agents, AgentSettings::default());
    }

    #[test]
    fn agents_patch_is_validated() {
        let patch = |port: Option<u16>, wait: Option<u32>| SettingsPatch {
            agents: Some(AgentSettingsPatch {
                mcp_port: port,
                approval_wait_minutes: wait,
                enabled: None,
            }),
            ..Default::default()
        };
        assert!(patch(Some(1023), None).validate().is_err());
        assert!(patch(Some(0), None).validate().is_err());
        assert!(patch(Some(1024), None).validate().is_ok());
        assert!(patch(Some(65535), None).validate().is_ok());
        assert!(patch(None, Some(0)).validate().is_err());
        assert!(patch(None, Some(61)).validate().is_err());
        assert!(patch(None, Some(1)).validate().is_ok());
        assert!(patch(None, Some(60)).validate().is_ok());
    }

    #[test]
    fn agents_patch_never_changes_roots() {
        let patch: SettingsPatch = serde_json::from_str(
            r#"{"agents":{"roots":[{"path":"C:\\Windows","access":"readWrite"}],"enabled":false,"mcpPort":50001}}"#,
        )
        .unwrap();
        patch.validate().unwrap();
        let mut settings = AppSettings::default();
        patch.apply(&mut settings);
        assert_eq!(settings.agents.roots, None);
        assert!(!settings.agents.enabled);
        assert_eq!(settings.agents.mcp_port, 50001);
        assert_eq!(settings.agents.approval_wait_minutes, 10);
    }

    #[test]
    fn agent_roots_are_stored() {
        let folder =
            std::env::temp_dir().join(format!("app-settings-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = folder.join("settings.json");
        let store = SettingsStore::for_tests(file.clone(), AppSettings::default());
        let roots = vec![AgentRoot {
            path: r"D:\Work".into(),
            access: core_agents::Access::Read,
        }];
        store.set_agent_roots(roots.clone()).unwrap();
        assert_eq!(store.get().agents.roots, Some(roots.clone()));
        let saved = crate::store::read_settings::<AppSettings>(&file);
        assert_eq!(saved.agents.roots, Some(roots));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
