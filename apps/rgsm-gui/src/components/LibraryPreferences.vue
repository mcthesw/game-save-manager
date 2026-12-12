<script setup lang="ts">
import { useCloudLibrary } from '../composables/useCloudLibrary';
import {
  commands,
  type PreferenceReview,
  type PreferenceChoice,
  type Arrangement,
  type FavoriteTreeNode,
} from '../api/commands';
import { KSwitch, KButton, KAlert, KTag } from '../ui/kit';
import { $t } from '../i18n';

const { config, refreshLibraryConfig } = useConfig();
const { lastCheckedAt } = useCloudLibrary();
const feedback = useFeedback();
const review = ref<PreferenceReview>();
const busy = ref(false);
const groups = ['arrangement', 'backup'] as const;
const t = (key: string) => $t('library_preferences.' + key);
let seq = 0;
async function load() {
  const generation = ++seq;
  const result = await commands.libraryPreferences();
  if (generation !== seq) return;
  if (result.status === 'ok') review.value = result.data;
  else notifyError(t('error'), result.error);
}
watch(lastCheckedAt, load, { immediate: true });
async function choose(backup: boolean, choice: PreferenceChoice) {
  const current = review.value;
  if (!current || busy.value) return;
  if (choice === 'inherit' && current[backup ? 'backup_override' : 'arrangement_override']) {
    try {
      await feedback.confirm(t('confirm'), t('title'), {
        confirmButtonText: t('inherit'),
        cancelButtonText: $t('common.cancel'),
      });
    } catch {
      return;
    }
  }
  busy.value = true;
  try {
    const result = await commands.libraryPreferences({
      revision: current.revision,
      backup,
      choice,
    });
    if (result.status === 'error') {
      notifyError(t('error'), result.error);
      await load();
      return;
    }
    seq++;
    review.value = result.data;
    await refreshLibraryConfig(() => true);
  } finally {
    busy.value = false;
  }
}
const gameName = (id: string) =>
  config.value.games.find((game) => game.storage_key === id)?.name ?? id;
function favorites(nodes: FavoriteTreeNode[]): string {
  return nodes
    .map((node) =>
      node.is_leaf
        ? node.game_id
          ? gameName(node.game_id)
          : node.label
        : node.label + ' (' + favorites(node.children ?? []) + ')'
    )
    .join(', ');
}
function display(arrangement: Arrangement) {
  return [
    t('favorites') + ' · ' + (favorites(arrangement.favorites) || t('empty')),
    t('order') + ' · ' + arrangement.order.map(gameName).join(', '),
  ].join('\n');
}
function value(field: string, item: unknown) {
  if (field === 'compression_preset')
    return $t('settings.compression_' + String(item).toLowerCase());
  return typeof item === 'boolean' ? t(item ? 'on' : 'off') : String(item);
}
</script>
<template>
  <section v-if="review" class="min-w-0">
    <h3 class="flex items-center gap-2 text-sm font-medium">
      {{ t('title') }}<KTag v-if="review.pending">{{ t('pending') }}</KTag>
    </h3>
    <p class="mb-2 mt-1 text-xs text-text-dim">{{ t('hint') }}</p>
    <div v-for="key in groups" :key="key" class="border-t border-border py-2">
      <div class="flex items-center justify-between gap-3">
        <span class="text-sm">{{ t(key) }}</span>
        <label class="flex items-center gap-2 text-xs text-text-dim"
          >{{ t('override') }}
          <KSwitch
            :aria-label="t(key) + ' · ' + t('override')"
            :disabled="busy || !review.shared"
            :model-value="review[key === 'backup' ? 'backup_override' : 'arrangement_override']"
            @update:model-value="choose(key === 'backup', $event ? 'override' : 'inherit')"
          />
        </label>
      </div>
      <div
        v-if="
          review.shared && review[key === 'backup' ? 'backup_conflict' : 'arrangement_conflict']
        "
        class="mt-2 flex flex-col gap-2 text-sm"
      >
        <KAlert tone="warning">{{ t('conflict') }}</KAlert>
        <div v-if="key === 'backup'" class="grid grid-cols-[minmax(0,2fr)_1fr_1fr] gap-2 text-xs">
          <span /><strong>{{ t('local') }}</strong
          ><strong>{{ t('shared') }}</strong>
          <template v-for="(local, field) in review.local.backup" :key="field">
            <template v-if="local !== review.shared.backup[field]">
              <span>{{ $t('settings.' + field) }}</span
              ><span>{{ value(field, local) }}</span
              ><span>{{ value(field, review.shared.backup[field]) }}</span>
            </template>
          </template>
        </div>
        <div v-else class="max-h-52 overflow-auto break-all text-xs">
          <p
            v-for="side in ['local', 'shared'] as const"
            :key="side"
            class="mb-2 whitespace-pre-line"
          >
            <strong>{{ t(side) }}</strong
            ><br />{{ display(review[side]!.arrangement) }}
          </p>
          <p v-if="review.suggested" class="whitespace-pre-line">
            <strong>{{ t('suggested') }}</strong
            ><br />{{ display(review.suggested) }}
          </p>
        </div>
        <div class="flex flex-wrap gap-2">
          <KButton
            v-if="key === 'arrangement' && review.suggested"
            size="sm"
            variant="primary"
            :disabled="busy"
            @click="choose(false, 'merge')"
            >{{ t('merge') }}</KButton
          >
          <KButton
            v-for="choice in ['inherit', 'publish', 'override'] as const"
            :key="choice"
            size="sm"
            :disabled="busy"
            @click="choose(key === 'backup', choice)"
            >{{ t(choice === 'override' ? 'private' : choice) }}</KButton
          >
        </div>
      </div>
    </div>
  </section>
</template>
