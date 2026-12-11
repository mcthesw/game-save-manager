use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex as StdMutex};
#[cfg(test)]
use tokio::sync::{Mutex as TokioMutex, MutexGuard};

use crate::app_dirs::resolve_app_path;
use crate::backup::Game;
use crate::config::owner_store::OwnerStore;
use crate::config::{
    CloudNamespaceGeneration, Config, DeviceProfile, LocalState, SharedGame, SharedLibrary, backup,
    legacy_file,
};
use crate::preclude::*;
use crate::updater::update_config;
use log::info;

#[cfg(test)]
static CONFIG_FILE_TEST_LOCK: LazyLock<TokioMutex<()>> = LazyLock::new(|| TokioMutex::new(()));
pub(super) static CONFIG_STORE_LOCK: LazyLock<StdMutex<()>> = LazyLock::new(|| StdMutex::new(()));

#[cfg(test)]
pub(crate) fn lock_config_test_file() -> MutexGuard<'static, ()> {
    CONFIG_FILE_TEST_LOCK.blocking_lock()
}

#[cfg(test)]
pub(crate) struct ConfigTestStateGuard {
    config_path: PathBuf,
    original_config: Option<Vec<u8>>,
    owner_backups: Vec<(PathBuf, Option<PathBuf>)>,
    _backup_root: temp_dir::TempDir,
}

#[cfg(test)]
impl ConfigTestStateGuard {
    pub(crate) fn replace_with(config: &Config) -> Result<Self, std::io::Error> {
        let config_path = resolve_app_path("GameSaveManager.config.json");
        let original_config = fs::read(&config_path).ok();
        let owner_paths = [
            crate::config::owner_store::OWNER_DIRECTORY_NAME,
            crate::config::owner_store::OWNER_STAGING_DIRECTORY_NAME,
            crate::config::owner_store::OWNER_ROLLBACK_DIRECTORY_NAME,
        ]
        .into_iter()
        .map(resolve_app_path)
        .collect::<Vec<_>>();
        let backup_root = temp_dir::TempDir::new()?;
        let owner_backups = owner_paths
            .iter()
            .enumerate()
            .map(|(index, owner_path)| {
                if !owner_path.exists() {
                    return Ok((owner_path.clone(), None));
                }
                let backup_path = backup_root.path().join(index.to_string());
                copy_test_directory(owner_path, &backup_path)?;
                Ok((owner_path.clone(), Some(backup_path)))
            })
            .collect::<Result<Vec<_>, std::io::Error>>()?;
        for owner_path in &owner_paths {
            let _ = fs::remove_dir_all(owner_path);
        }
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            &config_path,
            serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?,
        )?;

        Ok(Self {
            config_path,
            original_config,
            owner_backups,
            _backup_root: backup_root,
        })
    }
}

#[cfg(test)]
impl Drop for ConfigTestStateGuard {
    fn drop(&mut self) {
        for (owner_path, backup_path) in &self.owner_backups {
            let _ = fs::remove_dir_all(owner_path);
            if let Some(backup_path) = backup_path {
                let _ = copy_test_directory(backup_path, owner_path);
            }
        }
        if let Some(contents) = &self.original_config {
            let _ = fs::write(&self.config_path, contents);
        } else {
            let _ = fs::remove_file(&self.config_path);
        }
    }
}

#[cfg(test)]
fn copy_test_directory(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target_path = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_test_directory(&entry.path(), &target_path)?;
        } else {
            fs::copy(entry.path(), target_path)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigCheckOutcome {
    pub config_migrated: bool,
}

/// Create a config file
fn init_config() -> Result<(), ConfigError> {
    let config_path = resolve_app_path("GameSaveManager.config.json");
    info!("Init config file at: {}", config_path.display());
    fs::write(
        config_path,
        serde_json::to_string_pretty(&Config::default())?,
    )?;
    Ok(())
}

/// Get the current config file
pub fn get_config() -> Result<Config, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    get_config_unlocked()
}

/// Load the authoritative effective configuration from another application
/// data directory, falling back to its legacy file only when no owner store
/// has ever been activated there.
pub fn get_config_from_data_dir(data_dir: &Path) -> Result<Config, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let owner_store = OwnerStore::new(data_dir.to_path_buf());
    if owner_store.has_authoritative_state() {
        return Ok(owner_store.load_effective()?);
    }
    let content = fs::read_to_string(data_dir.join("GameSaveManager.config.json"))?;
    Ok(serde_json::from_str(&content)?)
}

pub fn cloud_namespace_generation() -> Result<CloudNamespaceGeneration, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    Ok(OwnerStore::runtime()
        .load()?
        .local_state
        .cloud_namespace_generation)
}

pub(crate) fn cloud_bootstrap_inputs()
-> Result<(SharedLibrary, DeviceProfile, LocalState), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let owners = OwnerStore::runtime().load()?;
    let profile = owners
        .device_profiles
        .get(&owners.local_state.current_device_id)
        .cloned()
        .ok_or_else(|| {
            crate::config::OwnershipError::MissingDeviceProfile(
                owners.local_state.current_device_id.clone(),
            )
        })
        .map_err(crate::config::OwnerStoreError::from)?;
    Ok((owners.shared_library, profile, owners.local_state))
}

pub(crate) fn activate_cloud_namespace_v2(
    expected_library: &SharedLibrary,
    expected_profile: &DeviceProfile,
    library_id: &str,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().activate_v2(expected_library, expected_profile, library_id)?;
    Ok(())
}

pub(crate) fn connect_cloud_library_local(
    library: &SharedLibrary,
    profile: &DeviceProfile,
    state: &LocalState,
    remote: &SharedLibrary,
    library_id: &str,
    settings: &crate::cloud_sync::CloudSettings,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    Ok(OwnerStore::runtime().connect_v2(library, profile, state, remote, library_id, settings)?)
}

pub(crate) fn connected_cloud_profile(
    library: &SharedLibrary,
    profile: &DeviceProfile,
    state: &LocalState,
    remote: &SharedLibrary,
) -> Result<DeviceProfile, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    Ok(OwnerStore::runtime().connected_profile(library, profile, state, remote)?)
}

pub(crate) fn resolved_cloud_profile(
    library: &SharedLibrary,
    profile: &DeviceProfile,
    state: &LocalState,
    accepted: &SharedLibrary,
    resolved_ids: &[String],
) -> Result<DeviceProfile, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    Ok(OwnerStore::runtime().resolved_profile(library, profile, state, accepted, resolved_ids)?)
}

pub(crate) fn resolve_cloud_definitions_local(
    library: &SharedLibrary,
    profile: &DeviceProfile,
    state: &LocalState,
    accepted: &SharedLibrary,
    resolved_ids: &[String],
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    Ok(OwnerStore::runtime().resolve_cloud_definitions(
        library,
        profile,
        state,
        accepted,
        resolved_ids,
    )?)
}

pub(crate) fn activate_joined_cloud_library(
    expected_local_library: &SharedLibrary,
    expected_local_profile: &DeviceProfile,
    accepted_library: &SharedLibrary,
    accepted_profile: &DeviceProfile,
    library_id: &str,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().activate_join_v2(
        expected_local_library,
        expected_local_profile,
        accepted_library,
        accepted_profile,
        library_id,
    )?;
    Ok(())
}

pub(crate) fn activate_cutover_cloud_library(
    expected_local_library: &SharedLibrary,
    expected_local_profile: &DeviceProfile,
    accepted_library: &SharedLibrary,
    accepted_profiles: &std::collections::HashMap<crate::device::DeviceId, DeviceProfile>,
    library_id: &str,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().activate_cutover_v2(
        expected_local_library,
        expected_local_profile,
        accepted_library,
        accepted_profiles,
        library_id,
    )?;
    Ok(())
}

pub(crate) fn replace_current_device_profile(
    expected: &DeviceProfile,
    accepted: &DeviceProfile,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().replace_current_profile(expected, accepted)?;
    Ok(())
}

pub(crate) fn replace_shared_library(
    expected: &SharedLibrary,
    accepted: &SharedLibrary,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().replace_shared_library(expected, accepted)?;
    Ok(())
}

pub(crate) fn reconcile_game_metadata(
    expected: &LocalState,
    remote: &SharedLibrary,
    completed: &[String],
    conflicts: &[String],
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().reconcile_game_metadata(expected, remote, completed, conflicts)?;
    Ok(())
}

pub(crate) fn remove_device_profile(device_id: &str) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().remove_device_profile(device_id)?;
    Ok(())
}

pub(crate) fn remove_shared_game(game_id: &str, game_name: &str) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().remove_shared_game(game_id, game_name)?;
    Ok(())
}

pub(crate) fn record_known_deleted_games(
    game_ids: impl IntoIterator<Item = String>,
) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    OwnerStore::runtime().record_known_deleted_games(game_ids)?;
    Ok(())
}

pub(super) fn get_config_unlocked() -> Result<Config, ConfigError> {
    let owner_store = OwnerStore::runtime();
    if owner_store.has_authoritative_state() {
        return Ok(owner_store.load_effective()?);
    }
    let config_path = resolve_app_path("GameSaveManager.config.json");
    let content = fs::read_to_string(config_path)?;
    Ok(serde_json::from_str(&content)?)
}

/// Replace the config file with a new config struct without triggering cloud sync.
pub fn set_config_local(config: &Config) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    merge_config_unlocked(config)
}

/// Save a whole Config submitted by a settings-style caller without letting it
/// redefine Games of a connected Cloud Library.
///
/// The submitted copy can be older than the stored one, and an accepted stale
/// definition would be published as a local edit. Game definitions change only
/// through the Game commands; this keeps the stored definition of any Game whose
/// submitted definition differs and still takes per-Device fields and settings.
pub fn set_config_keeping_definitions(config: &Config) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let store = OwnerStore::runtime();
    if !store.has_authoritative_state() {
        return merge_config_unlocked(config);
    }
    let owners = store.load()?;
    let connected = owners
        .shared_library
        .games
        .iter()
        .map(|game| game.storage_key.as_str())
        .filter(|id| {
            owners
                .local_state
                .is_cloud_library_game(&owners.shared_library, id)
        })
        .collect::<HashSet<_>>();
    if connected.is_empty() {
        return merge_config_unlocked(config);
    }
    let mut merged = config.clone();
    let stored = owners
        .assemble_effective()
        .map_err(crate::config::OwnerStoreError::from)?;
    merged.games = keep_stored_definitions(&stored.games, &config.games, &connected);
    merge_config_unlocked(&merged)
}

fn keep_stored_definitions(
    stored: &[Game],
    submitted: &[Game],
    connected: &HashSet<&str>,
) -> Vec<Game> {
    let mut games = Vec::with_capacity(stored.len());
    for game in submitted {
        let Some(current) = stored
            .iter()
            .find(|current| current.storage_key == game.storage_key)
        else {
            continue;
        };
        let keep_submitted = !connected.contains(game.storage_key.as_str())
            || SharedGame::from(game) == SharedGame::from(current);
        games.push(if keep_submitted {
            game.clone()
        } else {
            current.clone()
        });
    }
    games.extend(
        stored
            .iter()
            .filter(|current| {
                !submitted
                    .iter()
                    .any(|game| game.storage_key == current.storage_key)
            })
            .cloned(),
    );
    games
}

fn merge_config_unlocked(config: &Config) -> Result<(), ConfigError> {
    let mut normalized = config.clone();
    normalized.normalize_local_fields();
    if let Ok(previous) = get_config_unlocked() {
        backup::rotate_config_backups(&previous);
    }
    OwnerStore::runtime().merge_effective(&normalized)?;
    Ok(())
}

/// Replace every local owner from one effective Config.
///
/// This is intentionally narrower than `set_config_local`: only explicit V1
/// remote acceptance, import, or recovery flows should replace other Devices'
/// Profiles.
pub fn replace_config_local(config: &Config) -> Result<(), ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let mut normalized = config.clone();
    normalized.normalize_local_fields();
    if let Ok(previous) = get_config_unlocked() {
        backup::rotate_config_backups(&previous);
    }
    OwnerStore::runtime().replace_effective(&normalized)?;
    Ok(())
}

/// Replace the config file with a new config struct
pub async fn set_config(config: &Config) -> Result<(), ConfigError> {
    set_config_local(config)?;
    // Remote publication is generation-specific. Legacy V1 saves remain local until the
    // configured cloud root has been inspected and the Cloud Library is explicitly activated.
    Ok(())
}

/// Check the config file exists or not
/// if not, then create one
/// then send the config to the front end
pub fn config_check() -> Result<ConfigCheckOutcome, ConfigError> {
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let owner_store = OwnerStore::runtime();
    if owner_store.has_authoritative_state() {
        // Load/recover through the owner store before any identity consumer runs.
        // Corrupt existing state must fail startup, never create a new device.
        let id = owner_store.load()?.local_state.current_device_id;
        if !crate::device::initialize_current_device_id(id) {
            return Err(ConfigError::DeviceIdentityAlreadyInitialized);
        }
        let config_migrated = owner_store.upgrade_local_installations()?;
        let config = owner_store.load_effective()?;
        rust_i18n::set_locale(&config.settings.locale);
        legacy_file::retire_legacy_config(&resolve_app_path("GameSaveManager.config.json"), true);
        return Ok(ConfigCheckOutcome { config_migrated });
    }

    let config_path = resolve_app_path("GameSaveManager.config.json");
    info!("Config file path: {}", config_path.display());

    let is_fresh_install = !config_path.is_file();
    if is_fresh_install {
        init_config()?;
    }
    // 执行配置迁移与升级
    let config_migrated = update_config(&config_path)?;
    let content = fs::read_to_string(&config_path)?;
    let config: Config = serde_json::from_str(&content)?;
    owner_store.initialize_from_legacy(&config)?;
    let config_migrated = owner_store.upgrade_local_installations()? || config_migrated;
    let config = owner_store.load_effective()?;
    // 应用本地化语言
    rust_i18n::set_locale(&config.settings.locale);
    legacy_file::retire_legacy_config(&config_path, !is_fresh_install);
    Ok(ConfigCheckOutcome { config_migrated })
}

/// Get the resolved backup path from the config
///
/// If the backup_path in config is relative, it will be resolved relative to the app data directory.
/// If it's absolute, it will be returned as-is.
pub fn get_backup_path() -> Result<PathBuf, ConfigError> {
    let config = get_config()?;
    Ok(resolve_backup_path(&config.backup_path))
}

/// Resolve a backup path
///
/// If the path is relative, resolve it relative to the app data directory.
/// If it's absolute, return it as-is.
pub fn resolve_backup_path(backup_path: &str) -> PathBuf {
    let path = PathBuf::from(backup_path);
    if path.is_absolute() {
        path
    } else {
        resolve_app_path(backup_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_config_load_prefers_authoritative_owner_store() {
        let root = temp_dir::TempDir::new().unwrap();
        let owner_store = OwnerStore::new(root.path().to_path_buf());
        let owner_config = Config {
            backup_path: "owner-backups".into(),
            ..Config::default()
        };
        owner_store.initialize_from_legacy(&owner_config).unwrap();
        let stale_legacy = Config {
            backup_path: "stale-legacy-backups".into(),
            ..Config::default()
        };
        fs::write(
            root.path().join("GameSaveManager.config.json"),
            serde_json::to_vec_pretty(&stale_legacy).unwrap(),
        )
        .unwrap();

        let loaded = get_config_from_data_dir(root.path()).unwrap();

        assert_eq!(loaded.backup_path, "owner-backups");
    }

    fn startup_with_legacy_config(version: Option<&str>) -> (Vec<u8>, bool, PathBuf, PathBuf) {
        let config_path = resolve_app_path("GameSaveManager.config.json");
        let backup_path = config_path.with_extension("json.bak");
        let _ = fs::remove_file(&backup_path);
        let mut legacy = serde_json::to_value(Config::default()).unwrap();
        if let Some(version) = version {
            legacy["version"] = version.into();
        }
        let original = serde_json::to_vec_pretty(&legacy).unwrap();
        fs::write(&config_path, &original).unwrap();

        let outcome = config_check().unwrap();

        (original, outcome.config_migrated, config_path, backup_path)
    }

    #[test]
    fn upgrading_from_released_config_leaves_only_the_original_backup() {
        let _lock = lock_config_test_file();
        let _guard = ConfigTestStateGuard::replace_with(&Config::default()).unwrap();

        let (original, migrated, config_path, backup_path) =
            startup_with_legacy_config(Some("1.8.0"));

        assert!(migrated);
        assert!(!config_path.exists());
        assert_eq!(fs::read(&backup_path).unwrap(), original);
        let _ = fs::remove_file(backup_path);
    }

    #[test]
    fn upgrading_from_current_schema_config_renames_it_to_backup() {
        let _lock = lock_config_test_file();
        let _guard = ConfigTestStateGuard::replace_with(&Config::default()).unwrap();

        let (original, migrated, config_path, backup_path) = startup_with_legacy_config(None);

        assert!(!migrated);
        assert!(!config_path.exists());
        assert_eq!(fs::read(&backup_path).unwrap(), original);
        let _ = fs::remove_file(backup_path);
    }

    #[test]
    fn test_old_config_backup_path_compatibility() {
        // Test that old default path "./save_data" resolves the same as new default "save_data"
        let old_default = "./save_data";
        let new_default = "save_data";

        let old_resolved = resolve_backup_path(old_default);
        let new_resolved = resolve_backup_path(new_default);

        // Both should resolve to the same location
        assert_eq!(
            old_resolved, new_resolved,
            "Old default path './save_data' should resolve to same location as new default 'save_data'"
        );

        // Both should end with "save_data"
        assert!(old_resolved.ends_with("save_data"));
        assert!(new_resolved.ends_with("save_data"));
    }

    #[test]
    fn test_backup_path_resolution_relative() {
        // Test various relative path formats
        let test_cases = vec![
            ("save_data", "save_data"),
            ("./save_data", "save_data"),
            ("backups/games", "games"),
            ("./backups/games", "games"),
        ];

        for (input, expected_end) in test_cases {
            let resolved = resolve_backup_path(input);
            assert!(
                resolved.ends_with(expected_end),
                "Path '{}' should end with '{}'",
                input,
                expected_end
            );
        }
    }

    #[test]
    fn test_backup_path_resolution_absolute() {
        // Test that absolute paths are preserved
        #[cfg(target_os = "windows")]
        let absolute_path = "C:\\Users\\Test\\Backups";
        #[cfg(not(target_os = "windows"))]
        let absolute_path = "/home/test/backups";

        let resolved = resolve_backup_path(absolute_path);
        assert_eq!(
            resolved,
            PathBuf::from(absolute_path),
            "Absolute paths should be preserved as-is"
        );
    }

    #[test]
    fn test_config_path_formats_compatibility() {
        // Test that different path formats work correctly
        let formats = vec![
            "save_data",    // New default
            "./save_data",  // Old default
            "save_data/",   // With trailing slash
            "./save_data/", // Old with trailing slash
        ];

        for format in formats {
            let resolved = resolve_backup_path(format);
            // All should resolve to paths containing "save_data"
            let path_str = resolved.to_string_lossy();
            assert!(
                path_str.contains("save_data"),
                "Format '{}' should resolve to path containing 'save_data', got: {}",
                format,
                path_str
            );
        }
    }
}
