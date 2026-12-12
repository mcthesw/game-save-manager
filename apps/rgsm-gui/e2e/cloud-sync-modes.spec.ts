import { test, expect } from '@playwright/test';
import { existsSync } from 'node:fs';
import { basename, join } from 'node:path';
import { DEVICE_A_ID, DEVICE_B_ID, GAME_NAME, STORAGE_KEY } from './support/constants';
import {
  cloudArchivePath,
  deviceGameSettings,
  localArchivePath,
  readDeviceProfile,
} from './support/cloud-assertions';
import { readSave, seedEmptyCloudWithLocalGame, writeSave } from './support/cloud-fixture';
import {
  changeGameMode,
  connectLibrary,
  createLibrary,
  createPublishedSnapshot,
  createSnapshotViaApi,
  enableMode,
  latestSnapshotId,
  openSyncSettings,
} from './support/gui';
import { addGameViaApi, getLocalGame, updateGameViaApi } from './support/local-gui';
import { startLocalSession } from './support/local-session';
import { createRunRoot } from './support/rgsm-instance';
import { startDualSession } from './support/session';

test('editing and adding games keeps the selected sync mode after reload', async ({ browser }) => {
  const runRoot = await createRunRoot('mode-edits');
  const { deviceA } = await seedEmptyCloudWithLocalGame(runRoot);
  const session = await startLocalSession(browser, {
    runRoot,
    device: deviceA,
    label: 'mode-edits',
  });
  const { page, host } = session;
  let failed = false;
  try {
    await createLibrary(page);
    const mode = page
      .locator(`[data-game-id="${STORAGE_KEY}"]`)
      .getByRole('button', { name: 'Sync mode' });
    await enableMode(page, host, 'Multi-device Sync', 'Keep in cloud');
    const game = await getLocalGame(host, GAME_NAME);
    game.save_paths[0].delete_before_apply = !game.save_paths[0].delete_before_apply;
    await updateGameViaApi(host, STORAGE_KEY, game);
    await page.reload();
    await openSyncSettings(page);
    await expect(mode).toHaveText('Multi-device Sync');

    await changeGameMode(page, 'Manual');
    await addGameViaApi(host, 'Glass Harbor', [{ type: 'File', path: deviceA.savePath }]);
    await page.reload();
    await openSyncSettings(page);
    await expect(mode).toHaveText('Manual');
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    await session.close(failed);
  }
});

test('sync modes and enable catch-up', async ({ browser }) => {
  const runRoot = await createRunRoot('modes');
  const seeded = await seedEmptyCloudWithLocalGame(runRoot);
  const session = await startDualSession(browser, { ...seeded, runRoot, label: 'modes' });
  let failed = false;
  try {
    await createLibrary(session.pageA);
    const existing = await createPublishedSnapshot(session.pageA, session.hostA, 'Existing cloud');
    await connectLibrary(session.pageB);

    await changeGameMode(session.pageA, 'Manual');
    expect(
      deviceGameSettings(await readDeviceProfile(seeded.cloudRoot, DEVICE_A_ID)).sync_mode
    ).toBe('manual');
    await writeSave(seeded.deviceA, 'manual-stays-local\n');
    await createSnapshotViaApi(session.hostA, 'Manual local');
    const manualId = await latestSnapshotId(session.hostA, 'Manual local');
    expect(existsSync(cloudArchivePath(seeded.cloudRoot, manualId))).toBe(false);

    await enableMode(session.pageA, session.hostA, 'Cloud Backup', 'Keep in cloud');
    expect(existsSync(localArchivePath(seeded.deviceB.appDataDir, existing))).toBe(false);
    await writeSave(seeded.deviceA, 'cloud-backup-auto\n');
    await createSnapshotViaApi(session.hostA, 'Auto upload');
    const autoId = await latestSnapshotId(session.hostA, 'Auto upload');
    const autoCloudCopy = join(
      seeded.cloudRoot,
      'v2',
      'archives',
      STORAGE_KEY,
      basename(localArchivePath(seeded.deviceA.appDataDir, autoId))
    );
    await expect.poll(() => existsSync(autoCloudCopy), { timeout: 15_000 }).toBe(true);

    const beforeB = await readSave(seeded.deviceB);
    await enableMode(session.pageB, session.hostB, 'Cloud Backup', 'Download to this device');
    expect(existsSync(localArchivePath(seeded.deviceB.appDataDir, existing))).toBe(true);
    expect(await readSave(seeded.deviceB)).toBe(beforeB);

    await enableMode(session.pageB, session.hostB, 'Multi-device Sync', 'Keep in cloud');
    expect(
      deviceGameSettings(await readDeviceProfile(seeded.cloudRoot, DEVICE_B_ID)).sync_mode
    ).toBe('multi_device_sync');
    // Separate progress must still be backed up; transfer does not choose a live save.
    await writeSave(seeded.deviceB, 'independent-progress-on-b\n');
    await createSnapshotViaApi(session.hostB, 'Independent B branch');
    const branchId = await latestSnapshotId(session.hostB, 'Independent B branch');
    const branchCloudCopy = join(
      seeded.cloudRoot,
      'v2',
      'archives',
      STORAGE_KEY,
      basename(localArchivePath(seeded.deviceB.appDataDir, branchId))
    );
    await expect.poll(() => existsSync(branchCloudCopy), { timeout: 15_000 }).toBe(true);
    expect(await readSave(seeded.deviceA)).toBe('cloud-backup-auto\n');
    expect(await readSave(seeded.deviceB)).toBe('independent-progress-on-b\n');
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    await session.close(failed);
  }
});
