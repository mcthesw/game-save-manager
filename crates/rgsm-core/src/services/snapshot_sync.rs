use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::app_dirs::resolve_app_path;
use crate::backup::GameSnapshots;
use crate::cloud_sync::v2::{
    CloudLibraryTarget, SnapshotReconciliationOutcome, SnapshotSyncCoordinator, SnapshotSyncError,
    with_read_round,
};
use crate::config::{
    CloudNamespaceGeneration, Config, DeviceProfile, cloud_bootstrap_inputs, get_config,
};
use crate::hooks::{SnapshotSyncTarget, V2SnapshotSyncHook};
use crate::preclude::{BackendError, BackupError, ConfigError};

use super::cloud_library_target::cloud_library_target;
use super::snapshot_sync_freshness::{FreshnessProbe, forget_last_round};

pub const DEFAULT_SNAPSHOT_SYNC_POLL_MINUTES: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSaveSyncTarget {
    pub game_id: String,
    pub process_name: String,
    pub snapshot_on_exit: bool,
}

struct SnapshotSyncRuntime {
    target: CloudLibraryTarget,
    coordinator: SnapshotSyncCoordinator,
    targets: BTreeMap<String, SnapshotSyncTarget>,
    game_names: BTreeMap<String, String>,
    config: Config,
}

pub fn build_v2_snapshot_sync_hook(
    request: Arc<dyn Fn(&str) + Send + Sync>,
    request_library: Arc<dyn Fn() + Send + Sync>,
) -> Result<Option<V2SnapshotSyncHook>, SnapshotSyncServiceError> {
    let (_, _, state) = cloud_bootstrap_inputs()?;
    Ok(
        (state.cloud_namespace_generation == CloudNamespaceGeneration::V2)
            .then(|| V2SnapshotSyncHook::new(request, request_library)),
    )
}

/// A full round, for requests the user or a local change made.
pub async fn run_v2_snapshot_sync_once(
    cancellation: &CancellationToken,
) -> Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError> {
    Ok(run_round(cancellation, false).await?.unwrap_or_default())
}

/// A timer-driven round: `None` means one listing showed that neither the
/// cloud library nor the local inputs changed since the last successful round.
pub async fn run_v2_snapshot_sync_if_changed(
    cancellation: &CancellationToken,
) -> Result<Option<SnapshotReconciliationOutcome>, SnapshotSyncServiceError> {
    run_round(cancellation, true).await
}

async fn run_round(
    cancellation: &CancellationToken,
    skip_when_unchanged: bool,
) -> Result<Option<SnapshotReconciliationOutcome>, SnapshotSyncServiceError> {
    with_read_round(async {
        let probe = FreshnessProbe::begin().await;
        if skip_when_unchanged
            && probe
                .as_ref()
                .is_some_and(FreshnessProbe::matches_last_round)
        {
            return Ok(None);
        }
        match reconcile_round(cancellation, None).await {
            Ok(outcome) => {
                if let Some(probe) = probe {
                    probe.record().await;
                }
                Ok(Some(outcome))
            }
            Err(error) => {
                forget_last_round();
                Err(error)
            }
        }
    })
    .await
}

/// Only games with snapshot or policy work need their catalogs reconciled.
/// An empty set publishes library edits without starting transfers.
/// This pass never advances the full-library polling checkpoint.
pub async fn sync_changed_games(
    cancellation: &CancellationToken,
    games: &BTreeSet<String>,
) -> Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError> {
    forget_last_round();
    with_read_round(reconcile_round(cancellation, Some(games))).await
}

async fn reconcile_round(
    cancellation: &CancellationToken,
    changed: Option<&BTreeSet<String>>,
) -> Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError> {
    super::game_deletion::converge_local_deleted_games().await?;
    super::cloud_library_metadata::refresh_shared_library(changed).await?;
    if changed.is_some_and(BTreeSet::is_empty) {
        return Ok(Default::default());
    }
    let pending_error = resume_enables(cancellation, changed).await?;
    super::snapshot_description::refresh_snapshot_descriptions(changed).await?;
    let Some(runtime) = load_runtime(changed)? else {
        return pending_error.map_or_else(|| Ok(SnapshotReconciliationOutcome::default()), Err);
    };
    runtime.target.verify().await.map_err(BackendError::from)?;
    let tombstones = runtime.coordinator.converge_local_tombstones().await?;
    for game in &runtime.config.games {
        if let Some(ids) = tombstones.get(&game.storage_key) {
            game.forget_v2_tombstones(ids)?;
        }
    }
    let games = runtime
        .targets
        .keys()
        .map(|game_id| {
            let name = runtime
                .game_names
                .get(game_id)
                .cloned()
                .unwrap_or_else(|| game_id.clone());
            (game_id.clone(), name)
        })
        .collect::<Vec<_>>();
    reconcile_games(games, cancellation, |game_id| {
        reconcile_one_game(&runtime, game_id, cancellation)
    })
    .await
    .and_then(|outcome| pending_error.map_or(Ok(outcome), Err))
}

async fn resume_enables(
    cancellation: &CancellationToken,
    changed: Option<&BTreeSet<String>>,
) -> Result<Option<SnapshotSyncServiceError>, SnapshotSyncServiceError> {
    let (_, profile, state) = cloud_bootstrap_inputs()?;
    let mut failure = None;
    for (id, policy) in &state.pending_policy {
        let Some(request) = &policy.enable else {
            continue;
        };
        if changed.is_some_and(|games| !games.contains(id))
            || state.pending_game_metadata.contains_key(id)
            || state.is_local_game(id)
            || !profile.games.contains_key(id)
        {
            continue;
        }
        if cancellation.is_cancelled() {
            return Err(SnapshotSyncServiceError::Cancelled);
        }
        let service = super::ServiceContext::new(Arc::new(crate::hooks::HookPipeline::new(vec![])));
        let options = request
            .process
            .as_ref()
            .map(
                |(process_name, snapshot_on_exit)| super::LiveSaveSyncOptions {
                    process_name: process_name.clone(),
                    snapshot_on_exit: *snapshot_on_exit,
                },
            );
        match service
            .set_game_cloud_policy(
                id,
                true,
                request.mode,
                request.catch_up,
                options,
                cancellation,
            )
            .await
        {
            Ok(_) => crate::config::edit_policy(&state, id, |pending, _| {
                if pending.enable == policy.enable {
                    pending.enable = None;
                }
            })?,
            Err(error)
                if super::cloud_failure_kind(&error) == super::CloudFailureKind::RateLimited =>
            {
                return Err(error.into());
            }
            Err(error) => failure = Some(error.into()),
        }
    }
    Ok(failure)
}

async fn reconcile_one_game(
    runtime: &SnapshotSyncRuntime,
    game_id: String,
    cancellation: &CancellationToken,
) -> Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError> {
    let target = &runtime.targets[&game_id];
    let game = runtime
        .config
        .games
        .iter()
        .find(|game| game.storage_key == game_id);
    let snapshots = match game {
        Some(game) => match game.get_game_snapshots_info() {
            Ok(snapshots) => snapshots,
            Err(BackupError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                GameSnapshots::new(game.name.clone())
            }
            Err(error) => return Err(error.into()),
        },
        None => GameSnapshots::new(
            runtime
                .game_names
                .get(&game_id)
                .cloned()
                .unwrap_or_else(|| game_id.clone()),
        ),
    };

    let outcome = runtime
        .coordinator
        .reconcile_game_with_policy(
            &game_id,
            &snapshots,
            target.activation_revision,
            &target.local_baseline,
            cancellation,
            crate::cloud_sync::v2::SnapshotReconcilePolicy {
                upload_new_archives: target.upload_new_archives,
            },
        )
        .await?;
    let retention = runtime
        .coordinator
        .enforce_shared_retention(&game_id)
        .await?;
    if !retention.tombstones.is_empty()
        && let Some(game) = game
    {
        game.forget_v2_tombstones(&retention.tombstones)?;
    }
    Ok(outcome)
}
/// A failing Game must not stop unrelated Games from publishing, uploading or
/// enforcing retention. Cancellation and provider-wide rate limiting end the
/// round immediately so later Games do not extend a temporary block; every
/// other failure is reported together with the Game it belongs to.
async fn reconcile_games<F, Fut>(
    games: impl IntoIterator<Item = (String, String)>,
    cancellation: &CancellationToken,
    mut reconcile: F,
) -> Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<SnapshotReconciliationOutcome, SnapshotSyncServiceError>>,
{
    let mut total = SnapshotReconciliationOutcome::default();
    let mut failures = Vec::new();
    for (game_id, game_name) in games {
        if cancellation.is_cancelled() {
            return Err(SnapshotSyncServiceError::Cancelled);
        }
        match reconcile(game_id).await {
            Ok(outcome) => {
                total.published += outcome.published;
                total.uploaded += outcome.uploaded;
            }
            Err(SnapshotSyncServiceError::Cancelled)
            | Err(SnapshotSyncServiceError::SnapshotSync(SnapshotSyncError::Cancelled)) => {
                return Err(SnapshotSyncServiceError::Cancelled);
            }
            Err(error)
                if super::cloud_failure_kind(&error) == super::CloudFailureKind::RateLimited =>
            {
                return Err(error);
            }
            Err(error) => failures.push(GameSyncFailure {
                game: game_name,
                error: error.to_string(),
            }),
        }
    }
    if failures.is_empty() {
        Ok(total)
    } else {
        Err(SnapshotSyncServiceError::Games(failures))
    }
}

pub async fn resume_v2_snapshot_sync(
    cancellation: &CancellationToken,
) -> Result<usize, SnapshotSyncServiceError> {
    with_read_round(resume_pending_downloads(cancellation)).await
}

async fn resume_pending_downloads(
    cancellation: &CancellationToken,
) -> Result<usize, SnapshotSyncServiceError> {
    super::game_deletion::converge_local_deleted_games().await?;
    let Some(runtime) = load_runtime(None)? else {
        return Ok(0);
    };
    if runtime.targets.is_empty() {
        return Ok(0);
    }
    runtime.target.verify().await.map_err(BackendError::from)?;
    let downloaded = runtime.coordinator.resume_pending(cancellation).await;
    let import =
        super::sync::import_local_verified_catalog(runtime.coordinator.materializer()).await;
    let downloaded = downloaded?;
    import?;
    Ok(downloaded)
}

pub fn v2_snapshot_sync_poll_minutes() -> Result<Option<u64>, SnapshotSyncServiceError> {
    let (_, _, local_state) = cloud_bootstrap_inputs()?;
    if local_state.cloud_namespace_generation != CloudNamespaceGeneration::V2
        || matches!(
            local_state.cloud_settings.backend,
            crate::cloud_sync::Backend::Disabled
        )
    {
        return Ok(None);
    }
    let configured = local_state.cloud_settings.auto_sync_interval;
    Ok(Some(if configured == 0 {
        DEFAULT_SNAPSHOT_SYNC_POLL_MINUTES
    } else {
        configured
    }))
}

pub fn v2_live_save_sync_targets() -> Result<Vec<LiveSaveSyncTarget>, SnapshotSyncServiceError> {
    let (_, profile, local_state) = cloud_bootstrap_inputs()?;
    if local_state.cloud_namespace_generation != CloudNamespaceGeneration::V2 {
        return Ok(Vec::new());
    }
    Ok(profile
        .games
        .into_iter()
        .filter_map(|(game_id, settings)| {
            if local_state.pending_game_metadata.contains_key(&game_id)
                || !settings.cloud_sync_enabled
                || !settings.sync_mode.checks_remote_progress()
            {
                return None;
            }
            let process_name = settings.live_save_process_name.unwrap_or_default();
            if process_name.is_empty() {
                // Process-exit capture needs a process; cloud sync itself does not.
                return None;
            }
            Some(LiveSaveSyncTarget {
                game_id,
                process_name,
                snapshot_on_exit: settings.live_save_snapshot_on_exit,
            })
        })
        .collect())
}

/// Everything local that decides what a round does; unchanged inputs plus an
/// unchanged cloud library make a round a no-op.
pub(super) fn local_fingerprint() -> Option<u64> {
    let (library, profile, state) = cloud_bootstrap_inputs().ok()?;
    let runtime = load_runtime(None).ok()??;
    let mut hasher = DefaultHasher::new();
    serde_json::to_vec(&crate::config::SharedPreferences::capture(
        &library, &profile, &state,
    ))
    .ok()?
    .hash(&mut hasher);
    serde_json::to_vec(&state.pending_policy)
        .ok()?
        .hash(&mut hasher);
    format!("{:?}", state.pending_game_metadata).hash(&mut hasher);
    format!("{:?}", runtime.targets).hash(&mut hasher);
    format!("{:?}", runtime.game_names).hash(&mut hasher);
    serde_json::to_value(&runtime.config.games)
        .ok()?
        .to_string()
        .hash(&mut hasher);
    for game_id in runtime.targets.keys() {
        let Some(game) = runtime
            .config
            .games
            .iter()
            .find(|game| game.storage_key == *game_id)
        else {
            continue;
        };
        match game.get_game_snapshots_info() {
            Ok(snapshots) => serde_json::to_value(&snapshots)
                .ok()?
                .to_string()
                .hash(&mut hasher),
            Err(error) => format!("{error:?}").hash(&mut hasher),
        }
    }
    Some(hasher.finish())
}

fn load_runtime(
    changed: Option<&BTreeSet<String>>,
) -> Result<Option<SnapshotSyncRuntime>, SnapshotSyncServiceError> {
    let (library, profile, local_state) = cloud_bootstrap_inputs()?;
    if local_state.cloud_namespace_generation != CloudNamespaceGeneration::V2 {
        return Ok(None);
    }
    let mut targets = sync_targets(&profile, &library, changed);
    let excluded = local_state.local_game_ids();
    targets.retain(|game_id, _| !excluded.contains(game_id));
    let archive_root = profile
        .local_archive_root
        .as_deref()
        .map(resolve_app_path)
        .ok_or(SnapshotSyncServiceError::StorageLocationRequired)?;
    let target = cloud_library_target(&local_state)?;
    Ok(Some(SnapshotSyncRuntime {
        target: target.clone(),
        coordinator: SnapshotSyncCoordinator::new(
            target.operator(),
            archive_root,
            local_state.current_device_id,
            resolve_app_path("GameSaveManager.cloud-v2-materialization.json"),
            3,
        )
        .excluding_games(excluded),
        targets,
        game_names: library
            .games
            .into_iter()
            .map(|game| (game.storage_key, game.name))
            .collect(),
        config: get_config()?,
    }))
}

fn sync_targets(
    profile: &DeviceProfile,
    library: &crate::config::SharedLibrary,
    changed: Option<&BTreeSet<String>>,
) -> BTreeMap<String, SnapshotSyncTarget> {
    profile
        .games
        .iter()
        .filter_map(|(game_id, settings)| {
            if !settings.cloud_sync_enabled || changed.is_some_and(|games| !games.contains(game_id))
            {
                return None;
            }
            settings.snapshot_sync_activation_revision.map(|revision| {
                (
                    game_id.clone(),
                    SnapshotSyncTarget {
                        activation_revision: revision,
                        local_baseline: settings.snapshot_sync_local_baseline.clone(),
                        retention_limit: library
                            .games
                            .iter()
                            .find(|game| game.storage_key == *game_id)
                            .and_then(|game| game.snapshot_retention)
                            .map(|policy| policy.automatic_snapshots_per_branch),
                        upload_new_archives: settings.sync_mode.auto_uploads_archives(),
                    },
                )
            })
        })
        .collect()
}

#[derive(Debug, Error)]
pub enum SnapshotSyncServiceError {
    #[error("Choose a local archive folder before using Snapshot Sync")]
    StorageLocationRequired,
    #[error("Snapshot Sync was cancelled")]
    Cancelled,
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error(transparent)]
    Backup(#[from] BackupError),
    #[error(transparent)]
    SnapshotSync(#[from] SnapshotSyncError),
    #[error(transparent)]
    Retention(#[from] super::CloudLibraryServiceError),
    #[error("Snapshot Sync failed for {}", describe_failures(.0))]
    Games(Vec<GameSyncFailure>),
}

#[derive(Debug)]
pub struct GameSyncFailure {
    pub game: String,
    pub error: String,
}

fn describe_failures(failures: &[GameSyncFailure]) -> String {
    failures
        .iter()
        .map(|failure| format!("{}: {}", failure.game, failure.error))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DeviceGameProfile, InitialCatchUpPolicy, SyncMode};

    fn uploaded(count: usize) -> SnapshotReconciliationOutcome {
        SnapshotReconciliationOutcome {
            published: 0,
            uploaded: count,
        }
    }

    #[tokio::test]
    async fn a_failing_game_does_not_stop_later_games() {
        let games = ["alpha", "broken", "omega"].map(|id| (id.to_string(), id.to_uppercase()));
        let mut visited = Vec::new();
        let result = reconcile_games(games, &CancellationToken::new(), |game_id| {
            visited.push(game_id.clone());
            async move {
                if game_id == "broken" {
                    Err(SnapshotSyncServiceError::StorageLocationRequired)
                } else {
                    Ok(uploaded(1))
                }
            }
        })
        .await;

        assert_eq!(visited, ["alpha", "broken", "omega"]);
        let Err(SnapshotSyncServiceError::Games(failures)) = result else {
            panic!("the failed game must be reported");
        };
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].game, "BROKEN");
    }

    #[tokio::test]
    async fn cancellation_ends_the_round_without_reporting_a_game_failure() {
        let games = ["alpha", "omega"].map(|id| (id.to_string(), id.to_string()));
        let mut visited = 0;
        let result = reconcile_games(games, &CancellationToken::new(), |_| {
            visited += 1;
            async {
                Err(SnapshotSyncServiceError::SnapshotSync(
                    SnapshotSyncError::Cancelled,
                ))
            }
        })
        .await;

        assert_eq!(visited, 1);
        assert!(matches!(result, Err(SnapshotSyncServiceError::Cancelled)));
    }

    #[tokio::test]
    async fn rate_limited_game_stops_reconciling_later_games() {
        let games = ["alpha", "beta", "gamma"].map(|id| (id.to_string(), id.to_uppercase()));
        let mut visited = Vec::new();
        let result = reconcile_games(games, &CancellationToken::new(), |game_id| {
            visited.push(game_id);
            async {
                Err(SnapshotSyncServiceError::SnapshotSync(
                    SnapshotSyncError::Manifest(
                        crate::cloud_sync::v2::ManifestRepositoryError::Transport(
                            opendal::Error::new(
                                opendal::ErrorKind::RateLimited,
                                "429 Too Many Requests",
                            ),
                        ),
                    ),
                ))
            }
        })
        .await;

        assert_eq!(visited, ["alpha"]);
        let error = result.expect_err("rate limit must stop the round with an error");
        assert_eq!(
            super::super::cloud_failure_kind(&error),
            super::super::CloudFailureKind::RateLimited
        );
        assert!(
            !matches!(error, SnapshotSyncServiceError::Games(_)),
            "rate limiting must propagate as a provider error instead of continuing per game"
        );
    }

    #[test]
    fn synchronized_profiles_with_boundaries_become_targets() {
        let mut profile = DeviceProfile {
            schema_version: crate::config::V2_CONFIG_SCHEMA_VERSION,
            device: crate::device::Device {
                id: "deck".into(),
                name: "Deck".into(),
                resources: Vec::new(),
                path_variables: Default::default(),
                next_resource_id: 0,
            },
            local_archive_root: None,
            games: Default::default(),
            private_favorites: Vec::new(),
            quick_action: Default::default(),
            behavior: serde_json::from_value(serde_json::json!({
                "extra_backup_when_apply": false,
                "confirm_before_apply_latest": true,
                "confirm_before_apply_snapshot": true,
                "prompt_when_auto_backup": false,
                "default_delete_before_apply": false,
                "add_new_to_favorites": false,
                "vn_scan_dirs": [],
                "max_auto_backup_count": 0,
                "max_extra_backup_count": 0,
                "compression_preset": "Fast"
            }))
            .unwrap(),
        };
        let game = |mode, revision: Option<u64>| DeviceGameProfile {
            visible: true,
            cloud_sync_enabled: revision.is_some(),
            sync_mode: mode,
            snapshot_sync_activation_revision: revision,
            snapshot_sync_local_baseline: Default::default(),
            initial_catch_up: InitialCatchUpPolicy::KeepRemote,
            live_save_process_name: None,
            live_save_snapshot_on_exit: false,
            game_path: None,
            binding: None,
            auto_backup: None,
            auto_backup_limit: None,
            save_units: Default::default(),
        };
        profile
            .games
            .insert("manual".into(), game(SyncMode::Manual, Some(3)));
        profile
            .games
            .insert("ready".into(), game(SyncMode::CloudBackup, Some(4)));
        profile
            .games
            .insert("live".into(), game(SyncMode::MultiDeviceSync, Some(5)));
        profile
            .games
            .insert("incomplete".into(), game(SyncMode::CloudBackup, None));

        let targets = sync_targets(
            &profile,
            &crate::config::SharedLibrary {
                preferences: None,
                schema_version: crate::config::V2_CONFIG_SCHEMA_VERSION,
                games: Vec::new(),
            },
            None,
        );

        assert_eq!(
            targets.keys().cloned().collect::<Vec<_>>(),
            vec!["live", "manual", "ready"]
        );
        assert_eq!(targets["live"].activation_revision, 5);
        assert_eq!(targets["ready"].activation_revision, 4);
        assert!(!targets["manual"].upload_new_archives);
        assert!(targets["ready"].upload_new_archives);
        assert!(targets["live"].upload_new_archives);

        let mut legacy = serde_json::to_value(game(SyncMode::MultiDeviceSync, Some(5))).unwrap();
        legacy["multi_device_sync_suspended"] = serde_json::json!(true);
        profile
            .games
            .insert("live".into(), serde_json::from_value(legacy).unwrap());
        let resumed = sync_targets(
            &profile,
            &crate::config::SharedLibrary {
                preferences: None,
                schema_version: crate::config::V2_CONFIG_SCHEMA_VERSION,
                games: Vec::new(),
            },
            None,
        );
        assert!(resumed["live"].upload_new_archives);
        assert!(profile.games["live"].sync_mode.checks_remote_progress());
    }
}
