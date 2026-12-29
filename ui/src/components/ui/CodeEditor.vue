<script setup lang="ts">
// Campo de codigo com cores: um <textarea> de verdade (texto transparente) e, por cima, o mesmo texto colorido.
// As duas camadas precisam da mesma fonte, margem e quebra de linha para as letras coincidirem.
// Atributos (placeholder, rows, aria-label, data-field...) vao para o textarea.
import { computed, ref, watch } from 'vue';
import { highlight, type CodeLang } from '@/lib/highlight';

defineOptions({ inheritAttrs: false });
const model = defineModel<string>({ required: true });
const props = defineProps<{
  lang: CodeLang;
  /** Tab insere 2 espacos em vez de ir para o proximo campo */
  indent?: boolean;
  /** sem a altura minima de editor (a altura vem de `rows`) */
  compact?: boolean;
}>();

const input = ref<HTMLTextAreaElement>();
const layer = ref<HTMLPreElement>();
// o \n final da altura a ultima linha vazia, como no textarea
const html = computed(() => highlight(model.value, props.lang) + '\n');

function syncScroll() {
  if (!input.value || !layer.value) return;
  layer.value.scrollTop = input.value.scrollTop;
  layer.value.scrollLeft = input.value.scrollLeft;
}
watch(html, syncScroll, { flush: 'post' });

/** Insere no cursor (ou no lugar da selecao) e deixa o cursor depois do texto. */
function insert(text: string) {
  const el = input.value;
  if (!el) return;
  el.focus();
  el.setRangeText(text, el.selectionStart, el.selectionEnd, 'end');
  // evento de verdade: atualiza o v-model e apaga o erro do campo no ModalDialog
  el.dispatchEvent(new Event('input', { bubbles: true }));
}
function onTab(ev: KeyboardEvent) {
  if (!props.indent || ev.shiftKey || ev.ctrlKey || ev.altKey || ev.metaKey) return;
  ev.preventDefault();
  insert('  ');
}
defineExpose({ insert });
</script>

<template>
  <div class="code-editor" :class="{ compact }">
    <!-- :value + @input (e nao v-model): o texto em composicao (acentos, IME) tambem precisa aparecer na camada -->
    <textarea
      ref="input" v-bind="$attrs" :value="model" spellcheck="false" autocapitalize="off" autocorrect="off"
      @input="model = ($event.target as HTMLTextAreaElement).value" @scroll="syncScroll" @keydown.tab="onTab"
    />
    <pre ref="layer" aria-hidden="true" v-html="html" />
  </div>
</template>

<style scoped>
.code-editor { position: relative; }
.code-editor > textarea, .code-editor > pre {
  box-sizing: border-box; margin: 0; padding: 10px 12px; border: 1px solid transparent; border-radius: 8px;
  font: 12.5px/1.5 var(--mono); font-variant-ligatures: none; letter-spacing: normal; text-align: left; tab-size: 2;
  white-space: pre-wrap; overflow-wrap: break-word; word-break: normal; scrollbar-gutter: stable;
}
.code-editor > textarea {
  display: block; width: 100%; min-height: 230px; overflow-y: auto; color-scheme: dark;
  background: var(--mk-bg); border-color: var(--mk-border); color: transparent; caret-color: var(--mk-text);
}
.code-editor.compact > textarea { min-height: 0; }
.code-editor > textarea:focus { border-color: var(--accent); }
.code-editor > textarea::placeholder { color: var(--mk-comment); }
.code-editor > textarea::selection { background: var(--mk-selection); color: transparent; }
.code-editor > pre { position: absolute; inset: 0; overflow: hidden; pointer-events: none; color: var(--mk-text); }
/* alto contraste do sistema troca as cores: mostra so o textarea */
@media (forced-colors: active) {
  .code-editor > textarea, .code-editor > textarea::selection { color: CanvasText; }
  .code-editor > pre { display: none; }
}
</style>
