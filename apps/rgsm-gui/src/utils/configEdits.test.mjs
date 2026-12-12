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
