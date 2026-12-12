mod cloud_archive;
mod cloud_library_snapshot;
pub use cloud_library_snapshot::CloudLibrarySnapshot;
mod cloud_connection;
mod cloud_error_message;
pub use cloud_error_message::{
    CloudFailureKind, cloud_error_message, cloud_failure_kind, cloud_rate_limit_message,
};
mod cloud_join_code;
pub use cloud_join_code::{CloudJoinError, CloudJoinPreview};
mod cloud_library_metadata;
mod cloud_library_target;
mod config;
mod conflict_resolution;
mod device_game_lifecycle;
mod game;
mod game_edit;
mod game_operation_lock;
pub use game_edit::{DeviceVariableEdit, DeviceVariableEdits};
mod game_deletion;
mod local_copy_removal;
pub use local_copy_removal::LocalCopyRemovalPreview;
mod local_upgrade;
pub use local_upgrade::{LocalUpgradeAction, local_archive_upgrade};
mod variable_setup;
pub use variable_setup::{discover_game_variable, missing_game_variables};
pub(crate) mod path_context;
pub use path_context::{
    GameLocationOptions, device_path_context, game_location_options, game_path_context,
};
mod path_open;
pub use path_open::open_game_location;
mod path_resolution;
pub use path_resolution::PathPreviewContext;
mod profile_management;
mod profile_reuse;
pub use profile_reuse::ProfileReuseError;
mod progress_review;
mod retention;
mod snapshot;
mod snapshot_description;
pub use snapshot::{ArchiveIntegrity, check_snapshot_archive};
pub use snapshot_description::SnapshotDescriptionOutcome;
mod snapshot_sync;
mod snapshot_sync_freshness;
mod sync;

use std::sync::Arc;

use crate::hooks::HookPipeline;

pub use conflict_resolution::AcceptRemoteProgressOutcome;
pub use device_game_lifecycle::DeviceGameStatus;
pub use game_deletion::DeletedCloudGameView;
pub use profile_management::CloudDeviceProfileView;
pub use retention::SnapshotRetentionOutcome;
pub use snapshot_sync::{
    DEFAULT_SNAPSHOT_SYNC_POLL_MINUTES, LiveSaveSyncTarget, SnapshotSyncServiceError,
    build_v2_snapshot_sync_hook, resume_v2_snapshot_sync, run_v2_snapshot_sync_if_changed,
    run_v2_snapshot_sync_once, sync_changed_games, v2_live_save_sync_targets,
    v2_snapshot_sync_poll_minutes,
};
pub use sync::{
    CloudLibraryCutoverOutcome, CloudLibraryJoinOutcome, CloudLibraryServiceError,
    CloudLibraryStatus, CurrentPositionDecision, GameSyncModeOutcome, LiveSaveSyncOptions,
};

#[derive(Clone)]
pub struct ServiceContext {
    pipeline: Arc<HookPipeline>,
}

impl ServiceContext {
    pub fn new(pipeline: Arc<HookPipeline>) -> Self {
        Self { pipeline }
    }

    pub fn pipeline(&self) -> &HookPipeline {
        self.pipeline.as_ref()
    }
}
