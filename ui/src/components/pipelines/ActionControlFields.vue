<script setup lang="ts">
import { computed } from 'vue';
import type { Action, ActionGroup, Condition, ConditionKind } from '@/api/types';
import { issue, type FieldIssue, type Validation } from '@/lib/fieldIssues';
import AppIcon from '@/components/ui/AppIcon.vue';
import SegControl from '@/components/ui/SegControl.vue';

// Condicoes e opcoes da acao, cada uma na sua aba do ActionModal (`tab` diz qual aparece).
const props = defineProps<{ action: Action; /** grupo da acao; so 'on_failure' mostra o aviso da primeira falha */ group?: ActionGroup; tab: string; actionNames?: string[] }>();
const enabled = computed({
  get: () => !props.action.disabled,
  set: value => { props.action.disabled = !value; },
});
const onlyFirst = computed({
  get: () => !!props.action.only_first_failure,
  set: value => { props.action.only_first_failure = value; },
});
const mode = computed<string>({
  get: () => props.action.condition_mode ?? 'all',
  set: value => { props.action.condition_mode = value === 'any' ? 'any' : 'all'; },
});
const suggestedNames = computed(() => [...new Set(props.actionNames ?? [])]);
const usesClock = computed(() => props.action.conditions.some(c => c.kind === 'weekday' || c.kind === 'hour_range'));

const kinds: [ConditionKind, string][] = [
  ['changed_files', 'Arquivos alterados'],
  ['var_is', 'Variável igual a'],
  ['var_is_not', 'Variável diferente de'],
  ['var_contains', 'Variável contém'],
  ['triggered_by', 'Disparado por'],
  ['weekday', 'Dia da semana'],
  ['hour_range', 'Faixa de hora'],
  ['action_status', 'Resultado de outra ação'],
];

const conditionDefaults: Partial<Record<ConditionKind, Omit<Condition, 'kind'>>> = {
  weekday: { key: '', value: '1,2,3,4,5' },
  hour_range: { key: '08:00', value: '18:00' },
  action_status: { key: '', value: 'success' },
};
const results: [string, string][] = [
  ['success', 'Terminou com sucesso'],
  ['failed', 'Falhou'],
  ['skipped', 'Foi pulada'],
  ['suppressed', 'Falhou com erro ignorado'],
];
const days: [string, string][] = [
  ['Dom', 'domingo'], ['Seg', 'segunda-feira'], ['Ter', 'terça-feira'],
  ['Qua', 'quarta-feira'], ['Qui', 'quinta-feira'], ['Sex', 'sexta-feira'], ['Sáb', 'sábado'],
];

function setKind(condition: Condition, kind: ConditionKind) {
  const next = conditionDefaults[kind];
  if (next || conditionDefaults[condition.kind]) {
    Object.assign(condition, next ?? { key: '', value: '' });
  }
  condition.kind = kind;
}

function dayItems(value: string): string[] {
  return value.split(/[,\p{White_Space}]+/u).filter(Boolean);
}

function setDay(condition: Condition, day: number, checked: boolean) {
  const selected = new Set(dayItems(condition.value).filter(item => /^[0-6]$/.test(item)));
  if (checked) selected.add(String(day));
  else selected.delete(String(day));
  condition.value = [...selected].sort().join(',');
}

function minutes(value: string): number | null {
  const match = /^(\d{1,2}):(\d{2})$/.exec(value.trim());
  if (!match) return null;
  const hour = Number(match[1]);
  const minute = Number(match[2]);
  return hour <= 23 && minute <= 59 ? hour * 60 + minute : null;
}

function displayTime(value: string): string {
  return minutes(value) === null ? '' : value.trim().padStart(5, '0');
}

function referenceWarning(key: string): string {
  if (props.actionNames === undefined) return '';
  const name = key.trim();
  const matches = props.actionNames.filter(other => other === name).length;
  if (matches === 0) return 'Nenhuma ação com este nome no pipeline: a condição não vai valer.';
  if (matches > 1) return 'Há mais de uma ação com este nome; vale a primeira na ordem dos passos.';
  return '';
}

function addCondition() {
  props.action.conditions.push({ kind: 'changed_files', key: '', value: '' });
}

function validate(): Validation {
  const issues: FieldIssue[] = [];
  const { retries, retry_interval_secs, conditions } = props.action;
  const retriable = props.action.kind !== 'early_exit';
  if (retriable && (!Number.isInteger(retries) || retries < 0 || retries > 10)) {
    issues.push(issue('retries', 'Informe um número inteiro de tentativas extras entre 0 e 10.'));
  }
  if (retriable && (!Number.isInteger(retry_interval_secs) || retry_interval_secs < 0 || retry_interval_secs > 3600)) {
    issues.push(issue('retry_interval_secs', 'Informe um intervalo inteiro entre 0 e 3600 segundos.'));
  }
  for (const [index, condition] of conditions.entries()) {
    const report = (field: 'key' | 'value', message: string) => {
      issues.push(issue(`conditions.${index}.${field}`, `${message} na condição ${index + 1}.`));
    };
    if (condition.kind === 'triggered_by') {
      if (!condition.value.trim()) report('value', 'Informe quem disparou a execução');
    } else if (condition.kind === 'weekday') {
      const items = dayItems(condition.value);
      if (!items.length) report('value', 'Escolha pelo menos um dia da semana');
      else if (items.some(item => !/^[0-6]$/.test(item))) report('value', 'Dia da semana inválido: use 0 (domingo) a 6 (sábado)');
    } else if (condition.kind === 'hour_range') {
      const start = minutes(condition.key);
      const end = minutes(condition.value);
      if (start === null) report('key', 'Informe a hora inicial no formato HH:MM');
      if (end === null) report('value', 'Informe a hora final no formato HH:MM');
      else if (start === end) report('value', 'A hora final precisa ser diferente da inicial');
    } else if (condition.kind === 'action_status') {
      if (!condition.key.trim()) report('key', 'Informe o nome da ação');
      if (!results.some(([value]) => value === condition.value)) report('value', 'Escolha o resultado esperado da ação');
    } else if (!condition.key.trim()) {
      const field = condition.kind === 'changed_files' ? 'os padrões de arquivos' : 'o nome da variável';
      report('key', `Informe ${field}`);
    }
  }
  return issues;
}

defineExpose({ validate });
</script>

<template>
  <div v-show="tab === 'conditions'" data-tab-pane="conditions" class="pane">
    <p v-if="mode === 'all'" class="hint">A ação só roda se <b>todas</b> as condições valerem.</p>
    <p v-else class="hint">A ação roda se <b>pelo menos uma</b> condição valer.</p>
    <p v-if="usesClock" class="hint">Dia da semana e faixa de hora usam o relógio do servidor.</p>
    <div v-if="action.conditions.length >= 2" class="fld" data-field="condition_mode">
      <span class="lbl">Rodar a ação quando</span>
      <SegControl v-model="mode" :options="[['all', 'Todas valerem'], ['any', 'Qualquer uma valer']]" />
    </div>
    <datalist id="cond-action-names">
      <option v-for="name in suggestedNames" :key="name" :value="name" />
    </datalist>
    <div v-if="!action.conditions.length" class="empty-box">
      <span>Sem condições: a ação sempre roda.</span>
      <button type="button" class="btn sm" @click="addCondition"><AppIcon name="plus" cls="sm" />Adicionar condição</button>
    </div>
    <div v-for="(condition, i) in action.conditions" :key="i" class="cond" :class="condition.kind">
      <span class="cond-n">{{ i + 1 }}</span>
      <div class="fld" :data-field="`conditions.${i}.kind`">
        <select :value="condition.kind" :aria-label="`Tipo da condição ${i + 1}`"
          @change="setKind(condition, ($event.target as HTMLSelectElement).value as ConditionKind)">
          <option v-for="[kind, label] in kinds" :key="kind" :value="kind">{{ label }}</option>
        </select>
      </div>
      <div v-if="condition.kind === 'weekday'" class="fld c-days" :data-field="`conditions.${i}.value`">
        <div class="days">
          <label v-for="[label, name], day in days" :key="day">
            <input type="checkbox" :aria-label="name" :checked="dayItems(condition.value).includes(String(day))"
              @change="setDay(condition, day, ($event.target as HTMLInputElement).checked)" />{{ label }}
          </label>
        </div>
      </div>
      <div v-if="condition.kind !== 'triggered_by' && condition.kind !== 'weekday'" class="fld c-key" :data-field="`conditions.${i}.key`">
        <input v-if="condition.kind === 'hour_range'" type="time" aria-label="Hora inicial" :value="displayTime(condition.key)"
          @input="condition.key = ($event.target as HTMLInputElement).value" />
        <input v-else-if="condition.kind === 'action_status'" v-model="condition.key" type="text" list="cond-action-names"
          aria-label="Nome da ação" placeholder="Nome da ação" />
        <input v-else v-model="condition.key" type="text" :aria-label="condition.kind === 'changed_files' ? 'Padrões de arquivos' : 'Nome da variável'" :placeholder="condition.kind === 'changed_files' ? 'Padrões: src/**, composer.lock' : 'Variável: AMBIENTE'" style="font-family: var(--mono)" />
      </div>
      <div v-if="condition.kind !== 'changed_files' && condition.kind !== 'weekday'" class="fld c-val" :data-field="`conditions.${i}.value`">
        <input v-if="condition.kind === 'hour_range'" type="time" aria-label="Hora final" :value="displayTime(condition.value)"
          @input="condition.value = ($event.target as HTMLInputElement).value" />
        <select v-else-if="condition.kind === 'action_status'" v-model="condition.value" aria-label="Resultado esperado">
          <option v-for="[value, label] in results" :key="value" :value="value">{{ label }}</option>
        </select>
        <input v-else v-model="condition.value" type="text" :aria-label="condition.kind === 'triggered_by' ? 'Usuários ou tipos de disparo' : 'Valor'" :placeholder="condition.kind === 'triggered_by' ? 'manual, push, retry ou nomes de usuário' : 'Valor (aceita ${VAR})'" />
      </div>
      <button type="button" class="btn icon sm ghost danger" :aria-label="`Remover condição ${i + 1}`" title="Remover condição" data-clears-errors @click="action.conditions.splice(i, 1)">
        <AppIcon name="trash" />
      </button>
      <div v-if="condition.kind === 'action_status' && referenceWarning(condition.key)" class="hint warn reference-warning">
        {{ referenceWarning(condition.key) }}
      </div>
    </div>
    <div v-if="action.conditions.length"><button type="button" class="btn sm" @click="addCondition"><AppIcon name="plus" cls="sm" />Adicionar condição</button></div>
  </div>

  <div v-show="tab === 'options'" data-tab-pane="options" class="pane">
    <div v-if="action.kind !== 'early_exit'" class="optbox">
      <span class="k">Tentar de novo</span>
      <div class="two">
        <div class="fld" data-field="retries">
          <label for="action-retries">Tentativas extras</label>
          <div class="unit"><input id="action-retries" v-model.number="action.retries" type="number" min="0" max="10" step="1" /><span>vezes</span></div>
        </div>
        <div class="fld" data-field="retry_interval_secs">
          <label for="action-retry-interval">Intervalo entre elas</label>
          <div class="unit"><input id="action-retry-interval" v-model.number="action.retry_interval_secs" type="number" min="0" max="3600" step="1" /><span>segundos</span></div>
        </div>
      </div>
    </div>
    <div v-if="group === 'on_failure'" class="optbox" data-field="only_first_failure">
      <span class="k">Aviso de falha</span>
      <label class="radio"><input v-model="onlyFirst" type="checkbox" />Avisar só na primeira falha<small>pula se o run anterior também falhou</small></label>
    </div>
    <div class="optbox" data-field="disabled">
      <span class="k">Situação</span>
      <label class="radio"><input v-model="enabled" type="checkbox" />Ação ligada<small>desligada continua no pipeline, mas é pulada</small></label>
    </div>
  </div>
</template>

<style scoped>
.pane { display: flex; flex-direction: column; gap: 12px; }
.hint { font-size: 12.5px; margin: 0; line-height: 1.45; }
.hint:not(.warn) { color: var(--muted); }
.cond { display: grid; grid-template-columns: 22px 190px minmax(0, 1fr) minmax(0, 1fr) 30px; gap: 8px; align-items: start; padding: 10px; border: 1px solid var(--border); border-radius: var(--r); background: var(--panel-2); }
.cond.changed_files .c-key, .cond.triggered_by .c-val, .cond.weekday .c-days { grid-column: span 2; }
.days { display: flex; flex-wrap: wrap; gap: 8px; }
.days label { display: inline-flex; align-items: center; gap: 4px; }
.reference-warning { grid-column: 2 / -1; }
.cond-n { height: 36px; display: grid; place-items: center; font-size: 12px; font-weight: 650; color: var(--muted); }
.cond > .btn { margin-top: 4px; }
.unit input { max-width: 140px; }
</style>
