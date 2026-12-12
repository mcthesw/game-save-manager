<script setup lang="ts">
import { Copy, RefreshCw, Trash2 } from '@lucide/vue';

import { commands, type CloudDeviceProfileView, type SyncMode } from '../api/commands';
import { $t } from '../i18n';
import { notifyError, notifySuccess } from '../composables/useActivityCenter';
import { KAlert, KButton, KTag, KDialog, KCheckbox, KSelect } from '../ui/kit';
import { useConfig } from '../composables/useConfig';
import {
  clearCloudLibrary,
  refreshCloudLibrary,
  useCloudLibrary,
} from '../composables/useCloudLibrary';

const feedback = useFeedback();
const emit = defineEmits<{ reused: [] }>();
const { deviceProfiles: profiles, lastError } = useCloudLibrary();
const loading = ref(false);
const removing = ref('');
const reusing = ref('');

const source = ref<CloudDeviceProfileView>();
const { config, deviceGameStatuses } = useConfig();
const open = ref(false);
const groups = ['locations', 'automation', 'hotkeys', 'feedback', 'soundFiles'] as const;
const modes = computed(() => [
  { value: 'off', label: $t('sync_settings.overview.status_disabled') },
  { value: 'manual', label: $t('sync_settings.overview.mode_manual') },
  { value: 'cloud_backup', label: $t('sync_settings.overview.mode_snapshot') },
  { value: 'multi_device_sync', label: $t('sync_settings.overview.mode_live') },
]);
const defaults = () => ({
  additionalMode: 'cloud_backup' as SyncMode | 'off',
  locations: false,
  automation: false,
  hotkeys: false,
  feedback: false,
  soundFiles: false,
  additionalGames: [] as string[],
});
const options = ref(defaults());
const extraGames = computed(() =>
  config.value.games.filter(
    (game) =>
      game.storage_key &&
      source.value?.managed_games.includes(game.storage_key) &&
      deviceGameStatuses.value.some(
        (item) => item.game_id === game.storage_key && item.shared && !item.managed
      )
  )
);
function select(profile: CloudDeviceProfileView) {
  source.value = profile;
  options.value = defaults();
  open.value = true;
}
function toggle(id: string) {
  const ids = options.value.additionalGames;
  options.value.additionalGames = ids.includes(id)
    ? ids.filter((value) => value !== id)
    : [...ids, id];
}
async function reuse() {
  const profile = source.value;
  if (!profile || reusing.value) return;
  reusing.value = profile.device_id;
  try {
    const { additionalMode, ...selection } = options.value;
    const result = await commands.reuseCloudDeviceLocations(profile.device_id, {
      ...selection,
      additionalMode:
        selection.additionalGames.length && additionalMode !== 'off' ? additionalMode : null,
    });
    if (result.status === 'error') {
      notifyError($t('cloud_join.reuse.save_failed'), result.error);
      return;
    }
    await useConfig().refreshConfig();
    clearCloudLibrary();
    await refreshCloudLibrary();
    open.value = false;
    emit('reused');
    notifySuccess($t('cloud_join.reuse.success', { count: result.data }));
  } catch {
    notifyError($t('cloud_join.reuse.save_failed'));
  } finally {
    reusing.value = '';
  }
}

async function load() {
  loading.value = true;
  try {
    await refreshCloudLibrary(true);
  } finally {
    loading.value = false;
  }
}

async function remove(profile: CloudDeviceProfileView) {
  if (!profile.deleted) {
    try {
      await feedback.confirm(
        $t('sync_settings.archives.profiles.remove_confirm', { device: profile.name }),
        $t('sync_settings.archives.profiles.remove_title'),
        {
          confirmButtonText: $t('sync_settings.archives.profiles.remove_action'),
          cancelButtonText: $t('sync_settings.cancel'),
          type: 'warning',
        }
      );
    } catch {
      return;
    }
  }
  removing.value = profile.device_id;
  try {
    const result = await commands.removeCloudDeviceProfile(profile.device_id, true);
    if (result.status === 'error') {
      notifyError($t('sync_settings.archives.profiles.remove_incomplete'), result.error);
      await load();
      return;
    }
    notifySuccess(
      $t('sync_settings.archives.profiles.remove_success', {
        count: result.data.removed_heads,
      })
    );
    await load();
  } finally {
    removing.value = '';
  }
}
</script>

<template>
  <section>
    <div class="flex items-start justify-between gap-4">
      <div class="min-w-0">
        <h3 class="text-sm font-medium text-text">
          {{ $t('sync_settings.archives.profiles.title') }}
        </h3>
      </div>
      <KButton
        variant="ghost"
        size="sm"
        :aria-label="$t('common.refresh')"
        :loading="loading"
        @click="load"
      >
        <template #icon><RefreshCw :size="13" aria-hidden="true" /></template>
      </KButton>
    </div>
    <KAlert v-if="lastError" tone="warning" class="mt-3">
      <span class="block">{{ $t('sync_settings.archives.profiles.load_failed') }}</span>
      <span class="mt-0.5 block text-xs text-text-dim">{{ lastError }}</span>
    </KAlert>
    <div class="mt-3 flex flex-col">
      <div
        v-for="profile in profiles"
        :key="profile.device_id"
        class="flex items-center justify-between gap-3 border-t border-border py-2.5"
      >
        <div class="min-w-0">
          <div class="truncate text-sm font-medium text-text">{{ profile.name }}</div>
          <div class="truncate font-mono text-[11px] text-text-dim">{{ profile.device_id }}</div>
        </div>
        <div class="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
          <KButton
            v-if="!profile.current && !profile.deleted"
            variant="ghost"
            size="sm"
            :disabled="!!removing || !!reusing"
            :loading="reusing === profile.device_id"
            @click="select(profile)"
          >
            <template #icon><Copy :size="13" aria-hidden="true" /></template>
            {{ $t('cloud_join.reuse.action') }}
          </KButton>
          <KTag v-if="profile.current" tone="accent">
            {{ $t('sync_settings.archives.profiles.current') }}
          </KTag>
          <KTag v-if="profile.deleted">
            {{
              profile.deletion_incomplete
                ? $t('sync_settings.archives.profiles.incomplete')
                : $t('sync_settings.archives.profiles.removed')
            }}
          </KTag>
          <KTag v-if="profile.head_count > 0">
            {{ $t('sync_settings.archives.profiles.heads', { count: profile.head_count }) }}
          </KTag>
          <KButton
            v-if="!profile.current && (!profile.deleted || profile.deletion_incomplete)"
            variant="ghost"
            size="sm"
            class="text-danger"
            :loading="removing === profile.device_id"
            @click="remove(profile)"
          >
            <template #icon>
              <RefreshCw v-if="profile.deleted" :size="13" aria-hidden="true" />
              <Trash2 v-else :size="13" aria-hidden="true" />
            </template>
            {{
              profile.deleted
                ? $t('sync_settings.archives.profiles.retry')
                : $t('sync_settings.archives.profiles.remove_action')
            }}
          </KButton>
        </div>
      </div>
    </div>
    <KDialog v-model:open="open" :title="$t('cloud_join.reuse.title')">
      <div class="flex flex-col gap-3">
        <p class="text-sm text-text-dim">
          {{ $t('cloud_join.reuse.confirm', { device: source?.name }) }}
        </p>
        <KCheckbox v-for="key in groups" :key="key" v-model="options[key]">{{
          $t('cloud_join.reuse.' + key)
        }}</KCheckbox>
        <KAlert v-if="options.locations || options.soundFiles" tone="warning">{{
          $t('cloud_join.reuse.paths')
        }}</KAlert>
        <template v-if="extraGames.length">
          <h4 class="mt-2 text-sm font-medium">{{ $t('cloud_join.reuse.additional') }}</h4>
          <div class="flex max-h-44 flex-col gap-2 overflow-auto">
            <KCheckbox
              v-for="game in extraGames"
              :key="game.storage_key"
              :model-value="options.additionalGames.includes(game.storage_key!)"
              @update:model-value="toggle(game.storage_key!)"
              ><span class="break-all">{{ game.name }}</span></KCheckbox
            >
          </div>
          <div
            v-if="options.additionalGames.length"
            class="flex flex-wrap items-center justify-between gap-2"
          >
            <span class="text-sm">{{ $t('cloud_join.reuse.mode') }}</span>
            <KSelect
              v-model="options.additionalMode"
              :aria-label="$t('cloud_join.reuse.mode')"
              :options="modes"
            />
          </div>
        </template>
      </div>
      <template #footer>
        <KButton @click="open = false">{{ $t('common.cancel') }}</KButton>
        <KButton
          variant="primary"
          :loading="!!reusing"
          :disabled="!groups.some((k) => options[k]) && !options.additionalGames.length"
          @click="reuse"
          >{{ $t('cloud_join.reuse.action') }}</KButton
        >
      </template>
    </KDialog>
  </section>
</template>
