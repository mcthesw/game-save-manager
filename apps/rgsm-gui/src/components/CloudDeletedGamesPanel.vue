<script setup lang="ts">
import { ChevronDown, RefreshCw } from '@lucide/vue';

import { commands, type DeletedCloudGameView } from '../api/commands';
import { useCloudLibrary } from '../composables/useCloudLibrary';
import { $t } from '../i18n';
import { KButton, KTag } from '../ui/kit';
import { notifyError, notifySuccess } from '../composables/useActivityCenter';

const emit = defineEmits<{
  updated: [];
}>();

const { deletedGameCount } = useCloudLibrary();
const games = ref<DeletedCloudGameView[]>([]);
const loading = ref(false);
const expanded = ref(false);
let generation = 0;

function close() {
  generation++;
  expanded.value = false;
  games.value = [];
  loading.value = false;
}

watch(deletedGameCount, close, { flush: 'sync' });

async function inspect() {
  if (expanded.value) return close();
  const current = ++generation;
  loading.value = true;
  try {
    const result = await commands.getDeletedCloudGames();
    if (current !== generation) return;
    if (result.status === 'error') {
      notifyError($t('sync_settings.archives.load_failed'), result.error);
      return;
    }
    games.value = result.data;
    expanded.value = true;
  } finally {
    if (current === generation) loading.value = false;
  }
}

const retrying = ref('');

async function retry(game: DeletedCloudGameView) {
  retrying.value = game.game_id;
  try {
    const result = await commands.permanentlyDeleteCloudGame(game.game_id, true);
    if (result.status === 'error') {
      notifyError($t('sync_settings.archives.games.delete_incomplete'), result.error);
    } else {
      notifySuccess(
        $t('sync_settings.archives.games.delete_success', {
          snapshots: result.data.removed_snapshots,
        })
      );
    }
    close();
    emit('updated');
  } finally {
    retrying.value = '';
  }
}
</script>

<template>
  <section v-if="deletedGameCount" class="flex flex-col items-stretch gap-2">
    <KButton
      variant="ghost"
      size="sm"
      class="self-start"
      :loading="loading"
      :aria-expanded="expanded"
      :disabled="!!retrying"
      @click="inspect"
    >
      <template #icon><ChevronDown :size="14" :class="{ '-rotate-90': !expanded }" /></template>
      {{ $t('sync_settings.archives.games.deleted_title') }} ({{ deletedGameCount }})
    </KButton>
    <div
      v-for="game in games"
      :key="game.game_id"
      class="flex items-center justify-between gap-3 border-t border-border pt-2"
    >
      <div class="flex min-w-0 flex-col">
        <strong class="truncate text-sm text-text">{{ game.name }}</strong>
        <small v-if="game.recovered_folder" class="break-all text-warning">{{
          $t('sync_settings.archives.games.recovered', { path: game.recovered_folder })
        }}</small>
        <small class="truncate font-mono text-[11px] text-text-dim">{{ game.game_id }}</small>
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        <KTag :tone="game.deletion_incomplete ? 'warning' : 'neutral'">
          {{
            game.deletion_incomplete
              ? $t('sync_settings.archives.games.incomplete')
              : $t('sync_settings.archives.games.removed')
          }}
        </KTag>
        <KButton
          v-if="game.deletion_incomplete"
          variant="ghost"
          size="sm"
          class="text-warning"
          :loading="retrying === game.game_id"
          @click="retry(game)"
        >
          <template #icon><RefreshCw :size="13" aria-hidden="true" /></template>
          {{ $t('sync_settings.archives.games.retry') }}
        </KButton>
      </div>
    </div>
  </section>
</template>
