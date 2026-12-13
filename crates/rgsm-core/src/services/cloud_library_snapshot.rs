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
        cached_devices: Option<(String, Vec<CloudDeviceProfileView>)>,
    ) -> Result<CloudLibrarySnapshot, CloudLibraryServiceError> {
        let library = self.cloud_archive_library().await?;
        let device_profiles = match cached_devices {
            Some((id, profiles)) if id == library.library_id => profiles,
            _ => self.cloud_device_profiles().await?,
        };
        Ok(CloudLibrarySnapshot {
            library,
            deleted_game_count: crate::config::cloud_bootstrap_inputs()?
                .2
                .known_deleted_game_ids
                .len(),
            device_profiles,
        })
    }
}
