//! Mandatory final step of the pre-restore gate, after optional checks.
use super::BeforeRestoreCtx;
use crate::preclude::BackupError;
use log::info;

pub(super) fn protect_live_save(ctx: &BeforeRestoreCtx) -> Result<(), BackupError> {
    // V2 conflict resolution creates a mandatory, checked backup and keeps
    // its identifier for rollback. A second hook backup could evict that
    // exact archive under a one-item retention policy.
    if ctx.source == super::HookSource::CloudConflictResolution {
        return Ok(());
    }
    let Some(plan) = &ctx.capture_plan else {
        return Ok(());
    };
    info!(
        target: "rgsm::hooks::pre_restore_backup",
        "Creating extra backup before restoring {} / {}",
        ctx.game.name, ctx.snapshot.date
    );

    ctx.game
        .create_overwrite_snapshot_from_capture_plan(
            plan,
            &crate::config::resolve_backup_path(&ctx.config.backup_path),
            ctx.config.settings.compression_preset,
            ctx.config.settings.max_extra_backup_count,
            crate::device::get_current_device_id(),
        )
        .map(drop)
        .map_err(|error| BackupError::PreRestoreBackupFailed(Box::new(error)))
}
