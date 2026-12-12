<script setup lang="ts">
import { useGameDeletion } from '../composables/useGameDeletion';
import { computed, ref, type Component } from 'vue';
import { useRouter } from 'vue-router';
import { commands, type CloudArchiveGameView, type SyncMode } from '../api/commands';
import { notifyError } from '../composables/useActivityCenter';
import { getGameManagementPath } from '../composables/useGameManagementRoute';
import { useCloudLibrary } from '../composables/useCloudLibrary';
import { $t } from '../i18n';
import { Archive, ChevronDown, Hand, Trash2, Zap } from '@lucide/vue';
import { KInput, KMenu, KSwitch, KTag, type KMenuEntry } from '../ui/kit';

/** Name takes the leftover width; the other columns keep a fixed footprint. */
const ROW_GRID =
  'grid grid-cols-[minmax(10rem,1fr)_5.5rem_8rem_minmax(0,9rem)_4rem_2.25rem] items-center gap-3';

const router = useRouter();
const gameDeletion = useGameDeletion();
const { library, lastError, refresh: refreshLibrary } = useCloudLibrary();
const search = ref('');
const modeGame = ref<CloudArchiveGameView | null>(null);
const pendingMode = ref<SyncMode>('cloud_backup');
const progressGame = ref<CloudArchiveGameView | null>(null);
const busyGameId = ref('');
const fleet = ref<{ load: () => Promise<void> } | null>(null);
const definitionGameId = ref('');
const publishingGame = ref(false);
const { config, deviceGameStatuses, refreshConfig } = useConfig();

// Until the cloud answers, list what this device already knows so the page never looks emptied.
const localRows = computed<CloudArchiveGameView[]>(() =>
  config.value.games.flatMap((game) => {
    const id = game.storage_key || game.name;
    const status = deviceGameStatuses.value.find((item) => item.game_id === id);
    if (!status) return [];
    return {
      advertised_head_count: 0,
      both_available_count: 0,
      cloud_count: 0,
      cloud_only_count: 0,
      cloud_sync_enabled: game.cloud_sync_enabled ?? false,
      definition_conflict: status.definition_conflict,
      device_heads: {},
      game_id: id,
      has_update: false,
      live_save_snapshot_on_exit: false,
      local_count: status.local_snapshots,
      local_only: !status.shared && !status.definition_conflict,
      local_only_count: 0,
      managed: status.managed,
      metadata_sync_pending: status.metadata_sync_pending,
      name: game.name,
      other_device_only_count: 0,
      pending_deletions: [],
      requires_choice: false,
      retention_limit: status.retention_limit,
      snapshots: [],
      sync_mode: status.sync_mode,
      unavailable_count: 0,
      visible: status.visible,
    } satisfies CloudArchiveGameView;
  })
);
const cloudReady = computed(() => library.value !== null);

const games = computed(() => {
  const keyword = search.value.trim().toLowerCase();
  const rows =
    library.value?.games.map((row) => {
      const local = localRows.value.find((item) => item.game_id === row.game_id);
      return local
        ? {
            ...row,
            cloud_sync_enabled: local.cloud_sync_enabled,
            managed: local.managed,
            sync_mode: local.sync_mode,
          }
        : row;
    }) ?? localRows.value;
  if (!keyword) return rows;
  return rows.filter((game) => game.name.toLowerCase().includes(keyword));
});

const MODE_META: Record<string, { labelKey: string; descKey: string; icon: Component }> = {
  manual: {
    labelKey: 'sync_settings.overview.mode_manual',
    descKey: 'sync_settings.archives.manual_sync_description',
    icon: Hand,
  },
  cloud_backup: {
    labelKey: 'sync_settings.overview.mode_snapshot',
    descKey: 'sync_settings.archives.snapshot_sync_description',
    icon: Archive,
  },
  multi_device_sync: {
    labelKey: 'sync_settings.overview.mode_live',
    descKey: 'sync_settings.archives.live_save_sync_description',
    icon: Zap,
  },
};

function modeIcon(mode: SyncMode) {
  return MODE_META[mode]?.icon ?? Hand;
}
function modeLabel(mode: SyncMode) {
  return $t(MODE_META[mode]?.labelKey ?? 'sync_settings.overview.mode_manual');
}
function modeEntries(game: CloudArchiveGameView): KMenuEntry[] {
  return (['manual', 'cloud_backup', 'multi_device_sync'] as const).map((mode) => ({
    type: 'item',
    key: mode,
    label: $t(MODE_META[mode].labelKey),
    description: $t(MODE_META[mode].descKey),
    icon: MODE_META[mode].icon,
    active: game.sync_mode === mode,
  }));
}

function normalizeMode(mode: SyncMode | string): 'manual' | 'cloud_backup' | 'multi_device_sync' {
  if (mode === 'cloud_backup') return 'cloud_backup';
  if (mode === 'multi_device_sync') return 'multi_device_sync';
  return 'manual';
}

function needsProgressChoice(game: CloudArchiveGameView) {
  return game.managed && game.cloud_sync_enabled && (game.requires_choice || game.has_update);
}

function policyStatus(game: CloudArchiveGameView) {
  return deviceGameStatuses.value.find((status) => status.game_id === game.game_id);
}
function syncStatus(game: CloudArchiveGameView) {
  const policy = policyStatus(game);
  if (policy?.enable_pending) return 'enable_pending';
  if (policy?.retention_pending) return 'retention_pending';
  if (game.definition_conflict) return 'conflict';
  if (game.metadata_sync_pending) return 'metadata_pending';
  if (!cloudReady.value) return lastError.value ? 'unavailable' : 'loading';
  if (game.local_only) return 'local_only';
  if (!game.managed || !game.cloud_sync_enabled) return 'disabled';
  if (game.requires_choice) return 'conflict';
  if (game.has_update) return 'update_available';
  return 'synced';
}

function statusTone(status: ReturnType<typeof syncStatus>) {
  if (status === 'synced') return 'success' as const;
  if (status === 'update_available') return 'accent' as const;
  if (status === 'conflict') return 'warning' as const;
  return 'neutral' as const;
}

function statusLabel(status: ReturnType<typeof syncStatus>) {
  return $t(`sync_settings.overview.status_${status}`);
}

async function reload() {
  await refreshConfig();
  await fleet.value?.load();
}

async function changeMode(game: CloudArchiveGameView, mode: string | number | boolean) {
  if (!game.managed || !game.cloud_sync_enabled) return;
  const next = normalizeMode(String(mode));
  if (next === normalizeMode(game.sync_mode)) return;
  if (next === 'cloud_backup' || next === 'multi_device_sync') {
    modeGame.value = game;
    pendingMode.value = next as SyncMode;
    return;
  }
  const result = await commands.setGameSyncMode(
    game.game_id,
    next as SyncMode,
    'keep_remote',
    null,
    true
  );
  if (result.status === 'error') {
    notifyError($t('sync_settings.archives.mode_change_failed'), result.error);
    await reload();
    return;
  }
  await reload();
}

async function setCloudEnabled(game: CloudArchiveGameView, enabled: boolean) {
  if (!game.managed) return;
  if (enabled && game.local_only) {
    publishingGame.value = true;
    definitionGameId.value = game.game_id;
    return;
  }
  busyGameId.value = game.game_id;
  try {
    const result = await commands.setGameSyncMode(
      game.game_id,
      normalizeMode(game.sync_mode) as SyncMode,
      'keep_remote',
      null,
      enabled
    );
    if (result.status === 'error') {
      notifyError($t('sync_settings.archives.mode_change_failed'), result.error);
      await reload();
      return;
    }
    await refreshConfig();
  } finally {
    busyGameId.value = '';
  }
}

async function finishDefinitionChoice() {
  const gameId = definitionGameId.value;
  const enable = publishingGame.value;
  await reload();
  const accepted = library.value?.games.find((game) => game.game_id === gameId);
  if (enable && accepted && !accepted.local_only && !accepted.definition_conflict) {
    await setCloudEnabled({ ...accepted, sync_mode: 'manual' }, true);
  }
}

function deletionTarget(game: CloudArchiveGameView) {
  return {
    id: game.game_id,
    name: game.name,
    shared: !game.local_only && !game.definition_conflict,
    hasLocalData: game.managed || game.local_count > 0,
  };
}

async function deleteGame(game: CloudArchiveGameView, key: string) {
  if (await gameDeletion.remove(deletionTarget(game), key)) {
    await refreshLibrary();
    await reload();
  }
}

async function manageHere(game: CloudArchiveGameView) {
  const result = await commands.setDeviceGameManaged(game.game_id, true, true);
  if (result.status === 'error') return notifyError(result.error);
  await refreshLibrary();
  await reload();
}

function distribution(game: CloudArchiveGameView) {
  if (!cloudReady.value) {
    return game.local_count > 0
      ? $t('sync_settings.overview.dist_local', { count: game.local_count })
      : '';
  }
  const localOnly = game.local_only_count ?? 0;
  const cloudOnly = game.cloud_only_count ?? 0;
  const both = game.both_available_count ?? 0;
  const otherDevice = game.other_device_only_count ?? 0;
  const unavailable = game.unavailable_count ?? 0;
  const total = localOnly + cloudOnly + both + otherDevice + unavailable;
  if (total === 0) return $t('sync_settings.overview.dist_empty');
  const parts: string[] = [];
  const local = localOnly + both;
  const cloud = cloudOnly + both;
  if (local > 0) parts.push($t('sync_settings.overview.dist_local', { count: local }));
  if (cloud > 0) parts.push($t('sync_settings.overview.dist_cloud', { count: cloud }));
  if (otherDevice > 0)
    parts.push($t('sync_settings.overview.dist_other_device', { count: otherDevice }));
  if (unavailable > 0) parts.push($t('sync_settings.overview.dist_lost', { count: unavailable }));
  return parts.join(' \u00b7 ');
}

function openGame(game: CloudArchiveGameView) {
  void router.push(getGameManagementPath({ name: game.name, storage_key: game.game_id }));
}
</script>

<template>
  <section>
    <CloudArchivePanel ref="fleet" />

    <KInput
      v-model="search"
      class="mb-3 w-72"
      :placeholder="$t('sync_settings.overview.search')"
      :aria-label="$t('sync_settings.overview.search')"
    />

    <div class="overflow-x-auto rounded-md border border-border">
      <div class="min-w-[44rem]">
        <div
          :class="ROW_GRID"
          class="border-b border-border px-3 py-2 text-xs font-medium text-text-dim"
        >
          <span>{{ $t('sync_settings.overview.game_name') }}</span>
          <span class="text-center">{{ $t('sync_settings.overview.status') }}</span>
          <span>{{ $t('sync_settings.overview.mode') }}</span>
          <span>{{ $t('sync_settings.overview.distribution') }}</span>
          <span class="text-center">{{ $t('sync_settings.overview.local_sync') }}</span>
          <span class="sr-only">{{ $t('sync_settings.overview.delete_game') }}</span>
        </div>

        <div v-if="games.length === 0" class="px-3 py-8 text-center text-sm text-text-dim">
          {{
            !search.trim()
              ? $t('sync_settings.overview.no_games')
              : $t('sync_settings.overview.no_matches')
          }}
        </div>

        <div
          v-for="game in games"
          :key="game.game_id"
          :data-game-id="game.game_id"
          :class="ROW_GRID"
          class="border-b border-border px-3 py-2.5 last:border-b-0"
        >
          <div class="min-w-0">
            <button
              type="button"
              class="block max-w-full cursor-pointer truncate border-none bg-transparent p-0 text-left text-sm font-medium text-text transition-colors hover:text-accent"
              :title="game.name"
              @click="openGame(game)"
            >
              {{ game.name }}
            </button>
            <button
              v-if="game.definition_conflict"
              type="button"
              class="mt-0.5 block cursor-pointer border-none bg-transparent p-0 text-left text-xs text-warning"
              @click="
                publishingGame = false;
                definitionGameId = game.game_id;
              "
            >
              {{ $t('sync_settings.library.definitions.action') }}
            </button>
            <button
              v-if="needsProgressChoice(game)"
              type="button"
              class="mt-0.5 block cursor-pointer border-none bg-transparent p-0 text-left text-xs transition-colors hover:brightness-110"
              :class="game.requires_choice ? 'text-warning' : 'text-accent'"
              @click="progressGame = game"
            >
              {{
                $t(
                  game.requires_choice
                    ? 'sync_settings.overview.progress_needed'
                    : 'sync_settings.archives.progress.pending_compare'
                )
              }}
            </button>
          </div>

          <div class="flex justify-center">
            <KTag :tone="statusTone(syncStatus(game))">{{ statusLabel(syncStatus(game)) }}</KTag>
          </div>

          <KMenu
            :entries="modeEntries(game)"
            :aria-label="$t('sync_settings.overview.mode')"
            @select="(key: string) => changeMode(game, key)"
          >
            <button
              type="button"
              class="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-sm border border-transparent bg-transparent px-2 text-xs text-text transition-colors hover:bg-surface-2 focus-visible:outline-2 focus-visible:outline-accent disabled:cursor-not-allowed disabled:opacity-50"
              :disabled="!cloudReady || !game.managed || !game.cloud_sync_enabled"
              :aria-label="$t('sync_settings.overview.mode')"
            >
              <component :is="modeIcon(game.sync_mode)" :size="13" aria-hidden="true" />
              <span>{{ modeLabel(game.sync_mode) }}</span>
              <ChevronDown :size="11" class="text-text-dim" aria-hidden="true" />
            </button>
          </KMenu>

          <div class="truncate text-xs text-text-dim" :title="distribution(game)">
            {{ distribution(game) }}
          </div>

          <div class="flex justify-center">
            <KSwitch
              :model-value="
                game.managed && (game.cloud_sync_enabled || !!policyStatus(game)?.enable_pending)
              "
              :disabled="
                (!game.cloud_sync_enabled &&
                  !policyStatus(game)?.enable_pending &&
                  (game.definition_conflict || game.metadata_sync_pending)) ||
                !game.managed ||
                busyGameId === game.game_id
              "
              :aria-label="$t('sync_settings.overview.local_sync')"
              @update:model-value="setCloudEnabled(game, Boolean($event))"
            />
          </div>

          <div class="flex items-center gap-1">
            <button
              v-if="cloudReady && !game.managed && !game.local_only && !game.definition_conflict"
              type="button"
              class="text-xs text-accent"
              @click="manageHere(game)"
            >
              {{ $t('manage.add_to_device') }}
            </button>
            <KMenu
              v-if="cloudReady"
              :entries="gameDeletion.entries(deletionTarget(game))"
              :aria-label="$t('manage.delete_actions')"
              @select="(key: string) => deleteGame(game, key)"
            >
              <button
                type="button"
                class="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-sm border border-border bg-surface text-text-dim hover:border-danger hover:text-danger"
                :aria-label="$t('manage.delete_actions')"
              >
                <Trash2 :size="14" aria-hidden="true" />
              </button>
            </KMenu>
          </div>
        </div>
      </div>
    </div>

    <V2ConflictReviewDialog
      v-if="progressGame"
      :model-value="progressGame !== null"
      :game-id="progressGame.game_id"
      :game-name="progressGame.name"
      @update:model-value="progressGame = null"
      @resolved="
        progressGame = null;
        reload();
      "
    />
    <CloudSyncModeDialog v-model:game="modeGame" :mode="pendingMode" @updated="reload" />
    <CloudLibraryJoinDialog
      v-if="definitionGameId"
      :model-value="Boolean(definitionGameId)"
      :game-id="definitionGameId"
      :publish-local="publishingGame"
      @update:model-value="definitionGameId = ''"
      @joined="finishDefinitionChoice"
    />
  </section>
</template>
