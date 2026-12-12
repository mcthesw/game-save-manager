use std::collections::HashMap;

use super::SyncMode;
use super::{DeviceProfile, SharedGame, SharedLibrary};
use crate::device::{DeviceResourceKind, DeviceResourceSource};

#[derive(Debug, Default, serde::Deserialize, utoipa::ToSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileCopyOptions {
    pub locations: bool,
    pub automation: bool,
    pub hotkeys: bool,
    pub feedback: bool,
    pub sound_files: bool,
    pub additional_games: Vec<String>,
    /// Omitted by older clients. Existing managed games never change mode.
    pub additional_mode: Option<SyncMode>,
}

/// Only explicitly selected games may become managed. They start with cloud sync off.
pub(crate) fn reuse_profile_locations(
    current: &DeviceProfile,
    source: &DeviceProfile,
    games: &[SharedGame],
    options: &ProfileCopyOptions,
) -> (DeviceProfile, usize) {
    let mut accepted = current.clone();
    if options.hotkeys {
        accepted
            .quick_action
            .hotkeys
            .clone_from(&source.quick_action.hotkeys);
    }
    if options.feedback {
        accepted.quick_action.enable_sound = source.quick_action.enable_sound;
        accepted.quick_action.enable_notification = source.quick_action.enable_notification;
        accepted.quick_action.notify_when_unchanged = source.quick_action.notify_when_unchanged;
    }
    if options.sound_files {
        accepted
            .quick_action
            .sounds
            .clone_from(&source.quick_action.sounds);
    }
    let mut defaults = current.for_shared_library(&SharedLibrary {
        preferences: None,
        schema_version: current.schema_version,
        games: games.to_vec(),
    });
    let mut resource_ids = HashMap::new();
    let mut count = 0;
    for game in games {
        let Some(old) = source
            .games
            .get(&game.storage_key)
            .filter(|game| game.visible)
        else {
            continue;
        };
        let added = !accepted.games.contains_key(&game.storage_key)
            && options.additional_games.contains(&game.storage_key);
        if added && let Some(settings) = defaults.games.remove(&game.storage_key) {
            accepted.games.insert(game.storage_key.clone(), settings);
        }
        let Some(target) = accepted.games.get_mut(&game.storage_key) else {
            continue;
        };
        if !added && !options.locations && !options.automation {
            continue;
        }
        count += 1;
        if options.automation {
            target.auto_backup.clone_from(&old.auto_backup);
            target.auto_backup_limit = old.auto_backup_limit;
            target
                .live_save_process_name
                .clone_from(&old.live_save_process_name);
            target.live_save_snapshot_on_exit = old.live_save_snapshot_on_exit;
            let rules = &mut accepted.quick_action.game_automations;
            rules.retain(|rule| rule.storage_key != game.storage_key);
            rules.extend(
                source
                    .quick_action
                    .game_automations
                    .iter()
                    .filter(|rule| rule.storage_key == game.storage_key)
                    .cloned(),
            );
        }
        if !options.locations {
            continue;
        }
        target.game_path = old.game_path.clone();
        for (id, settings) in &old.save_units {
            if game.save_units.iter().any(|unit| unit.id == *id) {
                if let Some(unit) = target.save_units.get_mut(id) {
                    unit.path.clone_from(&settings.path);
                } else {
                    target.save_units.insert(*id, settings.clone());
                }
            }
        }
        target.binding = old.binding.clone();
        if let Some(binding) = &mut target.binding {
            for ids in [
                &mut binding.root_ids,
                &mut binding.account_ids,
                &mut binding.installation_ids,
            ]
            .into_iter()
            .flatten()
            {
                *ids = ids
                    .iter()
                    .filter_map(|id| {
                        if let Some(numeric) =
                            id.strip_prefix("resource:").and_then(|id| id.parse().ok())
                        {
                            remap_resource(numeric, source, &mut accepted.device, &mut resource_ids)
                                .map(|id| format!("resource:{id}"))
                        } else {
                            Some(id.clone())
                        }
                    })
                    .collect();
            }
            // Candidate IDs refer to the old device's resource dimensions.
        }
    }
    (accepted, count)
}

fn remap_resource(
    id: u32,
    source: &DeviceProfile,
    current: &mut crate::device::Device,
    remapped: &mut HashMap<u32, u32>,
) -> Option<u32> {
    if let Some(mapped) = remapped.get(&id) {
        return Some(*mapped);
    }
    let mut kind = source.device.resource(id)?.kind.clone();
    if let DeviceResourceKind::GameInstallation { root_id, .. } = &mut kind {
        // Reject malformed chains instead of recursing through installation cycles.
        if !matches!(
            source.device.resource(*root_id)?.kind,
            DeviceResourceKind::GameRoot { .. }
        ) {
            return None;
        }
        *root_id = remap_resource(*root_id, source, current, remapped)?;
    }
    let mapped = current
        .resources
        .iter()
        .find(|resource| resource.kind == kind)
        .map(|r| r.id)
        .unwrap_or_else(|| current.add_resource(DeviceResourceSource::Manual, kind));
    remapped.insert(id, mapped);
    Some(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ConfigurationOwners};
    use crate::path_pattern::StoreKind;

    #[test]
    fn reuses_locations_without_identity_progress_automation_or_private_games() {
        let config = Config {
            games: serde_json::from_value(serde_json::json!([
                {"name":"Shared", "storage_key":"shared", "save_paths":[{"id":1,"unit_type":"File","paths":{"old":"D:/old.sav","new":"E:/new.sav"}}]},
                {"name":"Private", "storage_key":"private", "save_paths":[]}
            ])).unwrap(),
            ..Config::default()
        };
        let owners = ConfigurationOwners::from_legacy(&config, &"new".into());
        let mut current = owners.device_profiles["new"].clone();
        let mut old = owners.device_profiles["old"].clone();
        let kind = |path: &str| DeviceResourceKind::GameRoot {
            store: StoreKind::Steam,
            path: path.into(),
        };
        let existing = current
            .device
            .add_resource(DeviceResourceSource::Manual, kind("E:/Steam"));
        let source_id = old
            .device
            .add_resource(DeviceResourceSource::Detected, kind("D:/Steam"));
        assert_eq!(existing, source_id);
        old.games.get_mut("shared").unwrap().binding = Some(crate::backup::GameDeviceBinding {
            root_ids: Some(vec![format!("resource:{source_id}")]),
            ..Default::default()
        });
        old.games.get_mut("shared").unwrap().sync_mode = SyncMode::MultiDeviceSync;
        old.games
            .get_mut("shared")
            .unwrap()
            .snapshot_sync_activation_revision = Some(40);
        old.games
            .get_mut("shared")
            .unwrap()
            .live_save_snapshot_on_exit = true;
        old.games.get_mut("shared").unwrap().auto_backup = Some(crate::backup::AutoBackupConfig {
            interval_secs: 60,
            max_backup_count: None,
        });
        let games = owners
            .shared_library
            .games
            .iter()
            .filter(|game| game.storage_key == "shared")
            .cloned()
            .collect::<Vec<_>>();
        let options = ProfileCopyOptions {
            locations: true,
            ..Default::default()
        };
        let mut empty = current.clone();
        empty.games.clear();
        assert!(
            reuse_profile_locations(&empty, &old, &games, &options)
                .0
                .games
                .is_empty()
        );
        let (copied, _) = reuse_profile_locations(
            &empty,
            &old,
            &games,
            &ProfileCopyOptions {
                automation: true,
                additional_games: vec!["shared".into()],
                ..Default::default()
            },
        );
        assert!(copied.games["shared"].auto_backup.is_some());
        assert!(!copied.games["shared"].cloud_sync_enabled);
        assert!(copied.games["shared"].save_units[&1].path.is_none());
        current.games.get_mut("shared").unwrap().sync_mode = SyncMode::CloudBackup;
        let (accepted, count) = reuse_profile_locations(&current, &old, &games, &options);
        assert_eq!(count, 1);
        assert_eq!(accepted.device.id, current.device.id);
        assert_eq!(accepted.device.name, current.device.name);
        assert_eq!(accepted.local_archive_root, current.local_archive_root);
        assert_eq!(accepted.quick_action, current.quick_action);
        assert_eq!(accepted.behavior, current.behavior);
        assert_eq!(accepted.private_favorites, current.private_favorites);
        assert_eq!(accepted.games["private"], current.games["private"]);
        let reused = &accepted.games["shared"];
        assert_eq!(reused.save_units[&1].path.as_deref(), Some("D:/old.sav"));
        assert_eq!(reused.sync_mode, SyncMode::CloudBackup);
        assert_eq!(reused.auto_backup, None);
        assert_eq!(
            reused.snapshot_sync_activation_revision,
            current.games["shared"].snapshot_sync_activation_revision
        );
        assert!(!reused.live_save_snapshot_on_exit);
        assert!(reused.snapshot_sync_local_baseline.is_empty());
        let root_id = reused.binding.as_ref().unwrap().root_ids.as_ref().unwrap()[0]
            .strip_prefix("resource:")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert_ne!(root_id, existing);
        assert_eq!(
            accepted.device.resource(root_id).unwrap().kind,
            kind("D:/Steam")
        );
        let (again, _) = reuse_profile_locations(&accepted, &old, &games, &options);
        assert_eq!(accepted, again);
    }
}
