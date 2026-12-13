import { expect, test } from '@playwright/test';
import { join } from 'node:path';
import { startJoinCodeWebDav } from './support/join-code-webdav';
import { seedLocalConfig } from './support/local-fixture';
import { createRunRoot, hostPost, removeRunRoot, startRgsmHost } from './support/rgsm-instance';

async function countCreationRequests(gameCount: number) {
  let requests = 0;
  const root = await createRunRoot('create-requests');
  const dav = await startJoinCodeWebDav(async () => {
    requests++;
  });
  try {
    const device = await seedLocalConfig(root, {
      games: Array.from({ length: gameCount }, (_, i) => ({ name: `Game ${i}`, units: [] })),
      settings: {
        cloud_settings: { backend: dav.backend, root_path: '/', auto_sync_interval: 0 },
      },
    });
    const host = await startRgsmHost({
      appDataDir: device.appDataDir,
      deviceId: device.id,
      logPath: join(root, 'host.log'),
    });
    try {
      requests = 0;
      const created = await hostPost(host, '/api/v1/create-cloud-library', { confirmed: true });
      expect(created.ok, created.raw).toBe(true);
      const library = JSON.parse(dav.files.get('/v2/shared-library.json')!.toString());
      expect(library.games).toHaveLength(gameCount);
      return requests;
    } finally {
      await host.stop();
    }
  } finally {
    await dav.close();
    await removeRunRoot(root);
  }
}

test('creating a library does not reread shared metadata for each empty game', async () => {
  const single = await countCreationRequests(1);
  expect(await countCreationRequests(12)).toBe(single);
});
