use crate::config::{self, Config};
use crate::hooks::HookSource;
use crate::preclude::ConfigError;

use super::ServiceContext;

impl ServiceContext {
    pub async fn save_config(&self, config: &Config) -> Result<(), ConfigError> {
        config::set_config_keeping_definitions(config)
    }

    pub fn edit_preferences(&self, edits: config::ConfigEdits) -> anyhow::Result<Config> {
        let device = crate::device::get_current_device_id();
        config::edit_config(|current| edits.apply(current, device)).map(|(_, saved)| saved)
    }

    pub fn select_quick_game(&self, key: Option<String>) -> anyhow::Result<Config> {
        config::edit_config(|current| {
            if let Some(id) = &key {
                anyhow::ensure!(
                    current.games.iter().any(|g| &g.storage_key == id),
                    "Game no longer exists"
                );
            }
            current.quick_action.quick_action_game_id = key;
            Ok(())
        })
        .map(|(_, saved)| saved)
    }

    pub async fn reset_settings(&self) -> anyhow::Result<Config> {
        config::edit_config(|current| {
            let cloud = current.settings.cloud_settings.clone();
            current.settings = Config::default().settings;
            current.settings.cloud_settings = cloud;
            Ok(())
        })
        .map(|(_, saved)| saved)
    }

    pub fn restore_config_backup(&self, index: usize) -> Result<Config, ConfigError> {
        config::backup::restore(index)
    }

    pub async fn fire_config_saved(&self, config: Config, source: HookSource) {
        self.pipeline()
            .fire_config_saved(&crate::hooks::ConfigSavedCtx { config, source })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::{
        ConfigTestStateGuard, activate_cloud_namespace_v2, get_config, set_config_local,
    };
    use crate::hooks::HookPipeline;

    const LIBRARY_ID: &str = "11111111-1111-4111-8111-111111111111";

    fn connected_config() -> (Config, ConfigTestStateGuard) {
        let config = Config {
            games: serde_json::from_value(serde_json::json!([
                {"name": "First", "storage_key": "first", "save_paths": []},
                {"name": "Second", "storage_key": "second", "save_paths": []}
            ]))
            .unwrap(),
            ..Config::default()
        };
        let guard = ConfigTestStateGuard::replace_with(&config).unwrap();
        set_config_local(&config).unwrap();
        let (library, profile, _) = crate::config::cloud_bootstrap_inputs().unwrap();
        activate_cloud_namespace_v2(&library, &profile, LIBRARY_ID).unwrap();
        (config, guard)
    }

    #[test]
    fn a_stale_settings_save_cannot_redefine_connected_games() {
        let _config_lock = crate::config::lock_config_test_file();
        let (config, _state) = connected_config();
        let service = ServiceContext::new(Arc::new(HookPipeline::new(vec![])));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let mut stale = config.clone();
        stale.games[0].name = "Stale rename".into();
        stale.games.remove(1);
        stale.settings.locale = "zh_SIMPLIFIED".into();
        runtime.block_on(service.save_config(&stale)).unwrap();

        let saved = get_config().unwrap();
        assert_eq!(saved.settings.locale, "zh_SIMPLIFIED");
        let names = saved
            .games
            .iter()
            .map(|game| game.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["First", "Second"]);
        let (_, _, state) = crate::config::cloud_bootstrap_inputs().unwrap();
        assert!(state.pending_game_metadata.is_empty());
    }

    #[test]
    fn per_device_fields_of_connected_games_still_save() {
        let _config_lock = crate::config::lock_config_test_file();
        let (config, _state) = connected_config();
        let service = ServiceContext::new(Arc::new(HookPipeline::new(vec![])));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let mut edited = config.clone();
        edited.games[0].game_paths.insert(
            crate::device::get_current_device_id().clone(),
            "D:/Games/first.exe".into(),
        );
        runtime.block_on(service.save_config(&edited)).unwrap();

        let saved = get_config().unwrap();
        assert_eq!(
            saved.games[0]
                .game_paths
                .get(crate::device::get_current_device_id())
                .map(String::as_str),
            Some("D:/Games/first.exe")
        );
    }

    #[test]
    fn settings_edits_preserve_new_local_games_and_timers() {
        let _lock = crate::config::lock_config_test_file();
        let mut initial = Config::default();
        let _state = ConfigTestStateGuard::replace_with(&initial).unwrap();
        set_config_local(&initial).unwrap();
        let mut stale = initial.clone();
        initial.games.push(
            serde_json::from_value(serde_json::json!({
                "name":"New", "storage_key":"new","save_paths":[],"auto_backup_limit":17
            }))
            .unwrap(),
        );
        set_config_local(&initial).unwrap();
        stale.settings.locale = "zh_SIMPLIFIED".into();
        config::set_config_keeping_definitions(&stale).unwrap();
        let saved = get_config().unwrap();
        assert_eq!(saved.settings.locale, "zh_SIMPLIFIED");
        assert_eq!(saved.games.len(), 1);
        assert_eq!(saved.games[0].auto_backup_limit, Some(17));
    }

    #[test]
    fn restoring_backup_preferences_does_not_change_other_devices() {
        let _lock = crate::config::lock_config_test_file();
        let (_, _state) = connected_config();
        let mut edited = get_config().unwrap();
        edited.settings.max_auto_backup_count += 1;
        set_config_local(&edited).unwrap();
        let svc = ServiceContext::new(Arc::new(HookPipeline::new(vec![])));
        let restored = svc.restore_config_backup(0).unwrap();
        assert_ne!(
            edited.settings.max_auto_backup_count,
            restored.settings.max_auto_backup_count
        );
        let (_, _, state) = config::cloud_bootstrap_inputs().unwrap();
        assert!(state.preferences.backup_override);
        assert!(!state.preferences.arrangement_override);
    }

    #[test]
    fn restore_preserves_v2_sync_and_management() {
        let _lock = crate::config::lock_config_test_file();
        let (_, _state) = connected_config();
        let (_, before, _) = config::cloud_bootstrap_inputs().unwrap();
        let mut edited = before.clone();
        let game = edited.games.get_mut("first").unwrap();
        game.sync_mode = config::SyncMode::MultiDeviceSync;
        game.snapshot_sync_activation_revision = Some(42);
        game.live_save_snapshot_on_exit = true;
        game.visible = false;
        edited.games.remove("second");
        config::replace_current_device_profile(&before, &edited).unwrap();
        let current = get_config().unwrap();
        set_config_local(&current).unwrap();
        let svc = ServiceContext::new(Arc::new(HookPipeline::new(vec![])));
        svc.restore_config_backup(0).unwrap();
        let (_, restored, _) = config::cloud_bootstrap_inputs().unwrap();
        assert_eq!(restored.games, edited.games);
    }

    #[test]
    fn preference_edit_does_not_replay_unrelated_state() {
        let _lock = crate::config::lock_config_test_file();
        let (_, _state) = connected_config();
        let svc = ServiceContext::new(Arc::new(HookPipeline::new(vec![])));
        svc.select_quick_game(Some("second".into())).unwrap();
        let edits=serde_json::from_value(serde_json::json!({"settings":{"locale":"it"},"appearance":{"custom_font_enabled":true}})).unwrap();
        let saved = svc.edit_preferences(edits).unwrap();
        assert_eq!(saved.settings.locale, "it");
        assert!(saved.settings.appearance.custom_font_enabled);
        assert_eq!(
            saved.quick_action.quick_action_game_id.as_deref(),
            Some("second")
        );
        assert!(
            config::cloud_bootstrap_inputs()
                .unwrap()
                .2
                .pending_game_metadata
                .is_empty()
        );
    }
}
