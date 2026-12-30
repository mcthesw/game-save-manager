//! Route historical fixture tests through the production restore service.
use std::path::Path;

use crate::{
    backup::{Game, RestoreNotifier, SaveUnit, ZipBackend},
    config::{Config, get_config},
    hooks::HookPipeline,
    preclude::BackupError,
    services::ServiceContext,
};

pub fn decompress_from_file(
    save_paths: &[SaveUnit],
    backup_path: &Path,
    date: &str,
    notifier: Option<&dyn RestoreNotifier>,
) -> Result<(), BackupError> {
    restore(
        &get_config()?,
        save_paths,
        &backup_path.join(format!("{date}.zip")),
        notifier,
    )
}

fn restore(
    config: &Config,
    save_paths: &[SaveUnit],
    archive: &Path,
    notifier: Option<&dyn RestoreNotifier>,
) -> Result<(), BackupError> {
    let game: Game = serde_json::from_value(serde_json::json!({
        "name": "historical-fixture",
        "save_paths": save_paths,
    }))
    .expect("fixture game");
    ServiceContext::new(HookPipeline::new(Vec::new()).into()).restore_capture_archive(
        config,
        &game,
        archive,
        &ZipBackend,
        notifier,
        None,
    )
}

mod tests {
    use std::{fs, io::Write};

    use super::*;
    use crate::{backup::SaveUnitType, device::get_current_device_id};

    fn restore_folder(archive: &Path, target: &Path, delete: bool) -> Result<(), BackupError> {
        let unit = SaveUnit::concrete(
            0,
            SaveUnitType::Folder,
            [(
                get_current_device_id().clone(),
                target.to_string_lossy().into_owned(),
            )]
            .into(),
            delete,
            true,
        );
        restore(&Config::default(), &[unit], archive, None)
    }

    fn write_zip(archive: &Path, comment: &str, entries: &[&str]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(archive).unwrap());
        zip.set_comment(comment).unwrap();
        let options = zip::write::SimpleFileOptions::default();
        for &name in entries {
            if name.ends_with('/') {
                zip.add_directory(name, options).unwrap();
            } else {
                zip.start_file(name, options).unwrap();
                zip.write_all(b"saved").unwrap();
            }
        }
        zip.finish().unwrap();
    }

    #[test]
    fn flat_zip_restores_windows_paths_with_or_without_directory_entries() {
        for (comment, entries) in [
            (
                "",
                &["slot/", r"slot\progress.sav", r"slot\sub/extra.sav"][..],
            ),
            (
                crate::backup::archive::V1_COMMENT_MARKER,
                &[r"slot\progress.sav", r"slot\sub\extra.sav"][..],
            ),
        ] {
            let temp = temp_dir::TempDir::new().unwrap();
            let archive = temp.path().join("legacy.zip");
            let target = temp.path().join("slot");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("keep"), b"live").unwrap();
            write_zip(&archive, comment, entries);
            restore_folder(&archive, &target, false).unwrap();
            assert_eq!(fs::read(target.join("progress.sav")).unwrap(), b"saved");
            assert_eq!(fs::read(target.join("sub/extra.sav")).unwrap(), b"saved");
            assert_eq!(fs::read(target.join("keep")).unwrap(), b"live");
        }
    }

    #[test]
    fn flat_zip_rejects_unsafe_or_conflicting_paths_before_deleting_files() {
        let temp = temp_dir::TempDir::new().unwrap();
        let archive = temp.path().join("legacy.zip");
        let target = temp.path().join("slot");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"live").unwrap();
        for name in [
            r"slot\..\outside",
            r"slot\sub\save",
            r"slot\sub",
            r"slot\sub\save\child",
        ] {
            write_zip(&archive, "", &["slot/sub/save", name]);
            assert!(restore_folder(&archive, &target, true).is_err(), "{name}");
            assert_eq!(fs::read(target.join("keep")).unwrap(), b"live");
            assert!(!temp.path().join("outside").exists());
        }
    }
}
