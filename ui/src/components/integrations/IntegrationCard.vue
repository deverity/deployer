<script setup lang="ts">
import { ref } from 'vue';
import { tryApi } from '@/api/client';
import type { Integration, TestResult } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';
import KindBadge from './KindBadge.vue';
import { KINDS, summary } from './kinds';

const props = defineProps<{ item: Integration }>();
const emit = defineEmits<{ edit: []; remove: [] }>();

const testing = ref(false);
const result = ref<TestResult | null>(null);

async function test() {
  testing.value = true;
  result.value = null;
  const r = await tryApi<TestResult>('POST', `/api/integrations/${props.item.id}/test`);
  testing.value = false;
  result.value = r ?? { ok: false, message: 'Não foi possível executar o teste.', host_key: null };
}
</script>

<template>
  <div class="icard">
    <div class="row">
      <KindBadge :kind="item.kind" />
      <div class="info">
        <b>{{ item.name }}</b>
        <span class="muted"><span>{{ KINDS[item.kind].label }}</span> · <code>{{ summary(item) }}</code></span>
      </div>
      <div class="acts">
        <button type="button" class="btn sm" :disabled="testing" @click="test"><AppIcon name="pulse" />{{ testing ? 'Testando…' : 'Testar' }}</button>
        <button type="button" class="btn icon sm ghost" title="Editar" @click="emit('edit')"><AppIcon name="pencil" /></button>
        <button type="button" class="btn icon sm ghost danger" title="Excluir" @click="emit('remove')"><AppIcon name="trash" /></button>
      </div>
    </div>
    <div v-if="result" class="res" :class="result.ok ? 'ok' : 'bad'">
      <AppIcon :name="result.ok ? 'check' : 'alert'" /><span>{{ result.message }}</span>
    </div>
  </div>
</template>

<style scoped>
.icard { padding: 12px 14px; border-bottom: 1px solid var(--border-2); }
.icard:last-child { border-bottom: 0; }
.row { display: flex; align-items: center; gap: 12px; }
.info { display: flex; flex-direction: column; min-width: 0; flex: 1; }
.info span { font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.acts { display: flex; align-items: center; gap: 4px; }
.res { margin: 10px 0 0 46px; padding: 7px 10px; border-radius: 8px; font-size: 12.5px; display: flex; gap: 8px; align-items: flex-start; word-break: break-word; }
.res .i { width: 15px; height: 15px; flex-shrink: 0; margin-top: 1px; }
.res.ok { background: var(--ok-soft); color: var(--ok); }
.res.bad { background: var(--err-soft); color: var(--err); }
</style>
