use super::*;

impl OwnerStore {
    #[cfg(test)]
    pub(crate) fn reconcile_game_metadata(
        &self,
        expected: &LocalState,
        remote: &SharedLibrary,
        completed: &[String],
        conflicts: &[String],
    ) -> Result<(), OwnerStoreError> {
        let owners = self.load()?;
        let snapshot = super::super::SharedPreferences::capture(
            &owners.shared_library,
            &owners.device_profiles[&owners.local_state.current_device_id],
            &owners.local_state,
        );
        self.reconcile_library(expected, remote, completed, conflicts, &snapshot)
    }
    pub(crate) fn reconcile_library(
        &self,
        expected: &LocalState,
        remote: &SharedLibrary,
        completed: &[String],
        conflicts: &[String],
        submitted: &super::super::SharedPreferences,
    ) -> Result<(), OwnerStoreError> {
        let mut owners = self.load()?;
        let state = &mut owners.local_state;
        if state.cloud_namespace_generation != CloudNamespaceGeneration::V2
            || state.cloud_library_id != expected.cloud_library_id
            || state.cloud_settings != expected.cloud_settings
            || state.current_device_id != expected.current_device_id
        {
            return Err(OwnerStoreError::SharedLibraryInputsChanged);
        }
        state.pending_policy.retain(|id, policy| {
            if let Some(request) = &policy.retention
                && remote.games.iter().any(|game| {
                    game.storage_key == *id
                        && game
                            .snapshot_retention
                            .map(|p| p.automatic_snapshots_per_branch)
                            == request.limit
                })
            {
                policy.retention = None;
            }
            policy.retention.is_some() || policy.enable.is_some()
        });
        for id in completed {
            if let Some(current) = state.pending_game_metadata.get_mut(id) {
                if expected.pending_game_metadata.get(id) == Some(current) {
                    state.pending_game_metadata.remove(id);
                } else {
                    // A newer local edit still needs publication, using the
                    // version just published as its new common baseline.
                    current.base = remote
                        .games
                        .iter()
                        .find(|game| game.storage_key == *id)
                        .map(super::super::SharedGame::normalized_portable);
                    current.conflict = false;
                }
            }
        }
        for id in conflicts {
            if let Some(current) = state.pending_game_metadata.get_mut(id)
                && expected.pending_game_metadata.get(id) == Some(current)
            {
                current.conflict = true;
            }
        }
        let effective = remote.with_local_games(&state.pending_definitions());
        let current = owners.device_profiles[&state.current_device_id].clone();
        let profile = current.for_managed_games_in(&effective);
        owners.accept_library(remote, &HashMap::from([(current.device.id, profile)]));
        owners.reconcile_preferences(expected, submitted);
        self.write(&owners)
    }
}
