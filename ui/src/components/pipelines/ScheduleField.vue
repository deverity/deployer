<script setup lang="ts">
// Editor de agendamento para quem não conhece cron: escolhe a frequência, o horário e os dias, vê a
// frase em português e as próximas execuções no horário do servidor (e no seu, se o fuso for outro).
// O modo Avançado aceita a expressão cron de 5 campos. v-model = expressão ('' = sem agendamento);
// v-model:error = mensagem que impede salvar.
import { computed, reactive, ref, watch } from 'vue';
import { api, ApiError } from '@/api/client';
import AppIcon from '@/components/ui/AppIcon.vue';
import {
  FREQ_OPTIONS, HOUR_STEPS, MINUTE_STEPS, WEEK, WEEKEND, WORKDAYS,
  describe, formError, formatLocalTime, formatServerTime, fromCron, offsetLabel, serverOffset, toCron,
  type Freq,
} from '@/lib/cron';

const model = defineModel<string>({ required: true });
const error = defineModel<string>('error', { default: '' });

const form = reactive(fromCron(model.value));

const freq = computed({
  get: () => form.freq,
  set: (next: Freq) => {
    const current = model.value.trim();
    if (next === 'custom') {
      form.expr = current || '0 3 * * *';
    } else if (form.freq === 'custom') {
      // Volta do Avançado: aproveita a expressão se ela cabe no modo escolhido.
      const parsed = fromCron(current);
      if (parsed.freq === next) Object.assign(form, parsed);
    }
    form.freq = next;
  },
});

// Só escreve no v-model quando a pessoa mexe: abrir a tela não reescreve a expressão salva.
watch(form, () => { model.value = toCron(form); }, { deep: true });

const withCurrent = (list: number[], value: number) => [...new Set([...list, value])].sort((a, b) => a - b);
const minuteOptions = computed(() => withCurrent(MINUTE_STEPS, form.minutes));
const hourOptions = computed(() => withCurrent(HOUR_STEPS, form.hours));
const minuteOfHourOptions = computed(() => withCurrent(Array.from({ length: 12 }, (_, i) => i * 5), form.minute));
const monthDays = Array.from({ length: 31 }, (_, i) => i + 1);
const pad = (n: number) => String(n).padStart(2, '0');

function toggleDay(d: number) {
  form.days = form.days.includes(d) ? form.days.filter(x => x !== d) : [...form.days, d].sort((a, b) => a - b);
}
const sameDays = (days: number[]) => form.days.length === days.length && days.every(d => form.days.includes(d));

const localError = computed(() => formError(form));
const serverError = ref('');
const next = ref<string[]>([]);
watch([localError, serverError], ([local, server]) => { error.value = local || server; }, { immediate: true });

const expr = computed(() => model.value.trim());
watch(expr, (value, _, onCleanup) => {
  serverError.value = '';
  next.value = [];
  if (!value || localError.value) return;
  let stale = false;
  const timer = setTimeout(async () => {
    try {
      const r = await api<{ next: string[] }>('GET', `/api/pipelines/schedule/preview?expr=${encodeURIComponent(value)}`);
      if (!stale) next.value = r.next;
    } catch (e) {
      if (!stale && e instanceof ApiError && e.status === 400) serverError.value = e.message;
    }
  }, 300);
  onCleanup(() => {
    stale = true;
    clearTimeout(timer);
  });
}, { immediate: true });

const sentence = computed(() => describe(expr.value) ?? 'Expressão personalizada');
const serverTz = computed(() => {
  const offset = next.value.length ? serverOffset(next.value[0]) : null;
  return offset === null ? '' : offsetLabel(offset);
});
// Fuso de quem está na tela é outro: mostra também no horário local.
const localTz = computed(() => {
  if (!next.value.length) return '';
  const offset = serverOffset(next.value[0]);
  const mine = -new Date(next.value[0]).getTimezoneOffset();
  return offset === null || offset === mine ? '' : offsetLabel(mine);
});
const monthWarning = computed(() => form.freq === 'monthly' && form.monthDay > 28
  ? `Meses sem o dia ${form.monthDay} ficam sem execução.` : '');
</script>

<template>
  <div class="sched">
    <div class="sched-row">
      <select v-model="freq" aria-label="Repetir" class="sched-freq">
        <option v-for="[value, label] in FREQ_OPTIONS" :key="value" :value="value">{{ label }}</option>
      </select>

      <template v-if="form.freq === 'minutes'">
        <span class="sched-txt">a cada</span>
        <select v-model.number="form.minutes" aria-label="Intervalo em minutos" class="sched-num">
          <option v-for="n in minuteOptions" :key="n" :value="n">{{ n === 1 ? '1 minuto' : `${n} minutos` }}</option>
        </select>
      </template>

      <template v-else-if="form.freq === 'hours'">
        <span class="sched-txt">a cada</span>
        <select v-model.number="form.hours" aria-label="Intervalo em horas" class="sched-num">
          <option v-for="n in hourOptions" :key="n" :value="n">{{ n === 1 ? '1 hora' : `${n} horas` }}</option>
        </select>
        <span class="sched-txt">no minuto</span>
        <select v-model.number="form.minute" aria-label="Minuto da hora" class="sched-min">
          <option v-for="n in minuteOfHourOptions" :key="n" :value="n">:{{ pad(n) }}</option>
        </select>
      </template>

      <template v-else-if="form.freq === 'daily' || form.freq === 'weekly' || form.freq === 'monthly'">
        <template v-if="form.freq === 'monthly'">
          <span class="sched-txt">no dia</span>
          <select v-model.number="form.monthDay" aria-label="Dia do mês" class="sched-min">
            <option v-for="d in monthDays" :key="d" :value="d">{{ d }}</option>
          </select>
        </template>
        <span class="sched-txt">às</span>
        <input v-model="form.time" type="time" aria-label="Horário" class="sched-time" required />
      </template>
    </div>

    <div v-if="form.freq === 'weekly'" class="sched-days">
      <div class="sched-week" role="group" aria-label="Dias da semana">
        <button
          v-for="day in WEEK" :key="day.d" type="button" :class="{ sel: form.days.includes(day.d) }"
          :aria-pressed="form.days.includes(day.d)" @click="toggleDay(day.d)"
        >{{ day.short }}</button>
      </div>
      <button type="button" class="btn sm ghost" :disabled="sameDays(WORKDAYS)" @click="form.days = [...WORKDAYS]">Dias úteis</button>
      <button type="button" class="btn sm ghost" :disabled="sameDays(WEEKEND)" @click="form.days = [...WEEKEND]">Fim de semana</button>
    </div>

    <template v-if="form.freq === 'custom'">
      <input v-model="form.expr" type="text" aria-label="Expressão cron" placeholder="0 3 * * 1-5" class="sched-cron" />
      <div class="hint">
        Cinco campos separados por espaço: minuto, hora, dia do mês, mês e dia da semana (0 = domingo).
        Ex.: <code>*/15 8-18 * * 1-5</code> roda a cada 15 minutos, das 08:00 às 18:45, de segunda a sexta.
      </div>
    </template>

    <div v-if="expr && !error" class="sched-sum" role="status">
      <AppIcon name="clock" />
      <div>
        <div><b>{{ sentence }}</b><span class="sched-tz"> · horário do servidor{{ serverTz ? ` (${serverTz})` : '' }}</span></div>
        <div v-if="next.length" class="sched-next">Próximas: {{ next.map(formatServerTime).join(' · ') }}</div>
        <div v-if="localTz" class="sched-next">No seu horário ({{ localTz }}): {{ next.map(formatLocalTime).join(' · ') }}</div>
        <div v-if="form.freq !== 'custom'" class="sched-next">Em cron: <code>{{ expr }}</code></div>
      </div>
    </div>
    <div v-if="monthWarning" class="hint" style="color: var(--warn)">{{ monthWarning }}</div>
    <div v-if="error" class="hint live-err" style="color: var(--err)" role="status">{{ error }}</div>
  </div>
</template>

<style scoped>
.sched { display: flex; flex-direction: column; gap: 10px; }
.sched-row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.sched-row select, .sched-row input { width: auto; }
.sched-freq { min-width: 200px; }
.sched-num { min-width: 120px; }
.sched-min { min-width: 72px; }
.sched-time { width: 120px; }
.sched-txt { font-size: 13.5px; color: var(--text-2); }
.sched-days { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.sched-week { display: inline-flex; gap: 4px; }
.sched-week button {
  min-width: 42px; height: 32px; padding: 0 8px; border-radius: 8px; border: 1px solid var(--border);
  background: var(--panel); color: var(--text-2); font: inherit; font-size: 12.5px; font-weight: 550; cursor: pointer;
}
.sched-week button.sel { background: var(--accent-soft); border-color: var(--accent); color: var(--accent-text); }
.sched-week button:focus-visible { outline: none; box-shadow: var(--ring); }
.sched-cron { font-family: var(--mono); }
.sched-sum {
  display: flex; gap: 10px; align-items: flex-start; padding: 10px 12px; border-radius: 8px;
  background: var(--panel-2); border: 1px solid var(--border); font-size: 13px; color: var(--text);
}
.sched-sum > :deep(.i) { flex: none; width: 16px; height: 16px; margin-top: 1px; color: var(--accent); }
.sched-tz { color: var(--muted); font-weight: 400; }
.sched-next { margin-top: 4px; font-size: 12px; color: var(--muted); line-height: 1.45; }
.sched-next code { background: var(--hover); padding: 0 4px; border-radius: 4px; font-size: 11.5px; }
</style>
