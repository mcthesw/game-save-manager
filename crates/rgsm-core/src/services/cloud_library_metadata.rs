use crate::cloud_sync::v2::{
    CLOUD_MANIFEST_PATH, CloudManifestRepository, DeletionRegistryRepository,
    DeviceProfileRepository, SharedLibraryRepository,
};
use crate::config::{
    CloudNamespaceGeneration, MetadataDecision, cloud_bootstrap_inputs, reconcile_game_metadata,
};

use super::{CloudLibraryServiceError, cloud_library_target::bound_v2_operator};

/// Publish per-game local edits and accept remote definitions. No local store
/// guard is held across network I/O; the final merge reads current local state.
pub(super) async fn refresh_shared_library(
    changed: Option<&std::collections::BTreeSet<String>>,
) -> Result<(), CloudLibraryServiceError> {
    let (_, profile, local_state) = cloud_bootstrap_inputs()?;
    if local_state.cloud_namespace_generation != CloudNamespaceGeneration::V2 {
        return Ok(());
    }
    let operator = bound_v2_operator(&local_state).await?;
    let Some(published) = DeviceProfileRepository::new(operator.clone(), 3)
        .get(&local_state.current_device_id)
        .await?
    else {
        return Err(CloudLibraryServiceError::DeviceReconnectRequired);
    };
    let repository = SharedLibraryRepository::new(operator.clone(), 3);
    let remote = repository.load().await?;
    let mut accepted = remote.clone();
    let mut completed = Vec::new();
    let mut conflicts = Vec::new();
    let registry = DeletionRegistryRepository::new(operator.clone(), 3)
        .load()
        .await?;
    for (id, edit) in &local_state.pending_game_metadata {
        if registry.deleted_games.contains_key(id) {
            // Existing deletion convergence owns local cleanup; never republish.
            continue;
        }
        let existing = remote.games.iter().find(|game| game.storage_key == *id);
        match edit.decision(existing) {
            MetadataDecision::Conflict => conflicts.push(id.clone()),
            MetadataDecision::Accept => completed.push(id.clone()),
            MetadataDecision::Publish => {
                let mut desired = edit.desired.clone();
                desired.snapshot_retention = existing.and_then(|game| game.snapshot_retention);
                if let Some(game) = accepted
                    .games
                    .iter_mut()
                    .find(|game| game.storage_key == *id)
                {
                    *game = desired;
                } else {
                    accepted.games.push(desired);
                }
                completed.push(id.clone());
            }
        }
    }
    for (id, policy) in &local_state.pending_policy {
        if changed.is_none_or(|ids| ids.contains(id))
            && let Some(request) = &policy.retention
            && !registry.deleted_games.contains_key(id)
            && !local_state.pending_game_metadata.contains_key(id)
            && !local_state.is_local_game(id)
            && let Some(game) = accepted
                .games
                .iter_mut()
                .find(|game| game.storage_key == *id)
            && game
                .snapshot_retention
                .map(|p| p.automatic_snapshots_per_branch)
                == request.previous
        {
            game.snapshot_retention = request.limit.map(|automatic_snapshots_per_branch| {
                crate::config::SharedSnapshotRetentionPolicy {
                    automatic_snapshots_per_branch,
                }
            });
        }
    }
    let submitted = crate::config::SharedPreferences::capture(&accepted, &profile, &local_state);
    accepted.preferences =
        Some(submitted.publication(&local_state.preferences, remote.preferences.as_ref()));
    if accepted != remote {
        accepted = repository.compare_replace(&remote, &accepted).await?;
    }
    // Idempotent after an interrupted publication, including an empty new Game.
    let ids = completed
        .iter()
        .filter(|id| local_state.pending_game_metadata[*id].base.is_none())
        .cloned()
        .collect::<Vec<_>>();
    if !ids.is_empty() {
        CloudManifestRepository::new(operator.clone(), CLOUD_MANIFEST_PATH, 3)
            .mutate(move |manifest| {
                for id in &ids {
                    manifest.game_mut(id);
                }
                Ok(())
            })
            .await?;
    }
    reconcile_game_metadata(&local_state, &accepted, &completed, &conflicts, &submitted)?;
    let (_, current, state) = cloud_bootstrap_inputs()?;
    let mut desired = current.without_local_games(&state);
    for id in state.pending_game_metadata.keys() {
        if let Some(previous) = published.games.get(id) {
            desired.games.insert(id.clone(), previous.clone());
        } else {
            desired.games.remove(id);
        }
    }
    let disabled: Vec<_> = published
        .games
        .iter()
        .filter(|(id, previous)| {
            previous.cloud_sync_enabled
                && desired
                    .games
                    .get(*id)
                    .is_some_and(|game| !game.cloud_sync_enabled)
        })
        .map(|(id, _)| id.clone())
        .collect();
    if !disabled.is_empty() {
        let device = state.current_device_id.clone();
        CloudManifestRepository::new(operator.clone(), CLOUD_MANIFEST_PATH, 3)
            .mutate(move |manifest| {
                for id in &disabled {
                    if let Some(game) = manifest.games.get_mut(id) {
                        game.clear_head(&device);
                    }
                }
                Ok(())
            })
            .await?;
    }
    if published != desired {
        DeviceProfileRepository::new(operator, 3)
            .publish(&state.current_device_id, &desired)
            .await?;
    }
    Ok(())
}
