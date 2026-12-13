import { error } from '../utils/logger';
import { isEqual } from 'lodash-unified';
import { shareUnchangedItems } from '../utils/stableCollections';
import { commands, DEFAULT_CONFIG, type Config, type DeviceGameStatus } from '../api/commands';
import { $t } from '../i18n';

import type { BackupPreferences } from '../api/generated/types.gen';
import { configEdits } from '../utils/configEdits';

const sharedSettings = [
  'add_new_to_favorites',
  'compression_preset',
  'confirm_before_apply_latest',
  'confirm_before_apply_snapshot',
  'default_delete_before_apply',
  'extra_backup_when_apply',
  'max_auto_backup_count',
  'max_extra_backup_count',
  'prompt_when_auto_backup',
] as const satisfies readonly (keyof BackupPreferences)[];

let baseline = structuredClone(DEFAULT_CONFIG) as Config;
let saves = Promise.resolve(true);
let generation = 0;
const copyConfig = (value: Config): Config => JSON.parse(JSON.stringify(value));
const config = ref<Config>(structuredClone(DEFAULT_CONFIG));
const deviceGameStatuses = ref<DeviceGameStatus[]>([]);
const isLoading = ref(false);
let latestRead: Promise<boolean> | null = null;
let readSequence = 0;

async function whenConfigReady(): Promise<boolean> {
  while (true) {
    const pending = latestRead ?? refreshConfig();
    const loaded = await pending;
    if (pending === latestRead) return loaded;
  }
}
async function readConfig(libraryOnly: boolean, isCurrent = () => true): Promise<boolean> {
  if (!isCurrent()) return false;
  const sequence = ++readSequence;
  const externalIsCurrent = isCurrent;
  isCurrent = () => sequence === readSequence && externalIsCurrent();
  isLoading.value = true;
  try {
    const precedingSaves = saves;
    if (libraryOnly) await precedingSaves;
    const result = await commands.getLocalConfig();
    if (result.status === 'error') {
      throw new Error(result.error);
    }
    const statuses = await commands.getCurrentDeviceGameStatuses();
    if (statuses.status === 'error') throw new Error(statuses.error);
    if (!isCurrent() || (libraryOnly && precedingSaves !== saves)) return false;
    if (libraryOnly && generation > 0) {
      const updated = copyConfig(result.data);
      if (isEqual(config.value.favorites, baseline.favorites)) {
        config.value.favorites = result.data.favorites;
        baseline.favorites = updated.favorites;
      }
      for (const key of sharedSettings) {
        if (
          isEqual(config.value.settings[key], baseline.settings[key]) &&
          !isEqual(updated.settings[key], baseline.settings[key])
        ) {
          Reflect.set(config.value.settings, key, result.data.settings[key]);
          Reflect.set(baseline.settings, key, updated.settings[key]);
        }
      }
      baseline.games = updated.games;
      // Cloud metadata refresh must not replace local settings being edited.
      config.value.games = shareUnchangedItems(
        config.value.games,
        result.data.games,
        (game) => game.storage_key || game.name
      );
      if (
        isEqual(config.value.devices, baseline.devices) &&
        !isEqual(config.value.devices, result.data.devices)
      ) {
        baseline.devices = updated.devices;
        config.value.devices = result.data.devices;
      }
    } else {
      generation++;
      baseline = copyConfig(result.data);
      config.value = result.data;
    }
    if (!isEqual(deviceGameStatuses.value, statuses.data)) {
      deviceGameStatuses.value = statuses.data;
    }
    return true;
  } catch (e) {
    if (!isCurrent()) return false;
    error(`Failed to load config: ${e}`);
    // Background library refreshes report through the cloud status instead.
    if (!libraryOnly) notifyError($t('error.config_load_failed'));
    return false;
  } finally {
    if (sequence === readSequence) isLoading.value = false;
  }
}

function refreshConfig(): Promise<boolean> {
  latestRead = readConfig(false);
  return latestRead;
}

function refreshLibraryConfig(isCurrent: () => boolean): Promise<boolean> {
  latestRead = readConfig(true, isCurrent);
  return latestRead;
}

function saveConfig(): Promise<boolean> {
  const snapshot = copyConfig(config.value);
  const current = generation;
  const from = baseline;
  saves = saves.then(() => persist(snapshot, current === generation ? baseline : from, current));
  return saves;
}

async function persist(snapshot: Config, from: Config, current: number): Promise<boolean> {
  try {
    const result = await commands.editConfig(configEdits(from, snapshot));
    if (result.status === 'error') {
      throw new Error(result.error);
    }
    if (current === generation) baseline = snapshot;
    return true;
  } catch (e) {
    error(`Failed to set config: ${e}`);
    notifyError($t('error.set_config_failed'), String(e));
    return false;
  }
}

void refreshConfig();

export function useConfig() {
  const isGameVisible = (gameId: string | undefined, fallbackName?: string) => {
    const identity = gameId || fallbackName;
    return deviceGameStatuses.value.find((status) => status.game_id === identity)?.visible ?? true;
  };
  return {
    config,
    deviceGameStatuses,
    isGameVisible,
    isLoading,
    refreshConfig,
    refreshLibraryConfig,
    saveConfig,
    whenConfigReady,
    initialConfigLoaded: () => generation > 0,
  };
}
