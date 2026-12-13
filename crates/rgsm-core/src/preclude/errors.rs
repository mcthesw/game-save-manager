use semver::Version;
use std::{io, path::PathBuf, string::FromUtf8Error};
use thiserror::Error;

use crate::path_resolver::ResolveError;

#[derive(Debug, Error)]
pub enum BackupFileError {
    #[error("Cannot create file: {0:#?}")]
    CreateFileFailed(#[from] std::io::Error),
    #[error("File to backup not exists: {0:#?}")]
    NotExists(PathBuf),
    #[error("Cannot write zip file: {0:#?}")]
    Zip(#[source] Box<zip::result::ZipError>),
    #[error("Fs_extra error: {0:#?}")]
    Fs(#[from] fs_extra::error::Error),
    #[error("Cannot convert path to string")]
    NonePathError,
    #[error("Duplicate save-unit id detected in game config: {0}")]
    DuplicateSaveUnitId(u32),
    #[error("{0}")]
    RegistryError(String),
    #[error("Path resolution error: {0:#?}")]
    PathResolution(#[from] ResolveError),
    #[error(transparent)]
    Unexpected(#[from] anyhow::Error),
}

impl From<zip::result::ZipError> for BackupFileError {
    fn from(error: zip::result::ZipError) -> Self {
        Self::Zip(Box::new(error))
    }
}

/// 压缩或解压缩时发生的错误
#[derive(Debug, Error)]
pub enum CompressError {
    #[error(transparent)]
    Single(#[from] BackupFileError),
    #[error("Multiple errors: {0:#?}")]
    Multiple(Vec<BackupFileError>),
    #[error(transparent)]
    Unexpected(#[from] anyhow::Error),
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("Backend is disabled")]
    Disabled,
    #[error("Sync was cancelled")]
    Cancelled,
    #[error("Game not found: {0}")]
    GameNotFound(String),
    #[error("No unresolved cloud sync conflict for game: {0}")]
    InvalidConflictState(String),
    #[error("{}", rust_i18n::t!("error.legacy_cloud_operation_unavailable"))]
    LegacyCloudOperationUnavailable,
    #[error("IO error: {0:#?}")]
    Io(#[from] io::Error),
    #[error("Opendal error: {0:#?}")]
    Cloud(#[source] Box<opendal::Error>),
    #[error("Cannot read cloud file: {0:#?}")]
    ReadCloudInfo(#[from] FromUtf8Error),
    #[error("Deserialize error: {0:#?}")]
    Deserialize(#[from] serde_json::Error),
    #[error("Cloud operator error: {0:#?}")]
    OperatorCheck(String),
    #[error(transparent)]
    CloudNamespace(#[from] crate::cloud_sync::v2::CloudNamespaceError),
    #[error(transparent)]
    Unexpected(#[from] anyhow::Error),
}
impl From<opendal::Error> for BackendError {
    fn from(value: opendal::Error) -> Self {
        Self::Cloud(Box::new(value))
    }
}

impl From<ConfigError> for BackendError {
    fn from(e: ConfigError) -> Self {
        match e {
            ConfigError::Io(e) => Self::Io(e),
            ConfigError::Deserialize(e) => Self::Deserialize(e),
            ConfigError::Backend(inner) => *inner,
            other => Self::Unexpected(other.into()),
        }
    }
}
impl From<BackupError> for BackendError {
    fn from(e: BackupError) -> Self {
        match e {
            BackupError::Io(e) => Self::Io(e),
            BackupError::Deserialize(e) => Self::Deserialize(e),
            BackupError::Backend(inner) => *inner,
            other => Self::Unexpected(other.into()),
        }
    }
}

/// 备份或恢复快照时可能产生的错误
#[derive(Debug, Error)]
pub enum BackupError {
    #[error("Use retention protection without changing shared Snapshot creation provenance")]
    SharedSnapshotProvenance,
    #[error("Backup for {name} not exists: {date}")]
    BackupNotExist { name: String, date: String },
    #[error("No backups available")]
    NoBackupAvailable,
    #[error("Save-location preflight failed for {count} save unit(s)", count = .0.len())]
    PathPreflight(Vec<crate::backup::CapturePreflightFailure>),
    #[error("No enabled save data currently matches")]
    NoDataMatched,
    #[error("Pre-restore safety backup failed: {0}")]
    PreRestoreBackupFailed(Box<BackupError>),
    #[error(transparent)]
    RestorePlan(#[from] crate::backup::RestorePlanError),
    #[error("Backend error: {0:#?}")]
    Backend(Box<BackendError>),
    #[error("Compress/Decompress error: {0:#?}")]
    Compress(#[from] CompressError),
    #[error("Archive integrity check failed: expected {expected}, got {actual}")]
    IntegrityCheckFailed { expected: String, actual: String },
    #[error("Deserialize error: {0:#?}")]
    Deserialize(#[from] serde_json::Error),
    #[error("Cannot convert path to string")]
    NonePathError,
    #[error("IO error: {0:#?}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Unexpected(#[from] anyhow::Error),
}
impl From<crate::backup::CapturePlanError> for BackupError {
    fn from(error: crate::backup::CapturePlanError) -> Self {
        match error {
            crate::backup::CapturePlanError::Blocking(failures) => Self::PathPreflight(failures),
            crate::backup::CapturePlanError::NoDataMatched => Self::NoDataMatched,
            crate::backup::CapturePlanError::VariableExpression(message) => {
                Self::Unexpected(anyhow::anyhow!(message))
            }
        }
    }
}
impl From<opendal::Error> for BackupError {
    fn from(e: opendal::Error) -> Self {
        Self::Backend(Box::new(BackendError::from(e)))
    }
}
impl From<BackendError> for BackupError {
    fn from(value: BackendError) -> Self {
        Self::Backend(Box::new(value))
    }
}

impl From<ConfigError> for BackupError {
    fn from(e: ConfigError) -> Self {
        match e {
            ConfigError::Io(e) => Self::Io(e),
            ConfigError::Deserialize(e) => Self::Deserialize(e),
            other => Self::Unexpected(other.into()),
        }
    }
}

impl From<BackendError> for ConfigError {
    fn from(value: BackendError) -> Self {
        Self::Backend(Box::new(value))
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("The device identity was initialized before the local configuration was loaded")]
    DeviceIdentityAlreadyInitialized,
    #[error("Deserialize error: {0:#?}")]
    Deserialize(#[from] serde_json::Error),
    #[error("IO error: {0:#?}")]
    Io(#[from] io::Error),
    #[error("Backend error: {0:#?}")]
    Backend(Box<BackendError>),
    #[error("Configuration store lock is poisoned")]
    StoreLockPoisoned,
    #[error(transparent)]
    OwnerStore(#[from] crate::config::OwnerStoreError),
    #[error(transparent)]
    Updater(#[from] UpdaterError),
}

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("Deserialize error: {0:#?}")]
    Deserialize(#[from] serde_json::Error),
    #[error("IO error: {0:#?}")]
    Io(#[from] io::Error),
    #[error("Semver error: {0:#?}")]
    Semver(#[from] semver::Error),
    #[error("Missing version field in config file: {}", .path.display())]
    MissingVersion { path: PathBuf },
    #[error(
        "Config version too old in {}: found {found}, minimum supported is {min_supported}",
        .path.display()
    )]
    ConfigVersionTooOld {
        path: PathBuf,
        found: Version,
        min_supported: Version,
    },
    #[error(
        "Config version higher than software in {}: found {found}, current software version is {current}",
        .path.display()
    )]
    ConfigVersionTooNew {
        path: PathBuf,
        found: Version,
        current: Version,
    },
    #[error(transparent)]
    Unexpected(#[from] anyhow::Error),
}
