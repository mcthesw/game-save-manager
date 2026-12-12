//! Portable preferences. Credentials, paths and automation never enter the library.
use super::{
    ConfigurationOwners, DeviceBehaviorSettings, DeviceProfile, FavoriteTreeNode, LocalState,
    SharedLibrary,
};
use crate::backup::CompressionPreset;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Type, utoipa::ToSchema)]
pub struct SharedPreferences {
    pub arrangement: Arrangement,
    pub backup: BackupPreferences,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Type, utoipa::ToSchema)]
pub struct Arrangement {
    pub favorites: Vec<FavoriteTreeNode>,
    pub order: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Type, utoipa::ToSchema)]
pub struct BackupPreferences {
    pub extra_backup_when_apply: bool,
    pub confirm_before_apply_latest: bool,
    pub confirm_before_apply_snapshot: bool,
    pub prompt_when_auto_backup: bool,
    pub default_delete_before_apply: bool,
    pub add_new_to_favorites: bool,
    pub max_auto_backup_count: u32,
    pub max_extra_backup_count: u32,
    pub compression_preset: CompressionPreset,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Type, utoipa::ToSchema)]
pub struct PreferenceState {
    pub arrangement_override: bool,
    pub backup_override: bool,
    pub base: Option<SharedPreferences>,
}

impl From<&DeviceBehaviorSettings> for BackupPreferences {
    fn from(value: &DeviceBehaviorSettings) -> Self {
        Self {
            extra_backup_when_apply: value.extra_backup_when_apply,
            confirm_before_apply_latest: value.confirm_before_apply_latest,
            confirm_before_apply_snapshot: value.confirm_before_apply_snapshot,
            prompt_when_auto_backup: value.prompt_when_auto_backup,
            default_delete_before_apply: value.default_delete_before_apply,
            add_new_to_favorites: value.add_new_to_favorites,
            max_auto_backup_count: value.max_auto_backup_count,
            max_extra_backup_count: value.max_extra_backup_count,
            compression_preset: value.compression_preset,
        }
    }
}
impl BackupPreferences {
    fn apply(&self, target: &mut DeviceBehaviorSettings) {
        target.extra_backup_when_apply = self.extra_backup_when_apply;
        target.confirm_before_apply_latest = self.confirm_before_apply_latest;
        target.confirm_before_apply_snapshot = self.confirm_before_apply_snapshot;
        target.prompt_when_auto_backup = self.prompt_when_auto_backup;
        target.default_delete_before_apply = self.default_delete_before_apply;
        target.add_new_to_favorites = self.add_new_to_favorites;
        target.max_auto_backup_count = self.max_auto_backup_count;
        target.max_extra_backup_count = self.max_extra_backup_count;
        target.compression_preset = self.compression_preset;
    }
}

fn shared_ids<'a>(library: &'a SharedLibrary, state: &LocalState) -> HashSet<&'a str> {
    library
        .games
        .iter()
        .filter(|g| !state.is_local_game(&g.storage_key))
        .map(|g| g.storage_key.as_str())
        .collect()
}

impl Arrangement {
    fn filtered(&self, ids: &HashSet<&str>) -> Self {
        Self {
            favorites: FavoriteTreeNode::portable(&self.favorites, ids),
            order: self
                .order
                .iter()
                .filter(|id| ids.contains(id.as_str()))
                .cloned()
                .collect(),
        }
    }
    fn apply(&self, owners: &mut ConfigurationOwners) {
        let state = &mut owners.local_state;
        let ids = shared_ids(&owners.shared_library, state);
        let profile = owners
            .device_profiles
            .get_mut(&state.current_device_id)
            .unwrap();
        let mut portable = self.filtered(&ids);
        FavoriteTreeNode::retain_private(&mut portable.favorites, &profile.private_favorites, &ids);
        profile.private_favorites = portable.favorites;
        let mut order = portable.order.into_iter();
        let mut merged = vec![];
        for id in &state.game_order {
            if !ids.contains(id.as_str()) {
                merged.push(id.clone());
            } else if let Some(next) = order.next() {
                merged.push(next);
            }
        }
        merged.extend(order);
        state.game_order = merged;
    }
}

impl SharedPreferences {
    pub(crate) fn remove_game(&mut self, id: &str) -> bool {
        let order = &mut self.arrangement.order;
        let old_len = order.len();
        order.retain(|entry| entry != id);
        FavoriteTreeNode::remove_game_leaves(&mut self.arrangement.favorites, id)
            || order.len() != old_len
    }

    pub(crate) fn capture(
        library: &SharedLibrary,
        profile: &DeviceProfile,
        state: &LocalState,
    ) -> Self {
        let ids = shared_ids(library, state);
        Self {
            arrangement: Arrangement {
                favorites: profile.private_favorites.clone(),
                order: state.game_order.clone(),
            }
            .filtered(&ids),
            backup: (&profile.behavior).into(),
        }
    }

    /// Only a change based on the current remote value may be sent automatically.
    pub(crate) fn publication(&self, state: &PreferenceState, remote: Option<&Self>) -> Self {
        let Some(remote) = remote else {
            return state.base.clone().unwrap_or_else(|| self.clone());
        };
        let mut result = remote.clone();
        if let Some(base) = &state.base {
            if !state.arrangement_override && base.arrangement == remote.arrangement {
                result.arrangement = self.arrangement.clone();
            }
            if !state.backup_override && base.backup == remote.backup {
                result.backup = self.backup.clone();
            }
        }
        result
    }
}

impl ConfigurationOwners {
    pub(super) fn local_preferences(&self) -> SharedPreferences {
        SharedPreferences::capture(
            &self.shared_library,
            &self.device_profiles[&self.local_state.current_device_id],
            &self.local_state,
        )
    }
    pub(super) fn keep_restore_local(&mut self, before: SharedPreferences) {
        if self.local_state.cloud_namespace_generation != super::CloudNamespaceGeneration::V2 {
            return;
        }
        let restored = self.local_preferences();
        let state = &mut self.local_state.preferences;
        // If this installation has yet to seed the library, seed it with
        // the pre-restore values. Rollback only affects this device.
        if state.base.is_none() {
            state.base = Some(
                self.shared_library
                    .preferences
                    .clone()
                    .unwrap_or_else(|| before.clone()),
            );
        }
        if before.backup != restored.backup {
            state.backup_override = true;
        }
        if before.arrangement != restored.arrangement {
            state.arrangement_override = true;
        }
    }

    fn apply_backup(&mut self, backup: &BackupPreferences) {
        backup.apply(
            &mut self
                .device_profiles
                .get_mut(&self.local_state.current_device_id)
                .unwrap()
                .behavior,
        );
    }

    /// A new installation inherits defaults. An upgraded device keeps pre-existing differences.
    pub(crate) fn initialize_preferences(&mut self, fresh: bool) {
        let mut state = PreferenceState::default();
        if let Some(remote) = self.shared_library.preferences.clone() {
            if fresh {
                remote.arrangement.apply(self);
                self.apply_backup(&remote.backup);
            } else {
                let local = self.local_preferences();
                state.arrangement_override = local.arrangement != remote.arrangement;
                state.backup_override = local.backup != remote.backup;
            }
            state.base = Some(remote);
        }
        self.local_state.preferences = state;
    }

    pub(crate) fn reconcile_preferences(
        &mut self,
        expected: &LocalState,
        submitted: &SharedPreferences,
    ) {
        let Some(remote) = self.shared_library.preferences.clone() else {
            return;
        };
        let mut state = self.local_state.preferences.clone();
        let local = self.local_preferences();
        let Some(mut base) = state.base.clone() else {
            if remote == *submitted {
                self.local_state.preferences.base = Some(remote);
            } else {
                self.initialize_preferences(false);
            }
            return;
        };
        if state != expected.preferences {
            return;
        }
        if state.arrangement_override || remote.arrangement == submitted.arrangement {
            base.arrangement = remote.arrangement;
        } else if local.arrangement == base.arrangement || local.arrangement == remote.arrangement {
            remote.arrangement.apply(self);
            base.arrangement = remote.arrangement;
        }
        if state.backup_override || remote.backup == submitted.backup {
            base.backup = remote.backup;
        } else if local.backup == base.backup || local.backup == remote.backup {
            self.apply_backup(&remote.backup);
            base.backup = remote.backup;
        }
        state.base = Some(base);
        self.local_state.preferences = state;
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PreferenceReview {
    pub revision: String,
    pub local: SharedPreferences,
    pub shared: Option<SharedPreferences>,
    pub arrangement_override: bool,
    pub backup_override: bool,
    pub arrangement_conflict: bool,
    pub backup_conflict: bool,
    pub suggested: Option<Arrangement>,
    pub pending: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceChoice {
    Override,
    Inherit,
    Publish,
    Merge,
}
#[derive(Deserialize, utoipa::ToSchema)]
pub struct PreferenceEdit {
    pub revision: String,
    pub backup: bool,
    pub choice: PreferenceChoice,
}

impl ConfigurationOwners {
    fn preference_review(&self) -> anyhow::Result<PreferenceReview> {
        use std::hash::{Hash, Hasher};
        let local = self.local_preferences();
        let shared = self.shared_library.preferences.clone();
        let state = &self.local_state.preferences;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_vec(&(&local, &shared, state, &self.local_state.cloud_library_id))?
            .hash(&mut hasher);
        let mut arrangement_conflict = false;
        let mut backup_conflict = false;
        let mut suggested = None;
        if let (Some(base), Some(remote)) = (&state.base, &shared) {
            arrangement_conflict = !state.arrangement_override
                && base.arrangement != remote.arrangement
                && local.arrangement != remote.arrangement
                && base.arrangement != local.arrangement;
            backup_conflict = !state.backup_override
                && base.backup != remote.backup
                && local.backup != remote.backup
                && base.backup != local.backup;
            if arrangement_conflict {
                suggested =
                    Arrangement::merged(&base.arrangement, &local.arrangement, &remote.arrangement);
            }
        }
        let pending = Some(local.publication(state, shared.as_ref())) != shared;
        Ok(PreferenceReview {
            revision: format!("{:x}", hasher.finish()),
            local,
            shared,
            arrangement_override: state.arrangement_override,
            backup_override: state.backup_override,
            arrangement_conflict,
            backup_conflict,
            suggested,
            pending,
        })
    }
    fn select_preferences(&mut self, edit: PreferenceEdit) -> anyhow::Result<()> {
        let review = self.preference_review()?;
        let stale = || anyhow::anyhow!("{}", rust_i18n::t!("error.cloud_library_changed"));
        if edit.revision != review.revision {
            return Err(stale());
        }
        let shared = review.shared.ok_or_else(stale)?;
        let mut state = self.local_state.preferences.clone();
        let base = state.base.get_or_insert_with(|| shared.clone());
        let private = matches!(edit.choice, PreferenceChoice::Override);
        if edit.backup {
            if matches!(edit.choice, PreferenceChoice::Merge) {
                return Err(stale());
            }
            if matches!(edit.choice, PreferenceChoice::Inherit) {
                self.apply_backup(&shared.backup);
            }
            state.backup_override = private;
            base.backup = shared.backup;
        } else {
            match edit.choice {
                PreferenceChoice::Inherit => shared.arrangement.apply(self),
                PreferenceChoice::Merge => review.suggested.ok_or_else(stale)?.apply(self),
                _ => {}
            }
            state.arrangement_override = private;
            base.arrangement = shared.arrangement;
        }
        self.local_state.preferences = state;
        Ok(())
    }
}

/// The action stores a local decision. Only the coordinator publishes it after
/// comparing against the remote base again, including after a restart.
pub fn library_preferences(edit: Option<PreferenceEdit>) -> anyhow::Result<PreferenceReview> {
    let _guard = super::utils::CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| crate::preclude::ConfigError::StoreLockPoisoned)?;
    let store = super::owner_store::OwnerStore::runtime();
    let mut owners = store.load()?;
    if let Some(edit) = edit {
        if owners.local_state.cloud_namespace_generation != super::CloudNamespaceGeneration::V2 {
            anyhow::bail!("{}", rust_i18n::t!("error.cloud_library_changed"));
        }
        owners.select_preferences(edit)?;
        store.write(&owners)?;
    }
    owners.preference_review()
}

impl Arrangement {
    fn merged(base: &Self, local: &Self, remote: &Self) -> Option<Self> {
        let order = if local.order == base.order {
            remote.order.clone()
        } else if remote.order == base.order || remote.order == local.order {
            local.order.clone()
        } else {
            return None;
        };
        let favorites =
            FavoriteTreeNode::combine(&base.favorites, &local.favorites, &remote.favorites)?;
        Some(Self { order, favorites })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> ConfigurationOwners {
        let config = crate::config::Config {
            games: serde_json::from_value(serde_json::json!([
                {"name":"Alpha","storage_key":"a","save_paths":[]},
                {"name":"Beta","storage_key":"b","save_paths":[]}
            ]))
            .unwrap(),
            ..Default::default()
        };
        let mut owners = ConfigurationOwners::from_legacy(&config, &"pc".to_string());
        owners.local_state.cloud_namespace_generation = crate::config::CloudNamespaceGeneration::V2;
        owners.shared_library.preferences = Some(owners.local_preferences());
        owners.initialize_preferences(false);
        owners
    }
    fn favorite(id: &str) -> FavoriteTreeNode {
        serde_json::from_value(
            serde_json::json!({"node_id":id,"game_id":id,"label":id,"is_leaf":true}),
        )
        .unwrap()
    }
    #[test]
    fn upgrade_preserves_differences_and_inherit_uses_the_latest_value() {
        let mut owners = sample();
        owners
            .device_profiles
            .get_mut("pc")
            .unwrap()
            .behavior
            .max_auto_backup_count = 72;
        owners.initialize_preferences(false);
        let old = owners.preference_review().unwrap();
        assert!(old.backup_override && !old.pending);
        owners
            .shared_library
            .preferences
            .as_mut()
            .unwrap()
            .backup
            .max_auto_backup_count = 45;
        assert!(
            owners
                .select_preferences(PreferenceEdit {
                    revision: old.revision,
                    backup: true,
                    choice: PreferenceChoice::Inherit
                })
                .is_err()
        );
        let review = owners.preference_review().unwrap();
        owners
            .select_preferences(PreferenceEdit {
                revision: review.revision,
                backup: true,
                choice: PreferenceChoice::Inherit,
            })
            .unwrap();
        assert_eq!(owners.local_preferences().backup.max_auto_backup_count, 45);
        assert!(!owners.local_state.preferences.backup_override);
        assert!(
            !serde_json::to_string(&owners.local_preferences())
                .unwrap()
                .contains("vn_scan_dirs")
        );
    }

    #[test]
    fn conflicting_favorite_order_is_not_silently_dropped() {
        let base = [favorite("a"), favorite("b"), favorite("c")];
        let local = [favorite("b"), favorite("a"), favorite("c")];
        let remote = [favorite("a"), favorite("c"), favorite("b")];
        assert!(FavoriteTreeNode::combine(&base, &local, &remote).is_none());
    }

    #[test]
    fn concurrent_favorites_need_confirmation_and_keep_private_games() {
        let mut owners = sample();
        let profile = owners.device_profiles.get_mut("pc").unwrap();
        profile.private_favorites = vec![favorite("a"), favorite("private")];
        let expected = owners.local_state.clone();
        let submitted = owners.local_preferences();
        let mut remote = expected.preferences.base.clone().unwrap();
        remote.arrangement.favorites = vec![favorite("b")];
        remote.backup.max_extra_backup_count = 38;
        assert_eq!(
            submitted.publication(&expected.preferences, Some(&remote)),
            remote
        );
        owners.shared_library.preferences = Some(remote);
        owners.reconcile_preferences(&expected, &submitted);
        let review = owners.preference_review().unwrap();
        assert!(review.arrangement_conflict && !review.backup_conflict);
        assert_eq!(review.local.backup.max_extra_backup_count, 38);
        assert_eq!(review.local.arrangement.favorites, vec![favorite("a")]);
        owners
            .select_preferences(PreferenceEdit {
                revision: review.revision,
                backup: false,
                choice: PreferenceChoice::Merge,
            })
            .unwrap();
        assert_eq!(
            owners.device_profiles["pc"].private_favorites,
            vec![favorite("b"), favorite("a"), favorite("private")]
        );
        let review = owners.preference_review().unwrap();
        assert!(review.pending && !review.arrangement_conflict);
        assert_eq!(review.local.arrangement.favorites.len(), 2);
    }

    #[test]
    fn editing_again_during_upload_keeps_the_newer_value_pending() {
        let mut owners = sample();
        let expected = owners.local_state.clone();
        owners
            .device_profiles
            .get_mut("pc")
            .unwrap()
            .behavior
            .max_auto_backup_count = 40;
        let sent = owners.local_preferences();
        owners
            .device_profiles
            .get_mut("pc")
            .unwrap()
            .behavior
            .max_auto_backup_count = 50;
        owners.shared_library.preferences = Some(sent.clone());
        owners.reconcile_preferences(&expected, &sent);
        let review = owners.preference_review().unwrap();
        assert!(review.pending && !review.backup_conflict);
        assert_eq!(review.local.backup.max_auto_backup_count, 50);
        assert_eq!(owners.local_state.preferences.base, Some(sent));
    }
}
