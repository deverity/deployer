<script setup lang="ts">
// Campo de segredo. O v-model e o valor a ENVIAR a API:
//   SECRET_MASK = manter o guardado (so quando `stored`), '' = apagar/vazio, outro = novo valor.
import { ref } from 'vue';
import { SECRET_MASK } from '@/api/types';
import AppIcon from '@/components/ui/AppIcon.vue';

// inputId: id do campo, para o <label for> apontar para ele.
const props = defineProps<{ stored: boolean; multiline?: boolean; placeholder?: string; name?: string; inputId?: string }>();
const model = defineModel<string>({ required: true });

const text = ref(model.value === SECRET_MASK ? '' : model.value);
const show = ref(false);
const removed = ref(props.stored && model.value === '');

function onInput() {
  if (text.value !== '') { model.value = text.value; removed.value = false; }
  else model.value = props.stored && !removed.value ? SECRET_MASK : '';
}
function remove(event: MouseEvent) {
  removed.value = true;
  text.value = '';
  model.value = '';
  event.currentTarget?.dispatchEvent(new Event('change', { bubbles: true }));
}

function undo(event: MouseEvent) {
  removed.value = false;
  model.value = SECRET_MASK;
  event.currentTarget?.dispatchEvent(new Event('change', { bubbles: true }));
}

const keeping = () => props.stored && !removed.value && text.value === '';
const ph = () => (removed.value ? 'Será removido ao salvar' : keeping() ? 'Guardado — deixe vazio para manter' : props.placeholder || '');
</script>

<template>
  <div class="secret">
    <textarea v-if="multiline" :id="inputId" v-model="text" class="mono" rows="6" spellcheck="false" autocomplete="off" :name="name" :placeholder="ph()" @input="onInput" />
    <input v-else :id="inputId" v-model="text" :type="show ? 'text' : 'password'" autocomplete="new-password" :name="name" :placeholder="ph()" @input="onInput" />
    <button v-if="!multiline" type="button" class="btn icon ghost" :title="show ? 'Ocultar' : 'Mostrar'" @click="show = !show"><AppIcon :name="show ? 'lock' : 'key'" /></button>
    <template v-if="stored">
      <button v-if="!removed" type="button" class="btn sm danger" @click="remove">Remover</button>
      <button v-else type="button" class="btn sm" @click="undo">Desfazer</button>
    </template>
  </div>
</template>

<style scoped>
.secret { display: flex; gap: 6px; align-items: flex-start; }
.secret input, .secret textarea { flex: 1; min-width: 0; }
.secret .btn { flex-shrink: 0; }
.secret .btn.sm { margin-top: 2px; }
.secret textarea.mono { font-family: var(--mono); font-size: 12.5px; }
</style>
