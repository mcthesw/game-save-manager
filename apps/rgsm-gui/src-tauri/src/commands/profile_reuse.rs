use crate::{
    hooks::HookPipelineState,
    http::{ApiError, HttpHostState},
};
use axum::{Json, extract::State};
use rgsm_core::{
    config::get_config,
    services::{ProfileReuseError, ServiceContext},
};
use serde::Deserialize;
use tauri::Manager;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReuseLocationsRequest {
    pub device_id: String,
    #[serde(default)]
    pub confirmed: bool,
    pub options: Option<rgsm_core::config::ProfileCopyOptions>,
}

#[utoipa::path(post, path = "/api/v1/reuse-cloud-device-locations", operation_id = "reuseCloudDeviceLocations",
    request_body = ReuseLocationsRequest, responses((status = 200, body = usize), (status = 400, body = ApiError)))]
pub async fn reuse(
    State(state): State<HttpHostState>,
    Json(request): Json<ReuseLocationsRequest>,
) -> Result<Json<usize>, ApiError> {
    if !request.confirmed {
        return Err(ApiError::from_command(
            ProfileReuseError::ConfirmationRequired,
        ));
    }
    crate::cloud_operation::run_after_cancelling(state.app(), async {
        let count = ServiceContext::new(state.app().state::<HookPipelineState>().snapshot())
            .reuse_cloud_device_locations(
                &request.device_id,
                true,
                &request
                    .options
                    .unwrap_or_else(|| rgsm_core::config::ProfileCopyOptions {
                        locations: true,
                        ..Default::default()
                    }),
            )
            .await
            .map_err(ApiError::from_command)?;
        let config = get_config().map_err(ApiError::from_command)?;
        super::rebuild_pipeline_and_fire_config_saved(
            state.app(),
            config,
            rgsm_core::hooks::HookSource::UserManual,
        )
        .await;
        Ok(Json(count))
    })
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct PreferenceRequest {
    pub edit: Option<rgsm_core::config::PreferenceEdit>,
}

#[utoipa::path(post, path="/api/v1/library-preferences",operation_id="libraryPreferences",
request_body=PreferenceRequest,responses((status=200,body=rgsm_core::config::PreferenceReview),(status=400,body=ApiError)))]
pub async fn preferences(
    State(state): State<HttpHostState>,
    Json(request): Json<PreferenceRequest>,
) -> Result<Json<rgsm_core::config::PreferenceReview>, ApiError> {
    let changed = request.edit.is_some();
    let review =
        rgsm_core::config::library_preferences(request.edit).map_err(ApiError::from_command)?;
    if changed {
        let config = get_config().map_err(ApiError::from_command)?;
        super::rebuild_pipeline_and_fire_config_saved(
            state.app(),
            config,
            rgsm_core::hooks::HookSource::UserManual,
        )
        .await;
        if review.pending {
            state
                .app()
                .state::<crate::cloud_operation::CloudOperationState>()
                .request_preferences();
        }
    }
    Ok(Json(review))
}
