<script setup lang="ts">
// Modal de formulario. O pai monta com v-if e desmonta no @close.
//   <ModalDialog title="Novo projeto" :save="save" @close="emit('close')"> ...campos... </ModalDialog>
// `save` devolve: nada/true -> fecha; string -> mostra o erro no modal; lanca Error -> mostra a mensagem;
// FieldIssue | FieldIssue[] (lib/fieldIssues) -> marca os campos `[data-field]` e foca o primeiro.
// ApiError com `field` tambem marca o campo.
// Esc fecha, Ctrl+Enter salva (so o modal do topo). Slot "left" substitui a dica do rodape.
// Abas: `:tabs` + `v-model:tab`; o pai envolve cada aba num elemento com `data-tab-pane="<chave>"` e v-show.
// Campo invalido numa aba escondida troca para ela; aba com erro ganha um ponto vermelho.
// Slot "icon" e prop `subtitle` completam o cabecalho; `hide-submit` esconde o Salvar (ex.: etapa de escolha).
import { nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import { ApiError } from '@/api/client';
import { modalStack } from '@/lib/modalStack';
import { issuesOf, type FieldIssue } from '@/lib/fieldIssues';
import AppIcon from './AppIcon.vue';

const props = withDefaults(
  defineProps<{
    title: string;
    save: () => unknown | Promise<unknown>;
    submit?: string;
    wide?: boolean;
    narrow?: boolean;
    subtitle?: string;
    tabs?: { key: string; label: string; count?: number | null }[];
    tab?: string;
    hideSubmit?: boolean;
  }>(),
  { submit: 'Salvar' },
);
const emit = defineEmits<{ close: []; 'update:tab': [key: string] }>();
const errTabs = ref(new Set<string>());

const form = ref<HTMLFormElement>();
const error = ref('');
const busy = ref(false);
let downOnOverlay = false;

// pilha de modais abertos: Esc e Ctrl+Enter valem so para o de cima
const id = Symbol();
const stack = modalStack;
const isTop = () => stack[stack.length - 1] === id;

// ---------- erros por campo ----------
const fieldSel = (f: string) => `[data-field="${CSS.escape(f)}"]`;

function clearFieldErrors() {
  form.value?.querySelectorAll<HTMLElement>('[data-error]').forEach(el => el.removeAttribute('data-error'));
  refreshErrTabs();
}

const paneOf = (el: Element | null | undefined) => el?.closest<HTMLElement>('[data-tab-pane]')?.dataset.tabPane;

/** Abas que tem campo com erro (ponto vermelho na aba). */
function refreshErrTabs() {
  const keys = new Set<string>();
  form.value?.querySelectorAll('[data-error]').forEach(el => {
    const k = paneOf(el);
    if (k) keys.add(k);
  });
  errTabs.value = keys;
}

/** Marca os campos; os que nao existem na tela viram erro geral. Foca o primeiro. */
function showIssues(list: FieldIssue[]) {
  const missing: string[] = [];
  let first: HTMLElement | null = null;
  for (const it of list) {
    const el = form.value?.querySelector<HTMLElement>(fieldSel(it.field));
    if (!el) { missing.push(it.message); continue; }
    el.setAttribute('data-error', it.message);
    // campo dentro de <details> fechado (ex.: "Mais opcoes"): abre para o erro aparecer
    for (let d = el.closest('details'); d; d = d.parentElement?.closest('details') ?? null) d.open = true;
    first ??= el;
  }
  error.value = missing.length ? missing.join(' ') : list.length > 1 ? 'Corrija os campos destacados.' : '';
  refreshErrTabs();
  if (!first) return;
  const target = first;
  // campo numa aba escondida: troca para a aba dele antes de focar
  const pane = paneOf(target);
  if (pane && props.tabs?.length && pane !== props.tab) emit('update:tab', pane);
  nextTick(() => {
    target.scrollIntoView({ block: 'center', behavior: 'smooth' });
    target.querySelector<HTMLElement>('input:not([type=hidden]):not([disabled]), textarea, select, button')?.focus({ preventScroll: true });
  });
}

// botao que muda a estrutura (ex.: remover linha de uma lista com :key de indice) apaga todos os
// erros de campo: o Vue reaproveita os elementos e o erro iria parar na linha de baixo
function onClick(e: MouseEvent) {
  if ((e.target as HTMLElement | null)?.closest('[data-clears-errors]')) {
    clearFieldErrors();
    if (error.value === 'Corrija os campos destacados.') error.value = '';
  }
}

// editar o campo apaga o erro dele
function onEdit(e: Event) {
  const el = (e.target as HTMLElement | null)?.closest<HTMLElement>('[data-error]');
  if (el) {
    el.removeAttribute('data-error');
    refreshErrTabs();
  }
  if (!form.value?.querySelector('[data-error]') && error.value === 'Corrija os campos destacados.') error.value = '';
}

async function onSubmit() {
  if (busy.value) return;
  error.value = '';
  clearFieldErrors();
  busy.value = true;
  try {
    const r = await props.save();
    const list = issuesOf(r);
    if (list.length) showIssues(list);
    else if (typeof r === 'string') error.value = r;
    else if (r !== false) emit('close');
  } catch (e) {
    if (e instanceof ApiError && e.field) showIssues([{ field: e.field, message: e.message }]);
    else if (!(e instanceof ApiError && e.shown)) error.value = e instanceof Error ? e.message : String(e);
  } finally {
    busy.value = false;
  }
}

// fecha ao clicar fora (so se o clique comecou fora: arrastar selecao de dentro para fora nao fecha)
function onDown(e: MouseEvent) { downOnOverlay = e.target === e.currentTarget; }
function onUp(e: MouseEvent) { if (e.target === e.currentTarget && downOnOverlay) emit('close'); }

function onKey(e: KeyboardEvent) {
  if (!isTop()) return;
  if (e.key === 'Escape') emit('close');
  else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    form.value?.requestSubmit();
  }
}

onMounted(() => {
  stack.push(id);
  document.addEventListener('keydown', onKey);
  const first = form.value?.querySelector<HTMLElement>('input[type=text]:not([disabled]), textarea');
  first?.focus();
});
onBeforeUnmount(() => {
  const i = stack.indexOf(id);
  if (i >= 0) stack.splice(i, 1);
  document.removeEventListener('keydown', onKey);
});

defineExpose({ setError: (m: string) => (error.value = m), showIssues });
</script>

<template>
  <Teleport to="body">
    <div class="overlay" @mousedown="onDown" @mouseup="onUp">
      <form ref="form" class="modal" :class="{ wide, narrow }" novalidate @submit.prevent="onSubmit" @input="onEdit" @change="onEdit" @click.capture="onClick">
        <div class="mh">
          <slot name="icon" />
          <div class="mh-t"><h2>{{ title }}</h2><div v-if="subtitle" class="mh-sub">{{ subtitle }}</div></div>
          <slot name="head-right" />
          <button type="button" class="btn icon sm ghost" title="Fechar (Esc)" @click="emit('close')"><AppIcon name="x" /></button>
        </div>
        <nav v-if="tabs?.length" class="mtabs" role="tablist">
          <button
            v-for="t in tabs" :key="t.key" type="button" role="tab" class="mtab" :class="{ active: t.key === tab }"
            :aria-selected="t.key === tab" @click="emit('update:tab', t.key)"
          >
            {{ t.label }}<span v-if="t.count" class="count">{{ t.count }}</span><i v-if="errTabs.has(t.key)" class="mtab-err" title="Tem campo com erro" />
          </button>
        </nav>
        <div class="mb" :class="{ tabbed: tabs?.length }">
          <slot />
          <div class="err-msg">{{ error }}</div>
        </div>
        <div class="mf">
          <slot name="left"><span class="kbd-hint"><kbd>Ctrl</kbd> + <kbd>Enter</kbd> salva</span></slot>
          <span style="flex: 1" />
          <button type="button" class="btn" @click="emit('close')">{{ hideSubmit ? 'Fechar' : 'Cancelar' }}</button>
          <button v-if="!hideSubmit" type="submit" class="btn primary" :disabled="busy">{{ submit }}</button>
        </div>
      </form>
    </div>
  </Teleport>
</template>
