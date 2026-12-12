//! Settings forms may update preferences and device locations, never game definitions.
use super::{Config, FavoriteTreeNode};
use crate::{
    backup::SaveUnitSource,
    device::{Device, DeviceId},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigEdits {
    pub settings: HashMap<String, Value>,
    pub appearance: HashMap<String, Value>,
    pub quick_action: HashMap<String, Value>,
    pub backup_path: Option<String>,
    pub favorites: Option<Vec<FavoriteTreeNode>>,
    pub order: Option<Vec<String>>,
    pub devices: Vec<Device>,
    pub removed_devices: Vec<DeviceId>,
    pub locations: Vec<LocationEdit>,
    pub bindings: HashMap<String, crate::backup::GameDeviceBinding>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct LocationEdit {
    pub game: String,
    pub device: DeviceId,
    pub unit: Option<u32>,
    pub path: String,
}

fn update_fields<T: Serialize + DeserializeOwned>(
    target: &mut T,
    changes: HashMap<String, Value>,
) -> anyhow::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut data = serde_json::to_value(&*target)?;
    for (key, value) in changes {
        *data
            .get_mut(&key)
            .ok_or_else(|| anyhow::anyhow!("Unknown setting {key}"))? = value;
    }
    *target = serde_json::from_value(data)?;
    Ok(())
}

impl ConfigEdits {
    pub fn apply(self, config: &mut Config, device_id: &DeviceId) -> anyhow::Result<()> {
        update_fields(&mut config.settings, self.settings)?;
        update_fields(&mut config.settings.appearance, self.appearance)?;
        update_fields(&mut config.quick_action, self.quick_action)?;
        if let Some(path) = self.backup_path {
            config.backup_path = path;
        }
        if let Some(favorites) = self.favorites {
            config.favorites = favorites;
        }
        if let Some(order) = self.order {
            let positions: HashMap<_, _> = order
                .into_iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            config
                .games
                .sort_by_key(|g| positions.get(&g.storage_key).copied().unwrap_or(usize::MAX));
        }
        for device in self.devices {
            anyhow::ensure!(device.id == *device_id, "Device identity changed");
            config.devices.insert(device.id.clone(), device);
        }
        for id in self.removed_devices {
            anyhow::ensure!(id != *device_id, "Cannot remove current device");
            config.devices.remove(&id);
        }
        for (id, binding) in self.bindings {
            let game = config
                .games
                .iter_mut()
                .find(|g| g.storage_key == id)
                .ok_or_else(|| anyhow::anyhow!("Game no longer exists"))?;
            game.device_bindings.insert(device_id.clone(), binding);
        }
        for edit in self.locations {
            anyhow::ensure!(edit.device == *device_id, "Device identity changed");
            let game = config
                .games
                .iter_mut()
                .find(|g| g.storage_key == edit.game)
                .ok_or_else(|| anyhow::anyhow!("Game no longer exists"))?;
            if let Some(id) = edit.unit {
                let unit = game
                    .save_paths
                    .iter_mut()
                    .find(|u| u.id == id)
                    .ok_or_else(|| anyhow::anyhow!("Save unit no longer exists"))?;
                let SaveUnitSource::Concrete { paths, .. } = &mut unit.source else {
                    anyhow::bail!("Save unit changed")
                };
                paths.insert(edit.device, edit.path);
            } else {
                game.game_paths.insert(edit.device, edit.path);
            }
        }
        Ok(())
    }
}
