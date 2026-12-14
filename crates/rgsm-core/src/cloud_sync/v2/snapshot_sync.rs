use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use opendal::Operator;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::{
    ArchiveIntegrity, ArchiveIntegrityError, CLOUD_MANIFEST_PATH, CloudArchiveMaterializer,
    CloudManifest, CloudManifestRepository, DeletionKind, DeletionRegistryError,
    DeletionRegistryRepository, GameManifest, ManifestError, ManifestRepositoryError,
    SharedLibraryRepository, SharedLibraryRepositoryError, SnapshotDeletionLifecycle,
    SnapshotDeletionLifecycleError, SnapshotNode, SnapshotRetentionPlanner,
    SnapshotRetentionPlannerError, SnapshotState,
};
use crate::backup::{GameSnapshots, Snapshot, archive_path};
use crate::device::DeviceId;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotReconciliationOutcome {
    pub published: usize,
    pub uploaded: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotReconcilePolicy {
    pub upload_new_archives: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionEnforcementOutcome {
    pub deleted: usize,
    pub tombstones: BTreeSet<String>,
}

pub struct SnapshotSyncCoordinator {
    operator: Operator,
    materializer: CloudArchiveMaterializer,
    local_archive_root: PathBuf,
    current_device_id: DeviceId,
    max_attempts: usize,
}

impl SnapshotSyncCoordinator {
    pub fn excluding_games(mut self, game_ids: BTreeSet<String>) -> Self {
        self.materializer = self.materializer.excluding_games(game_ids);
        self
    }
    pub fn new(
        operator: Operator,
        local_archive_root: PathBuf,
        current_device_id: DeviceId,
        progress_path: PathBuf,
        max_attempts: usize,
    ) -> Self {
        let max_attempts = max_attempts.max(1);
        Self {
            materializer: CloudArchiveMaterializer::new(
                operator.clone(),
                local_archive_root.clone(),
                current_device_id.clone(),
                progress_path,
                max_attempts,
            ),
            operator,
            local_archive_root,
            current_device_id,
            max_attempts,
        }
    }

    pub async fn reconcile_game(
        &self,
        game_id: &str,
        local: &GameSnapshots,
        activation_revision: u64,
        local_baseline: &BTreeSet<String>,
        cancellation: &CancellationToken,
    ) -> Result<SnapshotReconciliationOutcome, SnapshotSyncError> {
        self.reconcile_game_inner(
            game_id,
            local,
            activation_revision,
            local_baseline,
            cancellation,
            SnapshotReconcilePolicy {
                upload_new_archives: true,
            },
        )
        .await
    }

    pub async fn publish_local_game(
        &self,
        game_id: &str,
        local: &GameSnapshots,
        activation_revision: u64,
        local_baseline: &BTreeSet<String>,
        cancellation: &CancellationToken,
    ) -> Result<SnapshotReconciliationOutcome, SnapshotSyncError> {
        self.reconcile_game_inner(
            game_id,
            local,
            activation_revision,
            local_baseline,
            cancellation,
            SnapshotReconcilePolicy::default(),
        )
        .await
    }

    pub async fn reconcile_game_with_policy(
        &self,
        game_id: &str,
        local: &GameSnapshots,
        activation_revision: u64,
        local_baseline: &BTreeSet<String>,
        cancellation: &CancellationToken,
        policy: SnapshotReconcilePolicy,
    ) -> Result<SnapshotReconciliationOutcome, SnapshotSyncError> {
        self.reconcile_game_inner(
            game_id,
            local,
            activation_revision,
            local_baseline,
            cancellation,
            policy,
        )
        .await
    }

    async fn reconcile_game_inner(
        &self,
        game_id: &str,
        local: &GameSnapshots,
        activation_revision: u64,
        local_baseline: &BTreeSet<String>,
        cancellation: &CancellationToken,
        policy: SnapshotReconcilePolicy,
    ) -> Result<SnapshotReconciliationOutcome, SnapshotSyncError> {
        self.ensure_active_or_converge_deleted_game(game_id).await?;
        let mut manifest = self.repository().load().await?;
        let order = publication_order(&manifest, game_id, local)?;
        let locally_reported = manifest
            .games
            .get(game_id)
            .and_then(|game| game.local_archives.get(&self.current_device_id))
            .cloned()
            .unwrap_or_default();
        let mut nodes: Vec<(&Snapshot, Option<u64>)> = order
            .iter()
            .map(|snapshot| {
                let inherited_ancestor = local_baseline.contains(&snapshot.date);
                (snapshot, inherited_ancestor.then_some(activation_revision))
            })
            .collect();
        for snapshot in &local.backups {
            if local_baseline.contains(&snapshot.date)
                || locally_reported.contains(&snapshot.date)
                || order.iter().any(|ordered| ordered.date == snapshot.date)
                || !self.local_path(game_id, snapshot).is_file()
            {
                continue;
            }
            nodes.push((snapshot, None));
        }
        if cancellation.is_cancelled() {
            return Err(SnapshotSyncError::Cancelled);
        }
        let mut outcome = SnapshotReconciliationOutcome {
            published: nodes.len(),
            ..Default::default()
        };
        if nodes.is_empty() {
            self.publish_current_head(game_id, local).await?;
            manifest = self.repository().load().await?;
        } else {
            // Commit the first new archive with its metadata. A backlog still
            // checkpoints each transfer so one failure cannot replay the batch.
            let upload = order.iter().find(|snapshot| {
                policy.upload_new_archives
                    && manifest.revision >= activation_revision
                    && !local_baseline.contains(&snapshot.date)
                    && self.local_path(game_id, snapshot).is_file()
            });
            manifest = self
                .publish_local_nodes(
                    game_id,
                    &nodes,
                    Some(local),
                    upload.map(|snapshot| (manifest, snapshot.date.as_str())),
                )
                .await?;
            outcome.uploaded = usize::from(upload.is_some());
        }
        if policy.upload_new_archives {
            let upload_ids = manifest
                .games
                .get(game_id)
                .map(|game| {
                    game.snapshots
                        .values()
                        .filter(|node| {
                            node.catalog_revision > activation_revision
                                && !local_baseline.contains(&node.snapshot_id)
                                && game
                                    .local_archives
                                    .get(&self.current_device_id)
                                    .is_some_and(|items| items.contains(&node.snapshot_id))
                                && matches!(
                                    &node.state,
                                    SnapshotState::Live(live) if !live.cloud_archive_verified && !live.cloud_evicted
                                )
                        })
                        .map(|node| node.snapshot_id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for snapshot_id in upload_ids {
                if cancellation.is_cancelled() {
                    return Err(SnapshotSyncError::Cancelled);
                }
                self.materializer.upload(game_id, &snapshot_id).await?;
                outcome.uploaded += 1;
            }
        }

        Ok(outcome)
    }

    pub fn materializer(&self) -> &CloudArchiveMaterializer {
        &self.materializer
    }

    pub async fn resume_pending(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<usize, SnapshotSyncError> {
        Ok(self
            .materializer
            .resume_pending(cancellation)
            .await?
            .map_or(0, |outcome| outcome.downloaded))
    }

    pub async fn converge_local_tombstones(
        &self,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, SnapshotSyncError> {
        Ok(self.materializer.converge_local_tombstones().await?)
    }

    pub async fn enforce_retention(
        &self,
        game_id: &str,
        automatic_snapshots_per_branch: u32,
    ) -> Result<RetentionEnforcementOutcome, SnapshotSyncError> {
        self.enforce_retention_inner(game_id, Some(automatic_snapshots_per_branch), false)
            .await
    }

    /// Enforce the current Shared Library retention policy for `game_id`.
    ///
    /// Already-committed `PendingTombstone` items owned by this device always
    /// finish cleanup. Before creating each new `PendingTombstone`, the live
    /// remote `SharedLibrary` is reloaded so disabling retention or raising the
    /// limit on another device stops or replans the remaining batch.
    pub async fn enforce_shared_retention(
        &self,
        game_id: &str,
    ) -> Result<RetentionEnforcementOutcome, SnapshotSyncError> {
        let initial_limit =
            match SharedLibraryRepository::new(self.operator.clone(), self.max_attempts)
                .load()
                .await
            {
                Ok(library) => library
                    .games
                    .iter()
                    .find(|game| game.storage_key == game_id)
                    .and_then(|game| game.snapshot_retention)
                    .map(|policy| policy.automatic_snapshots_per_branch),
                Err(SharedLibraryRepositoryError::Missing) => None,
                Err(error) => return Err(error.into()),
            };
        self.enforce_retention_inner(game_id, initial_limit, true)
            .await
    }

    async fn enforce_retention_inner(
        &self,
        game_id: &str,
        initial_limit: Option<u32>,
        verify_shared_policy: bool,
    ) -> Result<RetentionEnforcementOutcome, SnapshotSyncError> {
        self.materializer.ensure_game_allowed(game_id)?;
        let lifecycle = SnapshotDeletionLifecycle::new(
            self.operator.clone(),
            self.local_archive_root.clone(),
            self.current_device_id.clone(),
            self.max_attempts,
        );
        let mut manifest = self.repository().load().await?;
        let pending = manifest
            .games
            .get(game_id)
            .map(|game| {
                game.snapshots
                    .values()
                    .filter(|node| {
                        matches!(
                            &node.state,
                            SnapshotState::PendingTombstone(pending)
                                if pending.kind == DeletionKind::Retention
                                    && pending.acting_device == self.current_device_id
                        )
                    })
                    .map(|node| node.snapshot_id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut deleted = 0;
        for snapshot_id in pending {
            lifecycle
                .delete_retention_snapshot(game_id, &snapshot_id)
                .await?;
            deleted += 1;
        }

        if let Some(mut current_limit) = initial_limit {
            let mut replans = 0usize;
            'retention: loop {
                manifest = if replans == 0 {
                    self.repository().load().await?
                } else {
                    self.repository().load_fresh().await?
                };
                let Some(game) = manifest.games.get(game_id) else {
                    break;
                };
                let plan = SnapshotRetentionPlanner::plan(game, current_limit as usize)?;
                if plan.candidates.is_empty() {
                    break;
                }
                for snapshot_id in &plan.candidates {
                    if verify_shared_policy {
                        match self.live_retention_limit(game_id).await? {
                            LiveRetentionPolicy::Unchanged => {}
                            LiveRetentionPolicy::Disabled => break 'retention,
                            LiveRetentionPolicy::Limit(limit) if limit == current_limit => {}
                            LiveRetentionPolicy::Limit(limit) => {
                                current_limit = limit;
                                replans += 1;
                                if replans > self.max_attempts {
                                    break 'retention;
                                }
                                continue 'retention;
                            }
                        }
                    }
                    lifecycle
                        .delete_retention_snapshot(game_id, snapshot_id)
                        .await?;
                    deleted += 1;
                }
                break;
            }
        }
        let tombstones = if deleted > 0 {
            self.materializer
                .converge_local_tombstones()
                .await?
                .remove(game_id)
                .unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        Ok(RetentionEnforcementOutcome {
            deleted,
            tombstones,
        })
    }

    async fn live_retention_limit(
        &self,
        game_id: &str,
    ) -> Result<LiveRetentionPolicy, SnapshotSyncError> {
        let shared = SharedLibraryRepository::new(self.operator.clone(), self.max_attempts);
        match shared.load_fresh().await {
            Ok(library) => Ok(
                match library
                    .games
                    .iter()
                    .find(|game| game.storage_key == game_id)
                    .and_then(|game| game.snapshot_retention)
                {
                    Some(policy) => {
                        LiveRetentionPolicy::Limit(policy.automatic_snapshots_per_branch)
                    }
                    None => LiveRetentionPolicy::Disabled,
                },
            ),
            Err(SharedLibraryRepositoryError::Missing) => Ok(LiveRetentionPolicy::Unchanged),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn publish_local_node(
        &self,
        game_id: &str,
        snapshot: &Snapshot,
        inherited_revision: Option<u64>,
    ) -> Result<(), SnapshotSyncError> {
        self.publish_local_nodes(game_id, &[(snapshot, inherited_revision)], None, None)
            .await?;
        Ok(())
    }

    /// Publish Snapshot nodes, and this Device's head when `head_of` is given,
    /// in one Manifest write. Every write costs a fresh read of the Manifest
    /// and the deletion registry, so a round writes once instead of per node.
    async fn publish_local_nodes(
        &self,
        game_id: &str,
        nodes: &[(&Snapshot, Option<u64>)],
        head_of: Option<&GameSnapshots>,
        upload: Option<(CloudManifest, &str)>,
    ) -> Result<CloudManifest, SnapshotSyncError> {
        self.ensure_active_or_converge_deleted_game(game_id).await?;
        let mut prepared = Vec::with_capacity(nodes.len());
        for (snapshot, inherited_revision) in nodes {
            let integrity = self.local_integrity(game_id, snapshot).await?;
            prepared.push((*snapshot, integrity, *inherited_revision));
        }
        let publish = |manifest: &mut CloudManifest| {
            for (snapshot, integrity, inherited_revision) in &prepared {
                let catalog_revision =
                    inherited_revision.unwrap_or(manifest.revision.checked_add(1).ok_or_else(
                        || ManifestError::SnapshotContentConflict(snapshot.date.clone()),
                    )?);
                let game = manifest.game_mut(game_id);
                if let Some(existing) = game.snapshots.get_mut(&snapshot.date) {
                    merge_local_snapshot(existing, snapshot, integrity.clone())?;
                } else {
                    let mut node = SnapshotNode::from_snapshot(snapshot, integrity.clone());
                    node.catalog_revision = catalog_revision;
                    game.upsert_live(node)?;
                }
                game.report_local_archive(
                    self.current_device_id.clone(),
                    snapshot.date.clone(),
                    integrity.is_some(),
                );
            }
            if let Some(local) = head_of {
                advertise_head(
                    manifest.game_mut(game_id),
                    &self.current_device_id,
                    local.head_for_device(&self.current_device_id),
                );
            }
            Ok(())
        };
        if let Some((mut draft, id)) = upload {
            // Validate before sending bytes, then replay against the latest
            // manifest after the transfer, preserving other devices' edits.
            publish(&mut draft)?;
            draft.validate()?;
            return Ok(self
                .materializer
                .upload_and_publish(&draft, game_id, id, publish)
                .await?);
        }
        let manifest = self.repository().mutate(publish).await?;
        self.ensure_active_or_converge_deleted_game_after_write(game_id)
            .await?;
        Ok(manifest)
    }

    pub async fn upload_local_snapshot(
        &self,
        game_id: &str,
        snapshot: &Snapshot,
        local: &GameSnapshots,
    ) -> Result<(), SnapshotSyncError> {
        self.converge_local_tombstones().await?;
        let manifest = self.repository().load().await?;
        let mut known: BTreeSet<_> = manifest
            .games
            .get(game_id)
            .map(|game| game.snapshots.keys().cloned().collect())
            .unwrap_or_default();
        let mut order = Vec::new();
        if known.contains(&snapshot.date) {
            order.push(snapshot.clone());
        } else {
            let snapshots = local
                .backups
                .iter()
                .map(|item| (item.date.clone(), item))
                .collect();
            visit_snapshot(
                &snapshot.date,
                &snapshots,
                &mut HashSet::new(),
                &mut known,
                &mut order,
            )?;
        }
        let nodes: Vec<_> = order.iter().map(|item| (item, None)).collect();
        self.publish_local_nodes(
            game_id,
            &nodes,
            Some(local),
            Some((manifest, &snapshot.date)),
        )
        .await?;
        Ok(())
    }

    pub async fn publish_current_head(
        &self,
        game_id: &str,
        local: &GameSnapshots,
    ) -> Result<(), SnapshotSyncError> {
        self.ensure_active_or_converge_deleted_game(game_id).await?;
        let head = local.head_for_device(&self.current_device_id).cloned();
        let manifest = self.repository().load().await?;
        let Some(game) = manifest.games.get(game_id) else {
            return Ok(());
        };
        let advertised = game.device_heads.get(&self.current_device_id);
        match head.as_deref() {
            None if advertised.is_none() => return Ok(()),
            Some(head) if advertised.map(String::as_str) == Some(head) => return Ok(()),
            Some(head) if !game.snapshots.contains_key(head) => return Ok(()),
            _ => {}
        }
        let game_id = game_id.to_string();
        let cleanup_game_id = game_id.clone();
        let current_device_id = self.current_device_id.clone();
        self.repository()
            .mutate(move |manifest| {
                let game = manifest
                    .games
                    .get_mut(&game_id)
                    .ok_or_else(|| ManifestError::MissingGame(game_id.clone()))?;
                match &head {
                    Some(head) => {
                        if !game.snapshots.contains_key(head) {
                            return Err(ManifestError::MissingSnapshot(head.clone()));
                        }
                        game.set_head(current_device_id.clone(), head.clone());
                    }
                    None => game.clear_head(&current_device_id),
                }
                Ok(())
            })
            .await?;
        self.ensure_active_or_converge_deleted_game_after_write(&cleanup_game_id)
            .await?;
        Ok(())
    }

    async fn ensure_active_or_converge_deleted_game(
        &self,
        game_id: &str,
    ) -> Result<(), SnapshotSyncError> {
        self.check_game_deletion(game_id, false).await
    }

    async fn ensure_active_or_converge_deleted_game_after_write(
        &self,
        game_id: &str,
    ) -> Result<(), SnapshotSyncError> {
        self.check_game_deletion(game_id, true).await
    }

    async fn check_game_deletion(
        &self,
        game_id: &str,
        fresh: bool,
    ) -> Result<(), SnapshotSyncError> {
        self.materializer.ensure_game_allowed(game_id)?;
        let registry = DeletionRegistryRepository::new(self.operator.clone(), self.max_attempts);
        let checked = if fresh {
            registry
                .ensure_active_and_converge_game_archives_fresh(&self.current_device_id, game_id)
                .await
        } else {
            registry
                .ensure_active_and_converge_game_archives(&self.current_device_id, game_id)
                .await
        };
        match checked {
            Ok(()) => Ok(()),
            Err(DeletionRegistryError::GameDeleted(_)) => {
                let deleted_game_id = game_id.to_string();
                let manifest_game_id = deleted_game_id.clone();
                self.repository()
                    .mutate(move |manifest| {
                        manifest.games.remove(&manifest_game_id);
                        Ok(())
                    })
                    .await?;
                Err(SnapshotSyncError::DeletionRegistry(
                    DeletionRegistryError::GameDeleted(deleted_game_id),
                ))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn repository(&self) -> CloudManifestRepository<super::OpenDalManifestTransport> {
        CloudManifestRepository::new(
            self.operator.clone(),
            CLOUD_MANIFEST_PATH,
            self.max_attempts,
        )
    }

    async fn local_integrity(
        &self,
        game_id: &str,
        snapshot: &Snapshot,
    ) -> Result<Option<ArchiveIntegrity>, SnapshotSyncError> {
        let path = self.local_path(game_id, snapshot);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(
            tokio::task::spawn_blocking(move || ArchiveIntegrity::from_file(&path))
                .await
                .map_err(|error| SnapshotSyncError::HashTask(error.to_string()))??,
        ))
    }

    pub(crate) fn local_path(&self, game_id: &str, snapshot: &Snapshot) -> PathBuf {
        archive_path(
            &self.local_archive_root.join(game_id),
            &snapshot.date,
            snapshot.archive_format,
            snapshot.archive_name.as_deref(),
        )
    }
}

/// A head that points at a Snapshot the Manifest does not hold yet is left
/// alone: it is advertised once that Snapshot is published.
fn advertise_head(game: &mut GameManifest, device_id: &DeviceId, head: Option<&String>) {
    let advertised = game.device_heads.get(device_id);
    match head {
        Some(head) if game.snapshots.contains_key(head) => {
            if advertised != Some(head) {
                game.set_head(device_id.clone(), head.clone());
            }
        }
        Some(_) => {}
        None if advertised.is_some() => game.clear_head(device_id),
        None => {}
    }
}

fn merge_local_snapshot(
    existing: &mut SnapshotNode,
    local: &Snapshot,
    integrity: Option<ArchiveIntegrity>,
) -> Result<(), ManifestError> {
    let SnapshotState::Live(live) = &mut existing.state else {
        return Err(ManifestError::TombstoneResurrection(local.date.clone()));
    };
    if existing.parent != local.parent
        || existing.archive_format != local.archive_format
        || existing.archive_name != local.archive_name
        || live.created_by != local.created_by
        || matches!(
            (&live.integrity, &integrity),
            (Some(expected), Some(actual)) if expected != actual
        )
    {
        return Err(ManifestError::SnapshotContentConflict(local.date.clone()));
    }
    if live.integrity.is_none() {
        live.integrity = integrity;
    }
    // Older catalogs may provide no origin. Only fill missing metadata; a new
    // holder never replaces an already recorded creator or creation timestamp.
    existing.created_at = existing.created_at.or(local.created_at);
    if existing.device_id.is_none() {
        existing.device_id = local.device_id.clone();
    }
    Ok(())
}

/// Return missing local nodes in parent-before-child order.
///
/// All local snapshots absent from the remote manifest are published,
/// including baseline entries. Baseline nodes receive the activation
/// revision as their catalog revision, which suppresses automatic
/// archive upload while still making progress visible to other Devices.
fn publication_order(
    manifest: &CloudManifest,
    game_id: &str,
    local: &GameSnapshots,
) -> Result<Vec<Snapshot>, SnapshotSyncError> {
    let remote = manifest.games.get(game_id);
    let known: BTreeSet<String> = remote
        .map(|game| game.snapshots.keys().cloned().collect())
        .unwrap_or_default();
    let snapshots = local
        .backups
        .iter()
        .map(|snapshot| (snapshot.date.clone(), snapshot))
        .collect::<BTreeMap<_, _>>();
    let mut visiting = HashSet::new();
    let mut emitted = known.clone();
    let mut order = Vec::new();
    for snapshot in &local.backups {
        if known.contains(&snapshot.date) {
            continue;
        }
        visit_snapshot(
            &snapshot.date,
            &snapshots,
            &mut visiting,
            &mut emitted,
            &mut order,
        )?;
    }
    Ok(order)
}

fn visit_snapshot(
    snapshot_id: &str,
    snapshots: &BTreeMap<String, &Snapshot>,
    visiting: &mut HashSet<String>,
    emitted: &mut BTreeSet<String>,
    order: &mut Vec<Snapshot>,
) -> Result<(), SnapshotSyncError> {
    if emitted.contains(snapshot_id) {
        return Ok(());
    }
    if !visiting.insert(snapshot_id.to_string()) {
        return Err(SnapshotSyncError::LocalParentCycle(snapshot_id.to_string()));
    }
    let snapshot = snapshots
        .get(snapshot_id)
        .ok_or_else(|| SnapshotSyncError::MissingLocalAncestor(snapshot_id.to_string()))?;
    if let Some(parent) = &snapshot.parent {
        visit_snapshot(parent, snapshots, visiting, emitted, order)?;
    }
    visiting.remove(snapshot_id);
    emitted.insert(snapshot_id.to_string());
    order.push((*snapshot).clone());
    Ok(())
}

#[derive(Debug, Error)]
pub enum SnapshotSyncError {
    #[error("Local Snapshot graph is missing ancestor {0}")]
    MissingLocalAncestor(String),
    #[error("Local Snapshot parent cycle contains {0}")]
    LocalParentCycle(String),
    #[error("Snapshot Sync was cancelled")]
    Cancelled,
    #[error("Snapshot hash task failed: {0}")]
    HashTask(String),
    #[error(transparent)]
    Integrity(#[from] ArchiveIntegrityError),
    #[error(transparent)]
    Manifest(ManifestRepositoryError),
    #[error(transparent)]
    ManifestGraph(#[from] ManifestError),
    #[error(transparent)]
    Materialization(#[from] super::MaterializationError),
    #[error(transparent)]
    Retention(#[from] SnapshotRetentionPlannerError),
    #[error(transparent)]
    Deletion(#[from] SnapshotDeletionLifecycleError),
    #[error(transparent)]
    DeletionRegistry(#[from] DeletionRegistryError),
    #[error(transparent)]
    ConflictReview(#[from] super::ConflictReviewError),
    #[error(transparent)]
    SharedLibrary(#[from] SharedLibraryRepositoryError),
}

enum LiveRetentionPolicy {
    Unchanged,
    Disabled,
    Limit(u32),
}

impl From<ManifestRepositoryError> for SnapshotSyncError {
    fn from(error: ManifestRepositoryError) -> Self {
        match error {
            ManifestRepositoryError::Manifest(error) => Self::ManifestGraph(error),
            error => Self::Manifest(error),
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::backup::{ArchiveFormat, CreatedBy};
    use crate::cloud_sync::v2::{GameManifest, SnapshotState, cloud_archive_path};

    fn snapshot(id: &str, parent: Option<&str>) -> Snapshot {
        Snapshot {
            date: id.into(),
            describe: id.into(),
            path: String::new(),
            archive_name: None,
            archive_format: ArchiveFormat::Zip,
            size: 0,
            parent: parent.map(str::to_string),
            archive_hash: None,
            created_at: None,
            device_id: Some("deck".into()),
            created_by: CreatedBy::Manual,
        }
    }

    async fn write_manifest(operator: &Operator, manifest: &CloudManifest) {
        operator
            .write(
                CLOUD_MANIFEST_PATH,
                serde_json::to_vec_pretty(manifest).unwrap(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn baseline_ancestors_are_catalogued_but_only_new_snapshots_upload() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();
        std::fs::write(
            archive_path(&game_root, "baseline", ArchiveFormat::Zip, None),
            b"baseline",
        )
        .unwrap();
        std::fs::write(
            archive_path(&game_root, "new", ArchiveFormat::Zip, None),
            b"new",
        )
        .unwrap();
        let mut manifest = CloudManifest {
            revision: 5,
            ..Default::default()
        };
        manifest
            .games
            .insert("game".into(), GameManifest::new("game"));
        write_manifest(&operator, &manifest).await;
        let mut local = GameSnapshots::new("Game");
        local.backups = vec![
            snapshot("baseline", None),
            snapshot("new", Some("baseline")),
        ];
        local.set_head_for_device("deck".into(), Some("new".into()));
        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "deck".into(),
            root.path().join("progress.json"),
            2,
        );

        let outcome = coordinator
            .reconcile_game(
                "game",
                &local,
                5,
                &BTreeSet::from(["baseline".into()]),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            SnapshotReconciliationOutcome {
                published: 2,
                uploaded: 1,
            }
        );
        let stored = coordinator.repository().load().await.unwrap();
        assert_eq!(
            stored.revision, 6,
            "publish the new archive and head together"
        );
        let game = &stored.games["game"];
        assert_eq!(game.snapshots["baseline"].catalog_revision, 5);
        assert!(!matches!(
            &game.snapshots["baseline"].state,
            SnapshotState::Live(live) if live.cloud_archive_verified
        ));
        assert!(matches!(
            &game.snapshots["new"].state,
            SnapshotState::Live(live) if live.cloud_archive_verified
        ));
        assert_eq!(game.device_heads["deck"], "new");
        assert!(
            operator
                .read(&cloud_archive_path("game", "baseline", ArchiveFormat::Zip, None).unwrap())
                .await
                .is_err()
        );
        assert!(
            operator
                .read(&cloud_archive_path("game", "new", ArchiveFormat::Zip, None).unwrap())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn reconciliation_leaves_remote_archives_until_the_player_requests_one() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let mut manifest = CloudManifest {
            revision: 6,
            ..Default::default()
        };
        let mut game = GameManifest::new("game");
        for (id, parent, revision, bytes) in [
            ("old", None, 5, b"old".as_slice()),
            ("new", Some("old"), 6, b"new".as_slice()),
        ] {
            let fixture = root.path().join(format!("{id}.zip"));
            std::fs::write(&fixture, bytes).unwrap();
            let mut node = SnapshotNode::live(
                id,
                parent.map(str::to_string),
                ArchiveIntegrity::from_file(&fixture).unwrap(),
                CreatedBy::Manual,
            );
            node.catalog_revision = revision;
            let SnapshotState::Live(live) = &mut node.state else {
                unreachable!()
            };
            live.cloud_archive_verified = true;
            game.upsert_live(node).unwrap();
            operator
                .write(
                    &cloud_archive_path("game", id, ArchiveFormat::Zip, None).unwrap(),
                    bytes.to_vec(),
                )
                .await
                .unwrap();
        }
        game.set_head("pc".into(), "new".into());
        manifest.games.insert("game".into(), game);
        write_manifest(&operator, &manifest).await;
        let coordinator = SnapshotSyncCoordinator::new(
            operator,
            archive_root.clone(),
            "deck".into(),
            root.path().join("progress.json"),
            2,
        );

        let publish_only = coordinator
            .publish_local_game(
                "game",
                &GameSnapshots::new("Game"),
                5,
                &BTreeSet::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(publish_only, SnapshotReconciliationOutcome::default());
        assert!(
            !archive_path(&archive_root.join("game"), "new", ArchiveFormat::Zip, None).exists()
        );

        let outcome = coordinator
            .reconcile_game(
                "game",
                &GameSnapshots::new("Game"),
                5,
                &BTreeSet::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(outcome, SnapshotReconciliationOutcome::default());
        assert!(
            !archive_path(&archive_root.join("game"), "old", ArchiveFormat::Zip, None).exists()
        );
        assert!(
            !archive_path(&archive_root.join("game"), "new", ArchiveFormat::Zip, None).exists()
        );
        coordinator
            .materializer()
            .download("game", "new")
            .await
            .unwrap();
        assert!(
            archive_path(&archive_root.join("game"), "new", ArchiveFormat::Zip, None).is_file()
        );
    }

    #[tokio::test]
    async fn retention_enforcement_uses_global_tombstones_and_keeps_each_head() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();
        let mut game = GameManifest::new("game");
        for (id, parent) in [("old", None), ("kept", Some("old")), ("head", Some("kept"))] {
            let local_path = archive_path(&game_root, id, ArchiveFormat::Zip, None);
            std::fs::write(&local_path, id.as_bytes()).unwrap();
            let mut node = SnapshotNode::live(
                id,
                parent.map(str::to_string),
                ArchiveIntegrity::from_file(&local_path).unwrap(),
                CreatedBy::Timer,
            );
            let SnapshotState::Live(live) = &mut node.state else {
                unreachable!()
            };
            live.cloud_archive_verified = true;
            game.upsert_live(node).unwrap();
            game.report_local_archive("deck".into(), id.into(), true);
            operator
                .write(
                    &cloud_archive_path("game", id, ArchiveFormat::Zip, None).unwrap(),
                    id.as_bytes().to_vec(),
                )
                .await
                .unwrap();
        }
        game.set_head("deck".into(), "head".into());
        let mut manifest = CloudManifest::default();
        manifest.games.insert("game".into(), game);
        write_manifest(&operator, &manifest).await;
        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "deck".into(),
            root.path().join("progress.json"),
            2,
        );

        let outcome = coordinator.enforce_retention("game", 1).await.unwrap();

        assert_eq!(outcome.deleted, 1);
        assert_eq!(outcome.tombstones, BTreeSet::from(["old".into()]));
        let stored = coordinator.repository().load().await.unwrap();
        assert!(matches!(
            stored.games["game"].snapshots["old"].state,
            SnapshotState::FinalTombstone {
                kind: DeletionKind::Retention
            }
        ));
        assert!(stored.games["game"].snapshots["kept"].state.is_live());
        assert!(stored.games["game"].snapshots["head"].state.is_live());
        assert!(!archive_path(&game_root, "old", ArchiveFormat::Zip, None).exists());
        assert!(
            !operator
                .exists(&cloud_archive_path("game", "old", ArchiveFormat::Zip, None).unwrap())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn interrupted_publication_retries_the_same_archive_from_local_history() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("pc");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();
        std::fs::write(
            archive_path(&game_root, "new", ArchiveFormat::Zip, None),
            b"new",
        )
        .unwrap();
        let mut manifest = CloudManifest::default();
        manifest
            .games
            .insert("game".into(), GameManifest::new("game"));
        write_manifest(&operator, &manifest).await;
        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "pc".into(),
            root.path().join("progress.json"),
            2,
        );
        let mut local = GameSnapshots::new("game");
        let snapshot = snapshot("new", None);
        local.backups.push(snapshot.clone());

        let key = cloud_archive_path("game", "new", ArchiveFormat::Zip, None).unwrap();
        // The plan is readable, but the fresh read needed to commit is unavailable.
        crate::cloud_sync::v2::with_read_round(async {
            coordinator.repository().load().await.unwrap();
            operator.delete(CLOUD_MANIFEST_PATH).await.unwrap();
            coordinator
                .upload_local_snapshot("game", &snapshot, &local)
                .await
                .unwrap_err();
            assert_eq!(operator.read(&key).await.unwrap().to_vec(), b"new");
            assert!(!operator.exists(CLOUD_MANIFEST_PATH).await.unwrap());
        })
        .await;

        write_manifest(&operator, &manifest).await;
        let resumed = coordinator
            .reconcile_game(
                "game",
                &local,
                0,
                &BTreeSet::new(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(resumed.uploaded, 1);

        let stored = coordinator.repository().load().await.unwrap();
        assert_eq!(stored.revision, 1);
        assert_eq!(stored.games["game"].snapshots.len(), 1);
        let SnapshotState::Live(live) = &stored.games["game"].snapshots["new"].state else {
            panic!("snapshot should be published live");
        };
        assert!(live.cloud_archive_verified);
        assert!(stored.games["game"].local_archives["pc"].contains("new"));
        assert_eq!(operator.read(&key).await.unwrap().to_vec(), b"new");
    }

    #[tokio::test]
    async fn upload_publishes_missing_ancestors_with_selected_snapshot() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("pc");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();
        std::fs::write(
            archive_path(&game_root, "root", ArchiveFormat::Zip, None),
            b"root",
        )
        .unwrap();
        std::fs::write(
            archive_path(&game_root, "child", ArchiveFormat::Zip, None),
            b"child",
        )
        .unwrap();
        let mut manifest = CloudManifest::default();
        manifest
            .games
            .insert("game".into(), GameManifest::new("game"));
        write_manifest(&operator, &manifest).await;
        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "pc".into(),
            root.path().join("progress.json"),
            2,
        );
        let mut local = GameSnapshots::new("game");
        let root_snapshot = snapshot("root", None);
        let child = snapshot("child", Some("root"));
        local.backups.push(root_snapshot);
        local.backups.push(child.clone());
        local.set_head_for_device("pc".into(), Some("child".into()));

        coordinator
            .upload_local_snapshot("game", &child, &local)
            .await
            .unwrap();

        let stored = coordinator.repository().load().await.unwrap();
        let game = &stored.games["game"];
        assert!(game.snapshots["root"].state.is_live());
        assert!(game.snapshots["child"].state.is_live());
        assert_eq!(game.snapshots["child"].parent.as_deref(), Some("root"));
        assert_eq!(game.device_heads["pc"], "child");
        assert_eq!(
            stored.revision, 1,
            "publish ancestors, head and the uploaded archive together"
        );
        let SnapshotState::Live(child_live) = &game.snapshots["child"].state else {
            panic!("child should be live");
        };
        let SnapshotState::Live(root_live) = &game.snapshots["root"].state else {
            panic!("root should be live");
        };
        assert!(child_live.cloud_archive_verified);
        assert!(!root_live.cloud_archive_verified);
        assert!(
            operator
                .exists(&cloud_archive_path("game", "child", ArchiveFormat::Zip, None).unwrap())
                .await
                .unwrap()
        );
        assert!(
            !operator
                .exists(&cloud_archive_path("game", "root", ArchiveFormat::Zip, None).unwrap())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn upload_rejects_same_identity_with_different_content() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();
        let first = archive_path(&game_root, "same", ArchiveFormat::Zip, None);
        std::fs::write(&first, b"first-device").unwrap();
        let mut game = GameManifest::new("game");
        let mut node = SnapshotNode::live(
            "same",
            None,
            ArchiveIntegrity::from_file(&first).unwrap(),
            CreatedBy::Manual,
        );
        let SnapshotState::Live(live) = &mut node.state else {
            unreachable!()
        };
        live.cloud_archive_verified = true;
        game.upsert_live(node).unwrap();
        let mut manifest = CloudManifest::default();
        manifest.games.insert("game".into(), game);
        write_manifest(&operator, &manifest).await;

        std::fs::write(&first, b"second-device-bytes").unwrap();
        let mut local = GameSnapshots::new("Game");
        local.backups.push(snapshot("same", None));
        let coordinator = SnapshotSyncCoordinator::new(
            operator,
            archive_root,
            "laptop".into(),
            root.path().join("progress.json"),
            2,
        );

        let error = coordinator
            .upload_local_snapshot("game", &local.backups[0], &local)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SnapshotSyncError::ManifestGraph(ManifestError::SnapshotContentConflict(id))
                if id == "same"
        ));
    }

    #[test]
    fn divergent_progress_remains_distinct_in_the_shared_graph() {
        // Transfer policy must not flatten distinct branches into one chosen head.
        let mut game = GameManifest::new("game");
        let root = temp_dir::TempDir::new().unwrap();
        for (id, parent) in [("a", None), ("b", Some("a")), ("c", None)] {
            let fixture = root.path().join(format!("{id}.zip"));
            std::fs::write(&fixture, id.as_bytes()).unwrap();
            let mut node = SnapshotNode::live(
                id,
                parent.map(str::to_string),
                ArchiveIntegrity::from_file(&fixture).unwrap(),
                CreatedBy::Manual,
            );
            let SnapshotState::Live(live) = &mut node.state else {
                unreachable!()
            };
            live.cloud_archive_verified = true;
            game.upsert_live(node).unwrap();
        }
        game.set_head("pc".into(), "a".into());
        game.set_head("deck".into(), "b".into());
        game.set_head("other".into(), "c".into());

        assert_eq!(
            game.maximal_heads().unwrap(),
            BTreeSet::from(["b".into(), "c".into()])
        );
    }

    #[tokio::test]
    async fn interrupted_retention_pending_tombstone_resumes_to_final() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();

        let mut game = GameManifest::new("game");
        for (id, parent) in [("old", None), ("head", Some("old"))] {
            let local_file = archive_path(&game_root, id, ArchiveFormat::Zip, None);
            std::fs::write(&local_file, id.as_bytes()).unwrap();
            let mut node = SnapshotNode::live(
                id,
                parent.map(str::to_string),
                ArchiveIntegrity::from_file(&local_file).unwrap(),
                CreatedBy::Timer,
            );
            let SnapshotState::Live(live) = &mut node.state else {
                unreachable!()
            };
            live.cloud_archive_verified = true;
            game.upsert_live(node).unwrap();
            game.report_local_archive("deck".into(), id.into(), true);
            operator
                .write(
                    &cloud_archive_path("game", id, ArchiveFormat::Zip, None).unwrap(),
                    id.as_bytes().to_vec(),
                )
                .await
                .unwrap();
        }
        game.set_head("deck".into(), "head".into());
        // Simulate an interrupted retention deletion: PendingTombstone is durable
        // on the remote manifest, while local and cloud archives still exist.
        game.begin_deletion("old", "deck", DeletionKind::Retention)
            .unwrap();
        let mut manifest = CloudManifest::default();
        manifest.games.insert("game".into(), game);
        write_manifest(&operator, &manifest).await;

        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "deck".into(),
            root.path().join("progress.json"),
            2,
        );
        let outcome = coordinator.enforce_retention("game", 1).await.unwrap();
        assert_eq!(outcome.deleted, 1);
        assert_eq!(outcome.tombstones, BTreeSet::from(["old".into()]));
        let stored = coordinator.repository().load().await.unwrap();
        assert!(matches!(
            stored.games["game"].snapshots["old"].state,
            SnapshotState::FinalTombstone {
                kind: DeletionKind::Retention
            }
        ));
        assert!(!archive_path(&game_root, "old", ArchiveFormat::Zip, None).exists());
        assert!(
            !operator
                .exists(&cloud_archive_path("game", "old", ArchiveFormat::Zip, None).unwrap())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn enforce_shared_retention_stops_when_remote_policy_is_disabled_or_raised() {
        let operator = crate::cloud_sync::v2::test_support::seeded_memory_operator().await;
        let root = temp_dir::TempDir::new().unwrap();
        let archive_root = root.path().join("deck");
        let game_root = archive_root.join("game");
        std::fs::create_dir_all(&game_root).unwrap();

        let mut game = GameManifest::new("game");
        for (id, parent) in [
            ("s1", None),
            ("s2", Some("s1")),
            ("s3", Some("s2")),
            ("head", Some("s3")),
        ] {
            let local_file = archive_path(&game_root, id, ArchiveFormat::Zip, None);
            std::fs::write(&local_file, id.as_bytes()).unwrap();
            let mut node = SnapshotNode::live(
                id,
                parent.map(str::to_string),
                ArchiveIntegrity::from_file(&local_file).unwrap(),
                CreatedBy::Timer,
            );
            let SnapshotState::Live(live) = &mut node.state else {
                unreachable!()
            };
            live.cloud_archive_verified = true;
            game.upsert_live(node).unwrap();
            game.report_local_archive("deck".into(), id.into(), true);
            operator
                .write(
                    &cloud_archive_path("game", id, ArchiveFormat::Zip, None).unwrap(),
                    id.as_bytes().to_vec(),
                )
                .await
                .unwrap();
        }
        game.set_head("deck".into(), "head".into());
        let mut manifest = CloudManifest::default();
        manifest.games.insert("game".into(), game);
        write_manifest(&operator, &manifest).await;

        let shared_with_limit = |limit: Option<u32>| crate::config::SharedLibrary {
            preferences: None,
            schema_version: crate::config::V2_CONFIG_SCHEMA_VERSION,
            games: vec![crate::config::SharedGame {
                name: "Game".into(),
                storage_key: "game".into(),
                save_units: Vec::new(),
                next_save_unit_id: 0,
                ludusavi_meta: None,
                snapshot_retention: limit.map(|automatic_snapshots_per_branch| {
                    crate::config::SharedSnapshotRetentionPolicy {
                        automatic_snapshots_per_branch,
                    }
                }),
            }],
        };

        let coordinator = SnapshotSyncCoordinator::new(
            operator.clone(),
            archive_root,
            "deck".into(),
            root.path().join("progress.json"),
            2,
        );

        // Case 1: Round cached limit=1, then another device disables retention
        // remotely before the candidate batch commits any new Tombstone.
        operator
            .write(
                super::super::SHARED_LIBRARY_PATH,
                serde_json::to_vec_pretty(&shared_with_limit(Some(1))).unwrap(),
            )
            .await
            .unwrap();
        let outcome = super::super::with_read_round(async {
            let _cached = SharedLibraryRepository::new(operator.clone(), 2)
                .load()
                .await
                .unwrap();
            operator
                .write(
                    super::super::SHARED_LIBRARY_PATH,
                    serde_json::to_vec_pretty(&shared_with_limit(None)).unwrap(),
                )
                .await
                .unwrap();
            coordinator.enforce_shared_retention("game").await.unwrap()
        })
        .await;
        assert_eq!(outcome.deleted, 0);
        let stored = coordinator.repository().load_fresh().await.unwrap();
        assert!(stored.games["game"].snapshots["s1"].state.is_live());
        assert!(stored.games["game"].snapshots["s2"].state.is_live());

        // Case 2: Round cached limit=1 (would delete s1 and s2), while another
        // device raised the limit to 2 (only s1 should be deleted).
        operator
            .write(
                super::super::SHARED_LIBRARY_PATH,
                serde_json::to_vec_pretty(&shared_with_limit(Some(1))).unwrap(),
            )
            .await
            .unwrap();
        let outcome = super::super::with_read_round(async {
            let _cached = SharedLibraryRepository::new(operator.clone(), 2)
                .load()
                .await
                .unwrap();
            operator
                .write(
                    super::super::SHARED_LIBRARY_PATH,
                    serde_json::to_vec_pretty(&shared_with_limit(Some(2))).unwrap(),
                )
                .await
                .unwrap();
            coordinator.enforce_shared_retention("game").await.unwrap()
        })
        .await;
        assert_eq!(outcome.deleted, 1);
        let stored = coordinator.repository().load_fresh().await.unwrap();
        assert!(stored.games["game"].is_final_tombstone("s1"));
        assert!(stored.games["game"].snapshots["s2"].state.is_live());
        assert!(stored.games["game"].snapshots["s3"].state.is_live());
    }
}
