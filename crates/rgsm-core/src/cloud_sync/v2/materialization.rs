use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use opendal::Operator;
use serde::{Deserialize, Serialize};
use specta::Type;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::{
    ArchiveIntegrity, ArchiveIntegrityError, CLOUD_MANIFEST_PATH, CloudArchiveDeletionView,
    CloudManifest, CloudManifestRepository, DeletionRegistryError, DeletionRegistryRepository,
    ManifestError, ManifestRepositoryError, MaterializationOutcome, MaterializationPreview,
    SnapshotDeletionLifecycle, SnapshotDeletionLifecycleError, SnapshotState, cloud_archive_path,
};
use crate::backup::{ArchiveFormat, CreatedBy, Snapshot, archive_path};
use crate::cloud_sync::progress;
use crate::cloud_sync::transfer::{CloudTransfer, replace_path_preserving_existing};
use crate::config::SyncMode;
use crate::device::DeviceId;
use crate::preclude::BackendError;

const MATERIALIZATION_PROGRESS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type, utoipa::ToSchema)]
pub struct CloudArchiveLibraryView {
    pub library_id: String,
    pub games: Vec<CloudArchiveGameView>,
    pub pending_materialization: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type, utoipa::ToSchema)]
pub struct CloudArchiveGameView {
    pub game_id: String,
    pub name: String,
    pub definition_conflict: bool,
    pub metadata_sync_pending: bool,
    /// A local definition that has not been published to this library.
    pub local_only: bool,
    pub sync_mode: SyncMode,
    pub cloud_sync_enabled: bool,
    pub live_save_process_name: Option<String>,
    pub live_save_snapshot_on_exit: bool,
    pub retention_limit: Option<u32>,
    pub managed: bool,
    pub visible: bool,
    pub advertised_head_count: usize,
    pub device_heads: BTreeMap<DeviceId, String>,
    pub requires_choice: bool,
    /// True when a remote head is strictly ahead of the local head on the
    /// same branch (no divergence, just newer progress available).
    pub has_update: bool,
    pub snapshots: Vec<CloudArchiveSnapshotView>,
    pub pending_deletions: Vec<CloudArchiveDeletionView>,
    pub local_count: usize,
    pub cloud_count: usize,
    pub local_only_count: usize,
    pub cloud_only_count: usize,
    pub both_available_count: usize,
    pub other_device_only_count: usize,
    pub unavailable_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type, utoipa::ToSchema)]
pub struct CloudArchiveSnapshotView {
    pub snapshot_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceId>,
    pub description: String,
    pub size: Option<u64>,
    pub local_evidence: LocalArchiveEvidence,
    pub cloud_verified: bool,
    pub reported_on_devices: Vec<DeviceId>,
    pub created_by: CreatedBy,
    pub retention_protected: bool,
    pub parent: Option<String>,
}

/// Evidence available while building the cloud catalog view of a local archive.
/// This intentionally does not claim content verification: catalog views use a
/// cheap metadata check, while transfer operations perform the full hash check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum LocalArchiveEvidence {
    /// Cloud metadata cannot confirm or reject the local catalog entry.
    Unknown,
    /// A regular file with the expected size is present at the local archive
    /// path.
    Present,
    /// The local file is missing, is not a regular file, or has a different
    /// size.
    Mismatch,
}

impl LocalArchiveEvidence {
    fn is_present(self) -> bool {
        self == Self::Present
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MaterializationPlan {
    schema_version: u32,
    manifest_revision: u64,
    scope: Option<String>,
    max_catalog_revision: Option<u64>,
    #[serde(default)]
    min_catalog_revision_exclusive: Option<u64>,
    remaining: Vec<MaterializationItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MaterializationItem {
    game_id: String,
    snapshot_id: String,
    archive_format: ArchiveFormat,
    #[serde(default, deserialize_with = "crate::backup::deserialize_archive_name")]
    archive_name: Option<String>,
    integrity: ArchiveIntegrity,
}

pub struct CloudArchiveMaterializer {
    operator: Operator,
    local_archive_root: PathBuf,
    current_device_id: DeviceId,
    progress_path: PathBuf,
    max_attempts: usize,
    excluded_games: BTreeSet<String>,
}

impl CloudArchiveMaterializer {
    pub fn new(
        operator: Operator,
        local_archive_root: PathBuf,
        current_device_id: DeviceId,
        progress_path: PathBuf,
        max_attempts: usize,
    ) -> Self {
        Self {
            operator,
            local_archive_root,
            current_device_id,
            progress_path,
            max_attempts: max_attempts.max(1),
            excluded_games: BTreeSet::new(),
        }
    }

    pub fn excluding_games(mut self, game_ids: BTreeSet<String>) -> Self {
        self.excluded_games = game_ids;
        self
    }

    pub(crate) fn ensure_game_allowed(&self, game_id: &str) -> Result<(), MaterializationError> {
        if self.excluded_games.contains(game_id) {
            return Err(MaterializationError::GameDefinitionNotAccepted(
                game_id.to_string(),
            ));
        }
        Ok(())
    }

    pub async fn view(
        &self,
        library_id: &str,
        game_names: &BTreeMap<String, String>,
        local_heads: &BTreeMap<String, Option<String>>,
    ) -> Result<CloudArchiveLibraryView, MaterializationError> {
        let mut manifest = self.repository().load().await?;
        for game_id in game_names.keys() {
            manifest
                .games
                .entry(game_id.clone())
                .or_insert_with(|| super::GameManifest::new(game_id));
        }
        let mut games = Vec::with_capacity(manifest.games.len());
        for (game_id, game) in &manifest.games {
            let mut snapshots = Vec::new();
            let mut pending_deletions = Vec::new();
            for node in game.snapshots.values() {
                if let SnapshotState::PendingTombstone(pending) = &node.state {
                    pending_deletions.push(CloudArchiveDeletionView {
                        snapshot_id: node.snapshot_id.clone(),
                        description: node.description.clone(),
                        retryable: pending.acting_device == self.current_device_id,
                    });
                }
            }
            for node in game.snapshots.values().filter(|node| node.state.is_live()) {
                let SnapshotState::Live(live) = &node.state else {
                    unreachable!("live filter guarantees a live Snapshot")
                };
                let local_evidence = classify_local_archive_evidence(
                    live.integrity.as_ref(),
                    &self.local_path(
                        game_id,
                        &node.snapshot_id,
                        node.archive_format,
                        node.archive_name.as_deref(),
                    ),
                );
                let reported_on_devices = game
                    .local_archives
                    .iter()
                    .filter(|(device, snapshots)| {
                        *device != &self.current_device_id && snapshots.contains(&node.snapshot_id)
                    })
                    .map(|(device, _)| device.clone())
                    .collect();
                snapshots.push(CloudArchiveSnapshotView {
                    snapshot_id: node.snapshot_id.clone(),
                    created_at: node.created_at,
                    device_id: node.device_id.clone(),
                    description: node.description.clone(),
                    size: live.integrity.as_ref().map(|integrity| integrity.size),
                    local_evidence,
                    cloud_verified: live.cloud_archive_verified,
                    reported_on_devices,
                    created_by: live.created_by.clone(),
                    retention_protected: live.retention_protected,
                    parent: node.parent.clone(),
                });
            }
            snapshots.reverse();
            games.push(CloudArchiveGameView {
                definition_conflict: false,
                metadata_sync_pending: false,
                local_only: false,
                game_id: game_id.clone(),
                name: game_names
                    .get(game_id)
                    .cloned()
                    .unwrap_or_else(|| game_id.clone()),
                sync_mode: SyncMode::Manual,
                cloud_sync_enabled: false,
                live_save_process_name: None,
                live_save_snapshot_on_exit: false,
                retention_limit: None,
                managed: false,
                visible: false,
                advertised_head_count: game
                    .device_heads
                    .values()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
                device_heads: game.device_heads.clone(),
                requires_choice: {
                    let local_head = local_heads.get(game_id).and_then(|head| head.as_deref());
                    let mut heads = game
                        .device_heads
                        .iter()
                        // A cleared local position is authoritative too.
                        .filter(|(device, _)| **device != self.current_device_id)
                        .map(|(_, head)| head.clone())
                        .collect::<std::collections::BTreeSet<_>>();
                    if let Some(local) = local_head {
                        heads.insert(local.to_string());
                    }
                    let list: Vec<_> = heads.into_iter().collect();
                    list.iter().any(|left| {
                        list.iter().any(|right| {
                            left != right
                                && !game.is_ancestor_or_equal(left, right).unwrap_or(true)
                                && !game.is_ancestor_or_equal(right, left).unwrap_or(true)
                        })
                    })
                },
                has_update: {
                    let local_head = local_heads.get(game_id).and_then(|head| head.as_deref());
                    match local_head {
                        None => game
                            .device_heads
                            .keys()
                            .any(|device| device != &self.current_device_id),
                        Some(local) => game
                            .device_heads
                            .iter()
                            .filter(|(device, _)| device.as_str() != self.current_device_id)
                            .any(|(_, remote)| {
                                remote.as_str() != local
                                    && game.is_ancestor_or_equal(local, remote).unwrap_or(false)
                            }),
                    }
                },
                local_count: snapshots
                    .iter()
                    .filter(|snapshot| snapshot.local_evidence.is_present())
                    .count(),
                cloud_count: snapshots
                    .iter()
                    .filter(|snapshot| snapshot.cloud_verified)
                    .count(),
                local_only_count: snapshots
                    .iter()
                    .filter(|snapshot| {
                        snapshot.local_evidence.is_present() && !snapshot.cloud_verified
                    })
                    .count(),
                cloud_only_count: snapshots
                    .iter()
                    .filter(|snapshot| {
                        !snapshot.local_evidence.is_present() && snapshot.cloud_verified
                    })
                    .count(),
                both_available_count: snapshots
                    .iter()
                    .filter(|snapshot| {
                        snapshot.local_evidence.is_present() && snapshot.cloud_verified
                    })
                    .count(),
                other_device_only_count: snapshots
                    .iter()
                    .filter(|snapshot| {
                        !snapshot.local_evidence.is_present()
                            && !snapshot.cloud_verified
                            && !snapshot.reported_on_devices.is_empty()
                    })
                    .count(),
                unavailable_count: snapshots
                    .iter()
                    .filter(|snapshot| {
                        !snapshot.local_evidence.is_present()
                            && !snapshot.cloud_verified
                            && snapshot.reported_on_devices.is_empty()
                    })
                    .count(),
                snapshots,
                pending_deletions,
            });
        }
        Ok(CloudArchiveLibraryView {
            library_id: library_id.to_string(),
            games,
            pending_materialization: self.progress_path.exists(),
        })
    }

    pub async fn preview_materialize_all(
        &self,
    ) -> Result<MaterializationPreview, MaterializationError> {
        let plan = match self.load_plan().await? {
            Some(plan) => plan,
            None => self.load_or_plan(None, None, None, false).await?,
        };
        Ok(MaterializationPreview {
            snapshot_count: plan.remaining.len(),
            total_bytes: plan.remaining.iter().map(|item| item.integrity.size).sum(),
        })
    }

    pub async fn catalog_revision(&self) -> Result<u64, MaterializationError> {
        Ok(self.repository().load().await?.revision)
    }

    /// Upload one verified local Archive and publish it. A successful upload
    /// is trusted: the Archive's integrity is recorded in the Manifest and
    /// checked when it is downloaded, so it is not fetched back to compare.
    pub async fn upload(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<(), MaterializationError> {
        super::with_read_round(self.upload_in_round(game_id, snapshot_id)).await
    }

    async fn upload_in_round(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<(), MaterializationError> {
        self.converge_local_tombstones().await?;
        self.ensure_active(game_id).await?;
        let manifest = self.repository().load().await?;
        self.upload_and_publish(&manifest, game_id, snapshot_id, |_| Ok(()))
            .await?;
        Ok(())
    }

    pub(super) async fn upload_and_publish(
        &self,
        draft: &CloudManifest,
        game_id: &str,
        snapshot_id: &str,
        publish: impl Fn(&mut CloudManifest) -> Result<(), ManifestError>,
    ) -> Result<CloudManifest, MaterializationError> {
        let item = manifest_item(draft, game_id, snapshot_id, false)?;
        let local_path = self.local_path(
            game_id,
            snapshot_id,
            item.archive_format,
            item.archive_name.as_deref(),
        );
        verify_file(item.integrity.clone(), local_path.clone()).await?;
        let remote_path = cloud_archive_path(
            game_id,
            snapshot_id,
            item.archive_format,
            item.archive_name.as_deref(),
        )?;
        progress::plan(1, item.integrity.size);
        CloudTransfer::new(&self.operator)
            .upload_file_streaming(&local_path, &remote_path)
            .await?;
        progress::finish_item();
        let published = self
            .repository()
            .mutate(|manifest| {
                publish(manifest)?;
                let game = manifest
                    .games
                    .get_mut(game_id)
                    .ok_or_else(|| ManifestError::MissingGame(game_id.to_string()))?;
                let node = game
                    .snapshots
                    .get_mut(snapshot_id)
                    .ok_or_else(|| ManifestError::MissingSnapshot(snapshot_id.to_string()))?;
                let SnapshotState::Live(live) = &mut node.state else {
                    return Err(ManifestError::ExpectedLive(snapshot_id.to_string()));
                };
                if live.integrity.as_ref() != Some(&item.integrity) {
                    return Err(ManifestError::InvalidIntegrity(snapshot_id.to_string()));
                }
                live.cloud_archive_verified = true;
                live.cloud_evicted = false;
                game.report_local_archive(
                    self.current_device_id.clone(),
                    snapshot_id.to_string(),
                    true,
                );
                Ok(())
            })
            .await;
        // A deletion can land while the Archive uploads; either guard below
        // must remove the orphan the deletion's purge could no longer see.
        let outcome = match published {
            Ok(manifest) => self.ensure_active_fresh(game_id).await.map(|()| manifest),
            Err(ManifestRepositoryError::DeletedGame(game)) => Err(
                MaterializationError::DeletionRegistry(DeletionRegistryError::GameDeleted(game)),
            ),
            Err(ManifestRepositoryError::Manifest(
                ManifestError::ExpectedLive(id) | ManifestError::TombstoneResurrection(id),
            )) if id == snapshot_id => {
                if let Ok(fresh) = self.repository().load_fresh().await
                    && fresh
                        .games
                        .get(game_id)
                        .and_then(|game| game.snapshots.get(&id))
                        .is_some_and(|node| !node.state.is_live())
                {
                    self.operator
                        .delete(&remote_path)
                        .await
                        .map_err(BackendError::from)?;
                }
                return Err(
                    ManifestRepositoryError::Manifest(ManifestError::ExpectedLive(id)).into(),
                );
            }
            Err(error) => return Err(error.into()),
        };
        if matches!(
            &outcome,
            Err(MaterializationError::DeletionRegistry(
                DeletionRegistryError::GameDeleted(_)
            ))
        ) {
            self.operator
                .delete(&remote_path)
                .await
                .map_err(BackendError::from)?;
        }
        outcome
    }

    pub async fn download(
        &self,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<Vec<Snapshot>, MaterializationError> {
        self.converge_local_tombstones().await?;
        let manifest = self.repository().load().await?;
        let item = manifest_item(&manifest, game_id, snapshot_id, true)?;
        progress::plan(1, item.integrity.size);
        self.download_item(&item).await?;
        self.imported_lineage(&manifest, game_id, snapshot_id)
    }

    pub fn imported_lineage(
        &self,
        manifest: &CloudManifest,
        game_id: &str,
        snapshot_id: &str,
    ) -> Result<Vec<Snapshot>, MaterializationError> {
        let game = manifest
            .games
            .get(game_id)
            .ok_or_else(|| MaterializationError::GameNotFound(game_id.to_string()))?;
        Ok(game
            .local_lineage(snapshot_id, &self.local_archive_root.join(game_id))
            .map_err(ManifestRepositoryError::from)?)
    }

    pub async fn imported_local_catalog(
        &self,
    ) -> Result<BTreeMap<String, Vec<Snapshot>>, MaterializationError> {
        let manifest = self.repository().load().await?;
        let mut imported = BTreeMap::new();
        for (game_id, game) in &manifest.games {
            if self.excluded_games.contains(game_id) {
                continue;
            }
            let Some(reported) = game.local_archives.get(&self.current_device_id) else {
                continue;
            };
            let mut snapshots = Vec::new();
            for snapshot_id in reported {
                let lineage = self.imported_lineage(&manifest, game_id, snapshot_id)?;
                // A holder report outlives local cleanup; only archives still on
                // disk may reintroduce their lineage into the local catalog.
                if lineage
                    .last()
                    .is_some_and(|seed| Path::new(&seed.path).is_file())
                {
                    snapshots.extend(lineage);
                }
            }
            if !snapshots.is_empty() {
                imported.insert(game_id.clone(), snapshots);
            }
        }
        Ok(imported)
    }

    pub async fn materialize_all(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<MaterializationOutcome, MaterializationError> {
        self.converge_local_tombstones().await?;
        match self.load_plan().await? {
            Some(plan) => {
                self.materialize_scope(
                    plan.scope,
                    plan.max_catalog_revision,
                    plan.min_catalog_revision_exclusive,
                    cancellation,
                )
                .await
            }
            None => self.materialize_scope(None, None, None, cancellation).await,
        }
    }

    pub async fn preview_game(
        &self,
        game_id: &str,
        max_catalog_revision: u64,
    ) -> Result<MaterializationPreview, MaterializationError> {
        self.converge_local_tombstones().await?;
        let plan = self
            .load_or_plan(
                Some(game_id.to_string()),
                Some(max_catalog_revision),
                None,
                false,
            )
            .await?;
        Ok(MaterializationPreview {
            snapshot_count: plan.remaining.len(),
            total_bytes: plan.remaining.iter().map(|item| item.integrity.size).sum(),
        })
    }

    pub async fn materialize_game(
        &self,
        game_id: &str,
        max_catalog_revision: u64,
        cancellation: &CancellationToken,
    ) -> Result<MaterializationOutcome, MaterializationError> {
        self.converge_local_tombstones().await?;
        self.materialize_scope(
            Some(game_id.to_string()),
            Some(max_catalog_revision),
            None,
            cancellation,
        )
        .await
    }

    pub async fn materialize_game_since(
        &self,
        game_id: &str,
        min_catalog_revision_exclusive: u64,
        cancellation: &CancellationToken,
    ) -> Result<MaterializationOutcome, MaterializationError> {
        self.converge_local_tombstones().await?;
        self.materialize_scope(
            Some(game_id.to_string()),
            None,
            Some(min_catalog_revision_exclusive),
            cancellation,
        )
        .await
    }

    pub async fn resume_pending(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Option<MaterializationOutcome>, MaterializationError> {
        self.converge_local_tombstones().await?;
        let Some(plan) = self.load_plan().await? else {
            return Ok(None);
        };
        Ok(Some(
            self.materialize_scope(
                plan.scope,
                plan.max_catalog_revision,
                plan.min_catalog_revision_exclusive,
                cancellation,
            )
            .await?,
        ))
    }

    pub async fn delete_snapshot(
        &self,
        game_id: &str,
        snapshot_id: &str,
        confirmed: bool,
    ) -> Result<(), MaterializationError> {
        self.ensure_game_allowed(game_id)?;
        self.converge_local_tombstones().await?;
        self.deletion_lifecycle()
            .delete_snapshot(game_id, snapshot_id, confirmed)
            .await?;
        self.converge_local_tombstones().await?;
        Ok(())
    }

    /// Delete local Archive copies for every durable Tombstone before another
    /// transfer is planned. Returns the structural Snapshot IDs so the service
    /// layer can remove their legacy local presentation without reparenting.
    pub async fn converge_local_tombstones(
        &self,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, MaterializationError> {
        let tombstones = self
            .deletion_lifecycle()
            .converge_local_tombstones_except(&self.excluded_games)
            .await?;
        if let Some(mut plan) = self.load_plan().await? {
            plan.remaining.retain(|item| {
                !self.excluded_games.contains(&item.game_id)
                    && !tombstones
                        .get(&item.game_id)
                        .is_some_and(|items| items.contains(&item.snapshot_id))
            });
            if plan.remaining.is_empty() {
                remove_file_if_exists(&self.progress_path).await?;
            } else {
                self.store_plan(&plan).await?;
            }
        }
        Ok(tombstones)
    }

    async fn materialize_scope(
        &self,
        scope: Option<String>,
        max_catalog_revision: Option<u64>,
        min_catalog_revision_exclusive: Option<u64>,
        cancellation: &CancellationToken,
    ) -> Result<MaterializationOutcome, MaterializationError> {
        let mut plan = self
            .load_or_plan(
                scope,
                max_catalog_revision,
                min_catalog_revision_exclusive,
                true,
            )
            .await?;
        let initial = plan.remaining.len();
        progress::plan(
            u32::try_from(initial).unwrap_or(u32::MAX),
            plan.remaining.iter().map(|item| item.integrity.size).sum(),
        );
        while let Some(item) = plan.remaining.first().cloned() {
            if cancellation.is_cancelled() {
                return Err(MaterializationError::Cancelled);
            }
            self.download_item(&item).await?;
            plan.remaining.remove(0);
            self.store_plan(&plan).await?;
        }
        remove_file_if_exists(&self.progress_path).await?;
        Ok(MaterializationOutcome {
            downloaded: initial,
            remaining: 0,
        })
    }

    async fn download_item(&self, item: &MaterializationItem) -> Result<(), MaterializationError> {
        self.ensure_active(&item.game_id).await?;
        let latest = self.repository().load().await?;
        if manifest_item(&latest, &item.game_id, &item.snapshot_id, true)? != *item {
            return Err(MaterializationError::TargetChanged(
                item.snapshot_id.clone(),
            ));
        }
        let remote_path = cloud_archive_path(
            &item.game_id,
            &item.snapshot_id,
            item.archive_format,
            item.archive_name.as_deref(),
        )?;
        let staging_path = self.staging_path(item, "download");
        let local_path = self.local_path(
            &item.game_id,
            &item.snapshot_id,
            item.archive_format,
            item.archive_name.as_deref(),
        );
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        CloudTransfer::new(&self.operator)
            .download_file_streaming(&remote_path, &staging_path)
            .await?;
        if let Err(error) = verify_file(item.integrity.clone(), staging_path.clone()).await {
            remove_file_if_exists(&staging_path).await?;
            return Err(error);
        }
        if let Err(error) = replace_path_preserving_existing(&staging_path, &local_path).await {
            remove_file_if_exists(&staging_path).await?;
            return Err(error.into());
        }
        progress::finish_item();
        let current_device = self.current_device_id.clone();
        let game_id = item.game_id.clone();
        let snapshot_id = item.snapshot_id.clone();
        self.repository()
            .mutate(move |manifest| {
                let game = manifest
                    .games
                    .get_mut(&game_id)
                    .ok_or_else(|| ManifestError::MissingGame(game_id.clone()))?;
                game.report_local_archive(current_device.clone(), snapshot_id.clone(), true);
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn load_or_plan(
        &self,
        scope: Option<String>,
        max_catalog_revision: Option<u64>,
        min_catalog_revision_exclusive: Option<u64>,
        persist_new: bool,
    ) -> Result<MaterializationPlan, MaterializationError> {
        if let Some(game_id) = &scope {
            self.ensure_game_allowed(game_id)?;
        }
        let saved_plan = self.load_plan().await?;
        if saved_plan.as_ref().is_some_and(|plan| {
            plan.scope != scope
                || plan.max_catalog_revision != max_catalog_revision
                || plan.min_catalog_revision_exclusive != min_catalog_revision_exclusive
        }) {
            return Err(MaterializationError::AnotherMaterializationPending);
        }
        let manifest = self.repository().load().await?;
        let mut remaining = Vec::new();
        if let Some(saved_plan) = saved_plan {
            for saved in saved_plan.remaining {
                if self.excluded_games.contains(&saved.game_id) {
                    continue;
                }
                let Some(game) = manifest.games.get(&saved.game_id) else {
                    continue;
                };
                let Some(node) = game.snapshots.get(&saved.snapshot_id) else {
                    continue;
                };
                let SnapshotState::Live(live) = &node.state else {
                    continue;
                };
                let Some(integrity) = &live.integrity else {
                    continue;
                };
                let local_archive_verified = self.is_locally_reported(game, &node.snapshot_id)
                    && verify_file(
                        integrity.clone(),
                        self.local_path(
                            &saved.game_id,
                            &node.snapshot_id,
                            node.archive_format,
                            node.archive_name.as_deref(),
                        ),
                    )
                    .await
                    .is_ok();
                if !live.cloud_archive_verified || local_archive_verified {
                    continue;
                }
                remaining.push(MaterializationItem {
                    game_id: saved.game_id,
                    snapshot_id: node.snapshot_id.clone(),
                    archive_name: node.archive_name.clone(),
                    archive_format: node.archive_format,
                    integrity: integrity.clone(),
                });
            }
        } else {
            for (game_id, game) in &manifest.games {
                if self.excluded_games.contains(game_id)
                    || scope.as_ref().is_some_and(|scope| scope != game_id)
                {
                    continue;
                }
                for node in game.snapshots.values() {
                    let SnapshotState::Live(live) = &node.state else {
                        continue;
                    };
                    let Some(integrity) = &live.integrity else {
                        continue;
                    };
                    let local_archive_verified = self.is_locally_reported(game, &node.snapshot_id)
                        && verify_file(
                            integrity.clone(),
                            self.local_path(
                                game_id,
                                &node.snapshot_id,
                                node.archive_format,
                                node.archive_name.as_deref(),
                            ),
                        )
                        .await
                        .is_ok();
                    if !live.cloud_archive_verified
                        || max_catalog_revision
                            .is_some_and(|maximum| node.catalog_revision > maximum)
                        || min_catalog_revision_exclusive
                            .is_some_and(|minimum| node.catalog_revision <= minimum)
                        || local_archive_verified
                    {
                        continue;
                    }
                    remaining.push(MaterializationItem {
                        game_id: game_id.clone(),
                        snapshot_id: node.snapshot_id.clone(),
                        archive_name: node.archive_name.clone(),
                        archive_format: node.archive_format,
                        integrity: integrity.clone(),
                    });
                }
            }
        }
        let plan = MaterializationPlan {
            schema_version: MATERIALIZATION_PROGRESS_SCHEMA_VERSION,
            manifest_revision: manifest.revision,
            scope,
            max_catalog_revision,
            min_catalog_revision_exclusive,
            remaining,
        };
        if persist_new {
            self.store_plan(&plan).await?;
        }
        Ok(plan)
    }

    async fn load_plan(&self) -> Result<Option<MaterializationPlan>, MaterializationError> {
        let bytes = match tokio::fs::read(&self.progress_path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let plan: MaterializationPlan = serde_json::from_slice(&bytes)?;
        if plan.schema_version != MATERIALIZATION_PROGRESS_SCHEMA_VERSION {
            return Err(MaterializationError::UnsupportedProgressSchema(
                plan.schema_version,
            ));
        }
        Ok(Some(plan))
    }

    async fn store_plan(&self, plan: &MaterializationPlan) -> Result<(), MaterializationError> {
        CloudTransfer::new(&self.operator)
            .write_local_bytes_atomically(&self.progress_path, &serde_json::to_vec_pretty(plan)?)
            .await?;
        Ok(())
    }

    fn repository(&self) -> CloudManifestRepository<super::OpenDalManifestTransport> {
        CloudManifestRepository::new(
            self.operator.clone(),
            CLOUD_MANIFEST_PATH,
            self.max_attempts,
        )
    }

    async fn ensure_active(&self, game_id: &str) -> Result<(), MaterializationError> {
        self.ensure_game_allowed(game_id)?;
        DeletionRegistryRepository::new(self.operator.clone(), self.max_attempts)
            .ensure_active(&self.current_device_id, game_id)
            .await?;
        Ok(())
    }

    /// For the guard after a long transfer, where a round's cached answer
    /// could predate a deletion.
    async fn ensure_active_fresh(&self, game_id: &str) -> Result<(), MaterializationError> {
        self.ensure_game_allowed(game_id)?;
        DeletionRegistryRepository::new(self.operator.clone(), self.max_attempts)
            .ensure_active_fresh(&self.current_device_id, game_id)
            .await?;
        Ok(())
    }

    fn deletion_lifecycle(&self) -> SnapshotDeletionLifecycle {
        SnapshotDeletionLifecycle::new(
            self.operator.clone(),
            self.local_archive_root.clone(),
            self.current_device_id.clone(),
            self.max_attempts,
        )
    }

    fn is_locally_reported(&self, game: &super::GameManifest, snapshot_id: &str) -> bool {
        game.local_archives
            .get(&self.current_device_id)
            .is_some_and(|snapshots| snapshots.contains(snapshot_id))
    }

    fn local_path(
        &self,
        game_id: &str,
        snapshot_id: &str,
        format: ArchiveFormat,
        name: Option<&str>,
    ) -> PathBuf {
        archive_path(
            &self.local_archive_root.join(game_id),
            snapshot_id,
            format,
            name,
        )
    }

    /// Stage next to the final archive: a rename within one directory cannot
    /// cross volumes, unlike the progress file's directory (the program folder).
    fn staging_path(&self, item: &MaterializationItem, suffix: &str) -> PathBuf {
        let local_path = self.local_path(
            &item.game_id,
            &item.snapshot_id,
            item.archive_format,
            item.archive_name.as_deref(),
        );
        let mut name = std::ffi::OsString::from(".");
        name.push(local_path.file_name().unwrap_or_default());
        name.push(format!(".{suffix}.tmp"));
        local_path.with_file_name(name)
    }
}

fn manifest_item(
    manifest: &CloudManifest,
    game_id: &str,
    snapshot_id: &str,
    require_cloud: bool,
) -> Result<MaterializationItem, MaterializationError> {
    let game = manifest
        .games
        .get(game_id)
        .ok_or_else(|| MaterializationError::GameNotFound(game_id.to_string()))?;
    let node = game
        .snapshots
        .get(snapshot_id)
        .ok_or_else(|| MaterializationError::SnapshotNotFound(snapshot_id.to_string()))?;
    let SnapshotState::Live(live) = &node.state else {
        return Err(MaterializationError::SnapshotUnavailable(
            snapshot_id.to_string(),
        ));
    };
    let integrity = live
        .integrity
        .clone()
        .ok_or_else(|| MaterializationError::SnapshotUnavailable(snapshot_id.to_string()))?;
    if require_cloud && !live.cloud_archive_verified {
        return Err(MaterializationError::CloudArchiveUnavailable(
            snapshot_id.to_string(),
        ));
    }
    Ok(MaterializationItem {
        game_id: game_id.to_string(),
        snapshot_id: snapshot_id.to_string(),
        archive_name: node.archive_name.clone(),
        archive_format: node.archive_format,
        integrity,
    })
}

pub(super) async fn verify_file(
    integrity: ArchiveIntegrity,
    path: PathBuf,
) -> Result<(), MaterializationError> {
    tokio::task::spawn_blocking(move || integrity.verify_file(&path))
        .await
        .map_err(|error| MaterializationError::HashTask(error.to_string()))??;
    Ok(())
}

fn local_size_matches(path: &Path, expected_size: u64) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == expected_size)
}

fn classify_local_archive_evidence(
    integrity: Option<&ArchiveIntegrity>,
    local_path: &Path,
) -> LocalArchiveEvidence {
    let Some(integrity) = integrity else {
        return LocalArchiveEvidence::Unknown;
    };
    if local_size_matches(local_path, integrity.size) {
        LocalArchiveEvidence::Present
    } else {
        LocalArchiveEvidence::Mismatch
    }
}

#[cfg(test)]
mod local_archive_evidence_tests {
    use super::*;

    fn integrity(size: u64) -> ArchiveIntegrity {
        ArchiveIntegrity {
            size,
            xxh3_64: "0000000000000000".to_string(),
        }
    }

    #[test]
    fn metadata_without_integrity_is_unknown() {
        let temp = temp_dir::TempDir::new().unwrap();
        let archive = temp.path().join("snapshot.7z");
        std::fs::write(&archive, b"save").unwrap();

        assert_eq!(
            classify_local_archive_evidence(None, &archive),
            LocalArchiveEvidence::Unknown
        );
    }

    #[test]
    fn file_evidence_does_not_depend_on_manifest_ownership() {
        let temp = temp_dir::TempDir::new().unwrap();
        let archive = temp.path().join("snapshot.7z");
        std::fs::write(&archive, b"save").unwrap();

        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(4)), &archive),
            LocalArchiveEvidence::Present
        );
        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(5)), &archive),
            LocalArchiveEvidence::Mismatch
        );
        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(4)), &temp.path().join("missing.7z")),
            LocalArchiveEvidence::Mismatch
        );
    }

    #[test]
    fn reported_archive_size_distinguishes_presence_from_mismatch() {
        let temp = temp_dir::TempDir::new().unwrap();
        let archive = temp.path().join("snapshot.7z");
        std::fs::write(&archive, b"save").unwrap();

        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(4)), &archive),
            LocalArchiveEvidence::Present
        );
        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(5)), &archive),
            LocalArchiveEvidence::Mismatch
        );
        assert_eq!(
            classify_local_archive_evidence(Some(&integrity(4)), &temp.path().join("missing.7z")),
            LocalArchiveEvidence::Mismatch
        );
    }
}

async fn remove_file_if_exists(path: &Path) -> Result<(), std::io::Error> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Error)]
pub enum MaterializationError {
    #[error("Choose the Game definition before transferring or deleting cloud archives: {0}")]
    GameDefinitionNotAccepted(String),
    #[error("V2 Game not found: {0}")]
    GameNotFound(String),
    #[error("V2 Snapshot not found: {0}")]
    SnapshotNotFound(String),
    #[error("Snapshot is deleted or has no verified identity: {0}")]
    SnapshotUnavailable(String),
    #[error("Snapshot is known but its Cloud Archive is not available: {0}")]
    CloudArchiveUnavailable(String),
    #[error("Snapshot changed while its Archive was being materialized: {0}")]
    TargetChanged(String),
    #[error("Cloud Archive verification failed for {game_id}/{snapshot_id}")]
    CloudVerificationFailed {
        game_id: String,
        snapshot_id: String,
    },
    #[error("Unsupported materialization progress schema: {0}")]
    UnsupportedProgressSchema(u32),
    #[error("Materialization was cancelled")]
    Cancelled,
    #[error("Another bounded materialization operation must finish or be cancelled first")]
    AnotherMaterializationPending,
    #[error("Archive hash task failed: {0}")]
    HashTask(String),
    #[error(transparent)]
    Integrity(#[from] ArchiveIntegrityError),
    #[error(transparent)]
    Manifest(#[from] ManifestRepositoryError),
    #[error(transparent)]
    Deletion(#[from] SnapshotDeletionLifecycleError),
    #[error(transparent)]
    DeletionRegistry(#[from] DeletionRegistryError),
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error("Materialization I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Materialization progress serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}
