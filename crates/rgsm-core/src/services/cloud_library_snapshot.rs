use serde::Serialize;
use specta::Type;

use crate::cloud_sync::v2::CloudArchiveLibraryView;

use super::{CloudLibraryServiceError, ServiceContext, profile_management::CloudDeviceProfileView};

/// Normal refreshes need only the deletion count. Checking leftover archive
/// directories is reserved for an explicit request to inspect deleted games.
#[derive(Debug, Clone, Serialize, Type, utoipa::ToSchema)]
pub struct CloudLibrarySnapshot {
    pub library: CloudArchiveLibraryView,
    pub deleted_game_count: usize,
    pub device_profiles: Vec<CloudDeviceProfileView>,
}

impl ServiceContext {
    /// Call inside the reconciliation round whose reads it should share.
    pub async fn cloud_library_snapshot(
        &self,
    ) -> Result<CloudLibrarySnapshot, CloudLibraryServiceError> {
        Ok(CloudLibrarySnapshot {
            library: self.cloud_archive_library().await?,
            deleted_game_count: crate::config::cloud_bootstrap_inputs()?
                .2
                .known_deleted_game_ids
                .len(),
            device_profiles: self.cloud_device_profiles().await?,
        })
    }
}
