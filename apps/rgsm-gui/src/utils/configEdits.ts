import { isEqual } from 'lodash-unified';
import type { Config, ConfigEdits, Device, Game, LocationEdit } from '../api/generated/types.gen';

function fields(before: object = {}, after: object = {}) {
  return Object.fromEntries(
    Object.entries(after).filter(([key, value]) => !isEqual(Reflect.get(before, key), value))
  );
}

function gameOrder(games: Game[]) {
  return games.map((game) => game.storage_key || game.name);
}

function deviceEdit(device: Device, previous?: Device) {
  const variables = Object.fromEntries(
    Object.entries(device.path_variables ?? {}).filter(
      ([key, value]) => value !== previous?.path_variables?.[key]
    )
  );
  const removed_variables = Object.keys(previous?.path_variables ?? {}).filter(
    (key) => device.path_variables?.[key] === undefined
  );
  return {
    id: device.id,
    ...(device.name !== previous?.name ? { name: device.name } : {}),
    ...(Object.keys(variables).length ? { variables } : {}),
    ...(removed_variables.length ? { removed_variables } : {}),
    ...(!isEqual(previous?.resources ?? [], device.resources ?? []) ||
    device.next_resource_id !== previous?.next_resource_id
      ? {
          resources: device.resources ?? [],
          previous_resources: previous?.resources ?? [],
          next_resource_id: device.next_resource_id,
        }
      : {}),
  };
}

export function configEdits(before: Config, after: Config): ConfigEdits {
  const settings = fields(before.settings, after.settings);
  delete settings.appearance;
  const appearance = fields(before.settings.appearance, after.settings.appearance);
  const quick_action = fields(before.quick_action, after.quick_action);
  const locations: LocationEdit[] = [];
  const bindings: NonNullable<ConfigEdits['bindings']> = {};
  const oldGames = new Map(before.games.map((game) => [game.storage_key, game]));
  for (const game of after.games) {
    const previous = oldGames.get(game.storage_key);
    if (!previous || !game.storage_key) continue;
    for (const [device, binding] of Object.entries(game.device_bindings ?? {})) {
      if (!isEqual(binding, previous.device_bindings?.[device]))
        bindings[game.storage_key] = binding;
    }
    for (const [device, path] of Object.entries(game.game_paths ?? {})) {
      if (path !== previous.game_paths?.[device])
        locations.push({ game: game.storage_key, device, path });
    }
    for (const unit of game.save_paths) {
      if (unit.source.type !== 'devicePaths' || unit.id === undefined) continue;
      const old = previous.save_paths.find((candidate) => candidate.id === unit.id);
      if (old?.source.type !== 'devicePaths') continue;
      for (const [device, path] of Object.entries(unit.source.paths ?? {})) {
        if (path !== old.source.paths?.[device])
          locations.push({ game: game.storage_key, device, path, unit: unit.id });
      }
    }
  }
  const order = gameOrder(after.games);
  return {
    settings,
    appearance,
    quick_action,
    locations,
    bindings,
    devices: Object.values(after.devices ?? {})
      .filter((device) => !isEqual(device, before.devices?.[device.id]))
      .map((device) => deviceEdit(device, before.devices?.[device.id])),
    removed_devices: Object.keys(before.devices ?? {}).filter((id) => !after.devices?.[id]),
    ...(!isEqual(before.favorites, after.favorites) ? { favorites: after.favorites ?? [] } : {}),
    ...(!isEqual(gameOrder(before.games), order) ? { order } : {}),
    ...(before.backup_path !== after.backup_path ? { backup_path: after.backup_path } : {}),
  };
}
