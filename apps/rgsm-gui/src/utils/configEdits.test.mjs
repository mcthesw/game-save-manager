import test from 'node:test';
import assert from 'node:assert/strict';
import { configEdits } from './configEdits.ts';

const config = {
  settings: { locale: 'en', appearance: { snapshot_time_format: 'relative' } },
  quick_action: { quick_action_game_id: 'demo' },
  games: [
    {
      storage_key: 'demo',
      save_paths: [{ id: 4, source: { type: 'devicePaths', paths: { A: 'one' } } }],
    },
  ],
};

test('language edits omit game, device and hotkey values', () => {
  const edits = configEdits(config, { ...config, settings: { ...config.settings, locale: 'zh' } });
  assert.deepEqual(edits.settings, { locale: 'zh' });
  assert.deepEqual(edits.locations, []);
  assert.deepEqual(edits.quick_action, {});
  assert.equal(edits.order, undefined);
});

test('copied paths refer to stable unit and game identities', () => {
  const next = structuredClone(config);
  next.games[0].save_paths[0].source.paths.B = 'two';
  assert.deepEqual(configEdits(config, next).locations, [
    { game: 'demo', unit: 4, device: 'B', path: 'two' },
  ]);
});

test('renaming a device does not resubmit its resources and path variables', () => {
  const device = { id: 'A', name: 'Old', resources: [], path_variables: { SAVE: 'C:/save' } };
  const edits = configEdits(
    { ...config, devices: { A: device } },
    { ...config, devices: { A: { ...device, name: 'New' } } }
  );
  assert.deepEqual(edits.devices, [{ id: 'A', name: 'New' }]);
});

test('only changed path variables are sent', () => {
  const device = { id: 'A', name: 'Desk', path_variables: { A: 'a', B: 'b', C: 'c' } };
  const edits = configEdits(
    { ...config, devices: { A: device } },
    { ...config, devices: { A: { ...device, path_variables: { A: 'new', B: 'b' } } } }
  );
  assert.deepEqual(edits.devices, [{ id: 'A', variables: { A: 'new' }, removed_variables: ['C'] }]);
});
