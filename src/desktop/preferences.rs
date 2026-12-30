use std::{fs, io, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{config, platform};

const FILE: &str = "desktop.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Preferences {
    pub close_to_tray: bool,
    pub launch: LaunchProfile,
}
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct LaunchProfile {
    pub clients: Vec<(crate::config::Client, Option<super::api::ClientDraft>)>,
    pub models: super::api::ModelSelection,
    pub default_model: Option<super::api::ModelKey>,
    pub reasoning: Vec<super::api::ModelReasoning>,
}

// On macOS closing the window hides the app by default.
#[allow(clippy::derivable_impls)]
impl Default for Preferences {
    fn default() -> Self {
        Self {
            close_to_tray: cfg!(target_os = "macos"),
            launch: LaunchProfile::default(),
        }
    }
}

impl Preferences {
    pub fn load(dir: &Path) -> Result<Self> {
        match fs::read(dir.join(FILE)) {
            Ok(bytes) => {
                Ok(serde_json::from_slice(&bytes).context("桌面设置 desktop.json 无法解析")?)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("无法读取桌面设置 desktop.json"),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        platform::init_dir(dir)?;
        config::save(&dir.join(FILE), self).context("无法保存桌面设置 desktop.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_profile_round_trips_and_legacy_settings_have_no_profile() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        platform::init_dir(&dir)?;
        fs::write(dir.join(FILE), r#"{"close_to_tray":true}"#)?;
        let mut prefs = Preferences::load(&dir)?;
        assert!(prefs.launch.clients.is_empty());
        assert!(prefs.launch.models.is_empty());
        assert!(prefs.launch.default_model.is_none());
        prefs.launch.clients = vec![(
            crate::config::Client::Codex,
            Some(("custom/config.toml".into(), "model-alias".into())),
        )];
        prefs
            .launch
            .models
            .insert(("upstream".into(), "model".into()));
        prefs.launch.default_model = Some(("upstream".into(), "model".into()));
        prefs
            .launch
            .reasoning
            .push(super::super::api::ModelReasoning {
                key: ("upstream".into(), "model".into()),
                limit: 32000,
                effort: "low".into(),
            });
        prefs.save(&dir)?;
        let saved = Preferences::load(&dir)?;
        assert!(saved.close_to_tray);
        assert_eq!(saved.launch.clients, prefs.launch.clients);
        assert_eq!(saved.launch.models, prefs.launch.models);
        assert_eq!(saved.launch.default_model, prefs.launch.default_model);
        assert_eq!(saved.launch.reasoning, prefs.launch.reasoning);
        Ok(())
    }

    #[test]
    fn tray_preference_defaults_by_platform_and_round_trips() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        assert_eq!(
            Preferences::load(&dir)?.close_to_tray,
            cfg!(target_os = "macos")
        );
        platform::init_dir(&dir)?;
        fs::write(dir.join(FILE), "{}")?;
        assert_eq!(
            Preferences::load(&dir)?.close_to_tray,
            cfg!(target_os = "macos")
        );
        for close_to_tray in [true, false] {
            Preferences {
                close_to_tray,
                ..Preferences::default()
            }
            .save(&dir)?;
            assert_eq!(Preferences::load(&dir)?.close_to_tray, close_to_tray);
        }
        Ok(())
    }
}
