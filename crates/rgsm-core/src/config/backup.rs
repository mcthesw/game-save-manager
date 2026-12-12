use std::fs;
use std::path::PathBuf;

use log::{info, warn};

use super::{
    CloudNamespaceGeneration, Config, ConfigurationOwners, OwnerStoreError, owner_store::OwnerStore,
};
use crate::preclude::ConfigError;

const MAX_CONFIG_BACKUPS: usize = 5;
const CONFIG_FILE_NAME: &str = "GameSaveManager.config.json";

fn backup_path(index: usize) -> PathBuf {
    backup_path_in(crate::app_dirs::get_app_data_dir(), index)
}

fn backup_path_in(root: &std::path::Path, index: usize) -> PathBuf {
    root.join(format!("{CONFIG_FILE_NAME}.backup.{index}"))
}

/// Rotate local config backups before saving.
///
/// Keeps up to `MAX_CONFIG_BACKUPS` copies:
///   .backup.0 = most recent, .backup.4 = oldest.
/// Called before each config write so corruption is recoverable.
pub fn rotate_config_backups(config: &Config) {
    rotate_config_backups_in(crate::app_dirs::get_app_data_dir(), config);
}

fn rotate_config_backups_in(root: &std::path::Path, config: &Config) {
    let store = OwnerStore::new(root.to_owned());
    let bytes = if store.has_authoritative_state() {
        store
            .load()
            .and_then(|owners| serde_json::to_vec_pretty(&owners).map_err(Into::into))
    } else {
        serde_json::to_vec_pretty(config).map_err(OwnerStoreError::from)
    };
    let serialized = match bytes {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!("Failed to capture configuration for backup: {e}");
            return;
        }
    };
    // Shift existing backups: .backup.4 is dropped, .backup.3 → .backup.4, etc.
    for i in (1..MAX_CONFIG_BACKUPS).rev() {
        let src = backup_path_in(root, i - 1);
        let dst = backup_path_in(root, i);
        if src.is_file() {
            // On Windows, fs::rename fails if destination exists; remove first.
            if dst.exists() {
                let _ = fs::remove_file(&dst);
            }
            if let Err(e) = fs::rename(&src, &dst) {
                warn!(
                    "Failed to rotate config backup {} → {}: {e}",
                    src.display(),
                    dst.display()
                );
            }
        }
    }

    if let Err(e) = fs::write(backup_path_in(root, 0), serialized) {
        warn!("Failed to create config backup: {e}");
    } else {
        info!("Config backup rotated (max {MAX_CONFIG_BACKUPS})");
    }
}

/// List available config backup files, ordered newest-first.
pub fn list_config_backups() -> Vec<PathBuf> {
    (0..MAX_CONFIG_BACKUPS)
        .map(backup_path)
        .filter(|p| p.is_file())
        .collect()
}

/// Load the effective config projection stored in a specific backup.
pub fn load_config_from_backup(index: usize) -> Result<Config, std::io::Error> {
    load_config_from_backup_in(crate::app_dirs::get_app_data_dir(), index)
}

fn load_config_from_backup_in(
    root: &std::path::Path,
    index: usize,
) -> Result<Config, std::io::Error> {
    let src = backup_path_in(root, index);
    if !src.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Backup index {index} does not exist"),
        ));
    }
    let bytes = fs::read(src)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
    if value.get("schema_version").is_some() {
        let owners: ConfigurationOwners =
            serde_json::from_value(value).map_err(std::io::Error::other)?;
        owners.assemble_effective().map_err(std::io::Error::other)
    } else {
        serde_json::from_value(value).map_err(std::io::Error::other)
    }
}

/// Roll back local settings without rolling back the connected cloud or other devices.
pub(crate) fn restore(index: usize) -> Result<Config, ConfigError> {
    let _lock = super::utils::CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let store = OwnerStore::runtime();
    let value: serde_json::Value = serde_json::from_slice(&fs::read(backup_path(index))?)?;
    let previous = super::utils::get_config_unlocked()?;
    let mut owners = if store.has_authoritative_state() {
        store.load()?
    } else {
        ConfigurationOwners::from_legacy(&previous, crate::device::get_current_device_id())
    };
    let id = owners.local_state.current_device_id.clone();
    let legacy = value.get("schema_version").is_none();
    let mut backup: ConfigurationOwners = if legacy {
        let mut config: Config = serde_json::from_value(value)?;
        config.normalize_local_fields();
        ConfigurationOwners::from_legacy(&config, &id)
    } else {
        serde_json::from_value(value)?
    };
    backup.validate().map_err(OwnerStoreError::from)?;
    if id != backup.local_state.current_device_id
        || (!legacy && owners.local_state.cloud_library_id != backup.local_state.cloud_library_id)
    {
        return Err(OwnerStoreError::JoinInputsChanged.into());
    }
    let mut profile = backup
        .device_profiles
        .remove(&id)
        .ok_or(OwnerStoreError::ProfileInputsChanged)?;
    let before = owners.local_preferences();
    let current = &owners.device_profiles[&id];
    profile
        .local_archive_root
        .clone_from(&current.local_archive_root);
    if owners.local_state.cloud_namespace_generation == CloudNamespaceGeneration::V2 {
        // Neither old management membership nor an old activation boundary
        // authorizes transfers. Preserve the current live device scope.
        let restored = std::mem::take(&mut profile.games);
        profile.games.clone_from(&current.games);
        for (key, game) in &mut profile.games {
            if let Some(old) = restored.get(key) {
                game.auto_backup.clone_from(&old.auto_backup);
                game.auto_backup_limit = old.auto_backup_limit;
                game.game_path.clone_from(&old.game_path);
                game.binding.clone_from(&old.binding);
                for (unit_id, settings) in &mut game.save_units {
                    if let Some(old) = old.save_units.get(unit_id) {
                        settings.clone_from(old);
                    }
                }
            }
        }
        for key in &owners.local_state.known_deleted_game_ids {
            if !owners.local_state.is_local_game(key) {
                profile.remove_game_state(key, key);
            }
        }
    } else {
        owners.shared_library = backup.shared_library;
        owners.local_state.local_games = backup.local_state.local_games;
    }
    owners.local_state.interface = backup.local_state.interface;
    owners.local_state.game_order = backup.local_state.game_order;
    owners.device_profiles.insert(id, profile);
    owners.keep_restore_local(before);
    let effective = owners.assemble_effective().map_err(OwnerStoreError::from)?;
    rotate_config_backups(&previous);
    store.write(&owners)?;
    Ok(effective)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_backup_path_format() {
        let p = backup_path(0);
        assert!(
            p.to_string_lossy()
                .contains("GameSaveManager.config.json.backup.0")
        );
    }

    #[test]
    fn test_list_empty_when_no_backups() {
        // list_config_backups should not panic even when no backup files exist
        let backups = list_config_backups();
        assert!(backups.len() <= MAX_CONFIG_BACKUPS);
    }

    #[test]
    fn effective_config_backup_round_trips_without_legacy_file() {
        let root = temp_dir::TempDir::new().unwrap();
        let config = Config {
            backup_path: "device-specific-root".to_string(),
            ..Default::default()
        };

        rotate_config_backups_in(root.path(), &config);
        let restored = load_config_from_backup_in(root.path(), 0).unwrap();

        assert_eq!(restored.backup_path, "device-specific-root");
        assert!(!root.path().join("GameSaveManager.config.json").exists());
    }
}
