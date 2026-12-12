mod app_config;
mod edits;
pub use edits::ConfigEdits;
pub mod backup;
mod game_identity;
mod legacy_file;
mod local_games;
mod pending_game_metadata;
mod pending_policy;
pub(crate) use pending_policy::edit_policy;
pub use pending_policy::{EnableRequest, PendingPolicy, RetentionRequest};
mod preferences;
pub use pending_game_metadata::{MetadataDecision, PendingGameMetadata};
pub use preferences::{
    PreferenceEdit, PreferenceReview, PreferenceState, SharedPreferences, library_preferences,
};
pub(crate) mod owner_store;
mod ownership;
mod profile_reuse;
pub use profile_reuse::ProfileCopyOptions;
pub(crate) use profile_reuse::reuse_profile_locations;
#[cfg(test)]
mod ownership_tests;
mod quick_actions_settings;
mod settings;
mod shared_game;
mod utils;

pub use app_config::{Config, FavoriteTreeNode};
pub use owner_store::OwnerStoreError;
pub use ownership::{
    CloudNamespaceGeneration, ConfigurationOwners, DeviceBehaviorSettings, DeviceGameProfile,
    DeviceProfile, DeviceSaveUnitSettings, EffectiveConfiguration, InitialCatchUpPolicy,
    LocalInterfaceSettings, LocalState, OwnershipError, SharedGame, SharedLibrary, SharedSaveUnit,
    SharedSaveUnitSource, SharedSnapshotRetentionPolicy, SyncMode, V2_CONFIG_SCHEMA_VERSION,
};
pub use quick_actions_settings::{
    GameAutomationSettings, GameAutomationSettingsDraft, QuickActionSoundPreferences,
    QuickActionSoundSlots, QuickActionSoundSource, QuickActionsSettings,
};
pub use settings::{AppearanceSettings, SaveListSortMode, Settings, SortDirection};
pub use utils::*;

mod transaction;
pub(crate) use transaction::edit_config;
