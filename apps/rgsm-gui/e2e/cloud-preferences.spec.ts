import { test, expect } from '@playwright/test';
import { writeFile } from 'node:fs/promises';
import { cloudPaths, readJson } from './support/cloud-assertions';
import { seedEmptyCloudWithLocalGame } from './support/cloud-fixture';
import { startDualSession } from './support/session';
import { createRunRoot, hostPost } from './support/rgsm-instance';
import { createLibrary, openDeviceSettings } from './support/gui';
import { updateSettings } from './support/local-gui';
import type { PreferenceReview, SharedPreferences } from '../src/api/commands';

test('preference overrides, queued edits and concurrent changes survive a refresh', async ({
  browser,
}, testInfo) => {
  const runRoot = await createRunRoot('preference-review');
  const scene = await seedEmptyCloudWithLocalGame(runRoot);
  const session = await startDualSession(browser, {
    runRoot,
    ...scene,
    label: 'preference-review',
  });
  const { hostA: host, pageA: page } = session;
  const path = cloudPaths(scene.cloudRoot).sharedLibrary;
  const status = async () =>
    (await hostPost<PreferenceReview>(host, '/api/v1/library-preferences', {})).data;
  const refresh = async () => {
    const result = await hostPost(host, '/api/v1/refresh-cloud-archive-library');
    expect(result.ok, result.raw).toBe(true);
  };
  let failed = false;
  try {
    await createLibrary(page);
    await openDeviceSettings(page);
    const toggle = page.getByRole('switch', { name: /Backup and restore.*Use this device/ });
    await expect(toggle).not.toBeChecked();
    await toggle.click();
    await expect(toggle).toBeChecked();
    await updateSettings(host, { max_auto_backup_count: 62 });
    await refresh();
    const privateReview = await status();
    expect(privateReview.local.backup.max_auto_backup_count).toBe(62);
    expect(privateReview.shared!.backup.max_auto_backup_count).not.toBe(62);
    const inherited = await hostPost<PreferenceReview>(host, '/api/v1/library-preferences', {
      edit: { revision: privateReview.revision, backup: true, choice: 'inherit' },
    });
    expect(inherited.ok, inherited.raw).toBe(true);
    expect(inherited.data.local.backup).toEqual(inherited.data.shared!.backup);
    await updateSettings(host, { max_auto_backup_count: 50 });
    await expect.poll(async () => (await status()).shared?.backup.max_auto_backup_count).toBe(50);
    const remote = await readJson(path);
    await writeFile(path, 'offline');
    await updateSettings(host, { max_auto_backup_count: 60, compression_preset: 'Fast' });
    const backup = (remote.preferences as SharedPreferences).backup;
    backup.max_auto_backup_count = 75;
    backup.compression_preset = 'Best';
    await writeFile(path, JSON.stringify(remote));
    await refresh();
    expect((await status()).backup_conflict).toBe(true);
    await page.reload();
    await openDeviceSettings(page);
    await expect(page.getByText('Review changes from both devices')).toBeVisible();
    await page.setViewportSize({ width: 850, height: 760 });
    await page.getByText('Share this version', { exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath('preference-review.png') });
    await expect(page.getByText('Favor speed', { exact: true })).toBeVisible();
    await expect(page.getByText('Favor size', { exact: true })).toBeVisible();
    await page.getByText('Share this version', { exact: true }).click();
    await expect.poll(async () => (await status()).shared?.backup.max_auto_backup_count).toBe(60);
    expect((await status()).backup_conflict).toBe(false);
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    await session.close(failed);
  }
});
