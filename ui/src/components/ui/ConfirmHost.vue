<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { pendingConfirm } from '@/lib/confirm';
import AppIcon from './AppIcon.vue';

const yes = ref<HTMLButtonElement>();
watch(pendingConfirm, async c => { if (c) { await nextTick(); yes.value?.focus(); } });

function onKey(e: KeyboardEvent) {
  const c = pendingConfirm.value;
  if (!c) return;
  if (e.key === 'Escape') { e.stopImmediatePropagation(); c.resolve(false); }
  else if (e.key === 'Enter') { e.preventDefault(); c.resolve(true); }
}
// captura: a confirmacao fica por cima de qualquer modal aberto
onMounted(() => document.addEventListener('keydown', onKey, true));
onBeforeUnmount(() => document.removeEventListener('keydown', onKey, true));
</script>

<template>
  <Teleport to="body">
    <div v-if="pendingConfirm" class="overlay" style="z-index: 60" @mousedown.self="pendingConfirm.resolve(false)">
      <div class="modal narrow" role="alertdialog">
        <div class="confirm-body">
          <div class="ico" :class="{ neutral: !pendingConfirm.danger }"><AppIcon :name="pendingConfirm.danger ? 'alert' : 'retry'" cls="lg" /></div>
          <div><h2>{{ pendingConfirm.title }}</h2><p>{{ pendingConfirm.message }}</p></div>
        </div>
        <div class="mf" style="background: none; border: 0; padding-top: 16px">
          <button type="button" class="btn" @click="pendingConfirm.resolve(false)">Cancelar</button>
          <button ref="yes" type="button" class="btn" :class="pendingConfirm.danger ? 'danger solid' : 'primary'" @click="pendingConfirm.resolve(true)">{{ pendingConfirm.confirm }}</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
