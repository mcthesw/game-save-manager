//! Pending user decisions are scoped to one library. An enabled profile is
//! committed only after the initial publication has completed.
use super::{CloudNamespaceGeneration, InitialCatchUpPolicy, SyncMode, owner_store::OwnerStore};
use crate::preclude::ConfigError;
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type, utoipa::ToSchema)]
pub struct EnableRequest {
    pub mode: SyncMode,
    pub catch_up: InitialCatchUpPolicy,
    pub process: Option<(String, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type, utoipa::ToSchema)]
pub struct RetentionRequest {
    pub previous: Option<u32>,
    pub limit: Option<u32>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize, Type, utoipa::ToSchema)]
pub struct PendingPolicy {
    pub enable: Option<EnableRequest>,
    pub retention: Option<RetentionRequest>,
}

pub(crate) fn edit_policy(
    expected: &super::LocalState,
    game: &str,
    edit: impl FnOnce(&mut PendingPolicy, &mut super::DeviceGameProfile),
) -> Result<(), ConfigError> {
    let _guard = super::utils::CONFIG_STORE_LOCK
        .lock()
        .map_err(|_| ConfigError::StoreLockPoisoned)?;
    let store = OwnerStore::runtime();
    let mut owners = store.load()?;
    let state = &mut owners.local_state;
    if state.current_device_id != expected.current_device_id
        || state.cloud_library_id != expected.cloud_library_id
        || state.cloud_namespace_generation != CloudNamespaceGeneration::V2
        || state.is_local_game(game)
        || state.known_deleted_game_ids.contains(game)
    {
        return Err(super::OwnerStoreError::SharedLibraryInputsChanged.into());
    }
    let profile = owners
        .device_profiles
        .get_mut(&state.current_device_id)
        .and_then(|profile| profile.games.get_mut(game))
        .ok_or(super::OwnerStoreError::SharedLibraryInputsChanged)?;
    let pending = state.pending_policy.entry(game.to_owned()).or_default();
    edit(pending, profile);
    if *pending == PendingPolicy::default() {
        state.pending_policy.remove(game);
    }
    store.write(&owners)?;
    Ok(())
}
