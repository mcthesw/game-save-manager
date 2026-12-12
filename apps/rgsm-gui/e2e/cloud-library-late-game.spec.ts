import { test, expect } from '@playwright/test';
import { existsSync } from 'node:fs';
import { DEVICE_A_NAME, GAME_NAME } from './support/constants';
import {
  cloudPaths,
  expectSharedLibraryHasGame,
  localArchivePath,
  readJson,
} from './support/cloud-assertions';
import { seedEmptyCloudWithLocalGame } from './support/cloud-fixture';
import {
  connectLibrary,
  createLibrary,
  createPublishedSnapshot,
  downloadSnapshot,
  expectLibraryKind,
  openGame,
  openDeviceSettings,
  libraryDevices,
  openSyncSettings,
  refreshCloudView,
} from './support/gui';
import { addGameViaApi } from './support/local-gui';
import { createRunRoot, hostPost } from './support/rgsm-instance';
import { startDualSession } from './support/session';

test('game added after empty V2 creation is published for the second device', async ({
  browser,
}) => {
  const runRoot = await createRunRoot('late-game');
  const seeded = await seedEmptyCloudWithLocalGame(runRoot, {
    gameOnA: false,
    gameOnB: false,
  });
  const session = await startDualSession(browser, { ...seeded, runRoot, label: 'late-game' });
  let failed = false;
  try {
    await createLibrary(session.pageA);
    expect((await readJson(cloudPaths(seeded.cloudRoot).sharedLibrary)).games).toEqual([]);
    await session.pageB.reload();
    await openSyncSettings(session.pageB);
    await expectLibraryKind(session.pageB, 'active');
    await connectLibrary(session.pageB);

    await addGameViaApi(session.hostA, GAME_NAME, [
      { type: 'File', path: seeded.deviceA.savePath },
    ]);

    // The filesystem provider can expose an unfinished write while the worker
    // publishes. Retry the read and assertions together, not just a parsed value.
    await expect(async () => {
      const library = await readJson(cloudPaths(seeded.cloudRoot).sharedLibrary);
      expect(
        (library.games as Array<{ storage_key: string }>).map((game) => game.storage_key)
      ).toContain(GAME_NAME);
      expectSharedLibraryHasGame(library);
    }).toPass({ timeout: 20_000 });

    await session.pageB.reload();
    await openSyncSettings(session.pageB);
    await refreshCloudView(session.pageB);
    await expect
      .poll(async () => {
        const config = await hostPost<{ games: Array<{ name: string }> }>(
          session.hostB,
          '/api/v1/get-local-config'
        );
        return config.data.games.map((game) => game.name);
      })
      .toContain(GAME_NAME);

    const row = session.pageB.locator(`[data-game-id="${GAME_NAME}"]`);
    const manage = row.getByRole('button', { name: 'Manage on this device' });
    await expect(manage).toBeVisible();
    const statuses = async () =>
      (
        await hostPost<Array<{ game_id: string; managed: boolean; visible: boolean }>>(
          session.hostB,
          '/api/v1/get-current-device-game-statuses'
        )
      ).data.find((item) => item.game_id === GAME_NAME);
    expect(await statuses()).toMatchObject({ managed: false, visible: false });
    await manage.click();
    await expect.poll(statuses).toMatchObject({ managed: true, visible: true });
    await session.pageA.reload();
    await openGame(session.pageA);
    const snapshotId = await createPublishedSnapshot(
      session.pageA,
      session.hostA,
      'Published after empty library creation'
    );
    await openGame(session.pageB);
    await downloadSnapshot(session.pageB, snapshotId);
    expect(existsSync(localArchivePath(seeded.deviceB.appDataDir, snapshotId))).toBe(true);
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    await session.close(failed);
  }
});

test('batch enrollment defaults to cloud backup and keeps existing archives remote', async ({
  browser,
}, testInfo) => {
  const runRoot = await createRunRoot('batch-enrollment');
  const seeded = await seedEmptyCloudWithLocalGame(runRoot, { gameOnB: false });
  const session = await startDualSession(browser, {
    ...seeded,
    runRoot,
    label: 'batch-enrollment',
  });
  let failed = false;
  try {
    const { pageA, pageB, hostA, hostB } = session;
    await createLibrary(pageA);
    const snapshot = await createPublishedSnapshot(pageA, hostA, 'Before enrollment');
    await connectLibrary(pageB);
    await openDeviceSettings(pageB);
    const row = libraryDevices(pageB)
      .locator('div.border-t')
      .filter({ has: pageB.getByText(DEVICE_A_NAME, { exact: true }) });
    await row.getByRole('button', { name: 'Copy settings' }).click();
    const dialog = pageB.getByRole('dialog');
    await dialog.getByRole('checkbox', { name: GAME_NAME }).click();
    await pageB.setViewportSize({ width: 800, height: 660 });
    await expect(
      dialog.getByRole('combobox', { name: 'Sync for newly added games' })
    ).toContainText('Cloud Backup');
    await pageB.screenshot({ path: testInfo.outputPath('batch-enrollment.png') });
    await dialog.getByRole('button', { name: 'Copy settings', exact: true }).click();
    await expect(dialog).toBeHidden();
    await expect
      .poll(
        async () =>
          (
            await hostPost<Array<{ managed: boolean; sync_mode: string; enable_pending: boolean }>>(
              hostB,
              '/api/v1/get-current-device-game-statuses'
            )
          ).data[0],
        { timeout: 20000 }
      )
      .toMatchObject({ managed: true, sync_mode: 'cloud_backup', enable_pending: false });
    expect(existsSync(localArchivePath(seeded.deviceB.appDataDir, snapshot))).toBe(false);
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    await session.close(failed);
  }
});
