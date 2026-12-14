// Agendamento em linguagem simples por cima do cron de 5 campos do servidor
// (minuto hora dia-do-mes mes dia-da-semana, na hora local do servidor).
// - ScheduleForm/fromCron/toCron: o editor visual (a cada X minutos, todo dia, dias da semana...).
// - describe: frase em portugues para qualquer cron comum; null quando nao da para dizer com seguranca.
// - formatServerTime/serverOffset: datas da previa no horario do servidor, com o fuso.

export type Freq = 'none' | 'minutes' | 'hours' | 'daily' | 'weekly' | 'monthly' | 'custom';

export interface ScheduleForm {
  freq: Freq;
  /** A cada X minutos (divisor de 60). */
  minutes: number;
  /** A cada X horas (divisor de 24). */
  hours: number;
  /** Minuto da hora em "A cada X horas". */
  minute: number;
  /** HH:MM de "Todo dia", "Em dias da semana" e "Todo mês". */
  time: string;
  /** Dias da semana, 0 = domingo ... 6 = sábado. */
  days: number[];
  /** Dia do mês (1-31). */
  monthDay: number;
  /** Expressão do modo Avançado. */
  expr: string;
}

export const FREQ_OPTIONS: [Freq, string][] = [
  ['none', 'Sem agendamento'],
  ['minutes', 'A cada X minutos'],
  ['hours', 'A cada X horas'],
  ['daily', 'Todo dia'],
  ['weekly', 'Em dias da semana'],
  ['monthly', 'Todo mês'],
  ['custom', 'Avançado (cron)'],
];

export const MINUTE_STEPS = [5, 10, 15, 20, 30];
export const HOUR_STEPS = [1, 2, 3, 4, 6, 8, 12];
/** Ordem da semana na tela (segunda primeiro), com o número do cron. */
export const WEEK = [
  { d: 1, short: 'Seg' }, { d: 2, short: 'Ter' }, { d: 3, short: 'Qua' }, { d: 4, short: 'Qui' },
  { d: 5, short: 'Sex' }, { d: 6, short: 'Sáb' }, { d: 0, short: 'Dom' },
];
export const WORKDAYS = [1, 2, 3, 4, 5];
export const WEEKEND = [0, 6];

const DAY = ['domingo', 'segunda', 'terça', 'quarta', 'quinta', 'sexta', 'sábado'];
const MONTH = ['janeiro', 'fevereiro', 'março', 'abril', 'maio', 'junho', 'julho', 'agosto', 'setembro', 'outubro', 'novembro', 'dezembro'];

const pad = (n: number) => String(n).padStart(2, '0');
const hhmm = (h: number, m: number) => `${pad(h)}:${pad(m)}`;

export function defaultForm(): ScheduleForm {
  return { freq: 'none', minutes: 15, hours: 1, minute: 0, time: '03:00', days: [...WORKDAYS], monthDay: 1, expr: '' };
}

/** "HH:MM" -> [hora, minuto] ou null. */
export function parseTime(t: string): [number, number] | null {
  const m = /^(\d{1,2}):(\d{2})$/.exec(t.trim());
  if (!m) return null;
  const h = Number(m[1]);
  const mi = Number(m[2]);
  return h <= 23 && mi <= 59 ? [h, mi] : null;
}

function int(v: string, min: number, max: number): number | null {
  if (!/^\d+$/.test(v)) return null;
  const n = Number(v);
  return n >= min && n <= max ? n : null;
}

/**
 * Valores de um campo cron com *, n, a-b, passos (/n) e listas (,). null para o que o editor não
 * entende (nomes como MON, L, W, #, ?) ou valor fora do intervalo.
 */
export function expand(field: string, min: number, max: number): number[] | null {
  const out = new Set<number>();
  for (const part of field.split(',')) {
    const m = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(part);
    if (!m) return null;
    let a: number;
    let b: number;
    if (m[1] === '*') {
      if (m[2] !== undefined) return null;
      a = min;
      b = max;
    } else {
      a = Number(m[1]);
      b = m[2] !== undefined ? Number(m[2]) : m[3] !== undefined ? max : a;
    }
    const step = m[3] !== undefined ? Number(m[3]) : 1;
    if (a < min || b > max || a > b || step < 1) return null;
    for (let v = a; v <= b; v += step) out.add(v);
  }
  return [...out].sort((x, y) => x - y);
}

/** Dias da semana do cron (7 também é domingo). */
function weekdays(field: string): number[] | null {
  const days = expand(field, 0, 7);
  return days ? [...new Set(days.map(d => d % 7))].sort((x, y) => x - y) : null;
}

/** Lista de dias -> campo cron compacto (1,2,3,4,5 -> 1-5). */
export function daysField(days: number[]): string {
  const s = [...new Set(days)].filter(d => d >= 0 && d <= 6).sort((x, y) => x - y);
  if (s.length === 7) return '*';
  const parts: string[] = [];
  for (let i = 0; i < s.length;) {
    let j = i;
    while (j + 1 < s.length && s[j + 1] === s[j] + 1) j++;
    parts.push(j - i >= 2 ? `${s[i]}-${s[j]}` : s.slice(i, j + 1).join(','));
    i = j + 1;
  }
  return parts.join(',');
}

export function toCron(f: ScheduleForm): string {
  const [h, m] = parseTime(f.time) ?? [3, 0];
  switch (f.freq) {
    case 'none': return '';
    case 'minutes': return f.minutes === 1 ? '* * * * *' : `*/${f.minutes} * * * *`;
    case 'hours': return `${f.minute} ${f.hours === 1 ? '*' : `*/${f.hours}`} * * *`;
    case 'daily': return `${m} ${h} * * *`;
    case 'weekly': return `${m} ${h} * * ${daysField(f.days)}`;
    case 'monthly': return `${m} ${h} ${f.monthDay} * *`;
    case 'custom': return f.expr.trim();
  }
}

/** Erro do editor visual antes de ir ao servidor ('' = ok). */
export function formError(f: ScheduleForm): string {
  if (['daily', 'weekly', 'monthly'].includes(f.freq) && !parseTime(f.time)) return 'Informe o horário.';
  if (f.freq === 'weekly' && !f.days.length) return 'Escolha pelo menos um dia da semana.';
  return '';
}

/** Cron -> editor visual. O que o editor não representa vira "Avançado" com a expressão intacta. */
export function fromCron(expr: string): ScheduleForm {
  const f = defaultForm();
  const e = expr.trim().replace(/\s+/g, ' ');
  if (!e) return f;
  f.expr = e;
  const custom: ScheduleForm = { ...f, freq: 'custom' };
  const p = e.split(' ');
  if (p.length !== 5) return custom;
  const [mi, h, dom, mon, dow] = p;
  if (mon !== '*') return custom;
  const everyDay = dom === '*' && dow === '*';
  const step = (v: string, max: number, whole: number) => {
    if (v === '*') return 1;
    const s = /^\*\/(\d+)$/.exec(v);
    const n = s ? int(s[1], 1, max) : null;
    return n !== null && whole % n === 0 ? n : null;
  };
  if (h === '*' && everyDay) {
    const n = step(mi, 59, 60);
    if (n !== null) return { ...f, freq: 'minutes', minutes: n };
  }
  const m = int(mi, 0, 59);
  if (m === null) return custom;
  if (everyDay) {
    const n = step(h, 23, 24);
    if (n !== null) return { ...f, freq: 'hours', hours: n, minute: m };
  }
  const hour = int(h, 0, 23);
  if (hour === null) return custom;
  const time = hhmm(hour, m);
  if (everyDay) return { ...f, freq: 'daily', time };
  if (dom === '*') {
    const days = weekdays(dow);
    if (!days?.length) return custom;
    return days.length === 7 ? { ...f, freq: 'daily', time } : { ...f, freq: 'weekly', time, days };
  }
  const day = dow === '*' ? int(dom, 1, 31) : null;
  return day !== null ? { ...f, freq: 'monthly', time, monthDay: day } : custom;
}

function joinPt(items: string[]): string {
  return items.length <= 1 ? items.join('') : `${items.slice(0, -1).join(', ')} e ${items[items.length - 1]}`;
}

/** Passo regular a partir de 0 que cobre o intervalo inteiro (ex.: 0,15,30,45 -> 15). */
function regularStep(values: number[], whole: number): number | null {
  if (values.length < 2 || values[0] !== 0) return null;
  const n = values[1] - values[0];
  if (whole % n !== 0 || values.length !== whole / n) return null;
  return values.every((v, i) => v === i * n) ? n : null;
}

const contiguous = (values: number[]) => values.every((v, i) => i === 0 || v === values[i - 1] + 1);

function dayPhrase(dom: string, dow: string): { text: string; everyDay: boolean } | null {
  if (dom === '*' && dow === '*') return { text: 'todos os dias', everyDay: true };
  if (dom !== '*' && dow !== '*') return null; // o cron junta os dois com OU: confuso demais para uma frase
  if (dom === '*') {
    const days = weekdays(dow);
    if (!days?.length) return null;
    if (days.length === 7) return { text: 'todos os dias', everyDay: true };
    const key = days.join(',');
    if (key === '1,2,3,4,5') return { text: 'de segunda a sexta', everyDay: false };
    if (key === '0,6') return { text: 'sábado e domingo', everyDay: false };
    if (days.length === 1) return { text: `${days[0] === 0 || days[0] === 6 ? 'todo' : 'toda'} ${DAY[days[0]]}`, everyDay: false };
    if (days.length >= 3 && contiguous(days)) return { text: `de ${DAY[days[0]]} a ${DAY[days[days.length - 1]]}`, everyDay: false };
    // domingo por último: "segunda, quarta e domingo"
    const ordered = [...days.filter(d => d !== 0), ...days.filter(d => d === 0)];
    return { text: joinPt(ordered.map(d => DAY[d])), everyDay: false };
  }
  const days = expand(dom, 1, 31);
  if (!days?.length) return null;
  if (days.length === 1) return { text: `todo dia ${days[0]} do mês`, everyDay: false };
  return { text: `nos dias ${joinPt(days.map(String))} do mês`, everyDay: false };
}

function monthPhrase(mon: string): string | null {
  if (mon === '*') return '';
  const months = expand(mon, 1, 12);
  if (!months?.length) return null;
  if (months.length === 12) return '';
  if (months.length >= 3 && contiguous(months)) return `de ${MONTH[months[0] - 1]} a ${MONTH[months[months.length - 1] - 1]}`;
  return `em ${joinPt(months.map(n => MONTH[n - 1]))}`;
}

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** Frase em português do agendamento, ex.: "De segunda a sexta às 08:00". null = expressão que o editor não descreve. */
export function describe(expr: string): string | null {
  const p = expr.trim().split(/\s+/);
  if (p.length !== 5 || !p[0]) return null;
  const [mi, h, dom, mon, dow] = p;
  const mins = expand(mi, 0, 59);
  const hours = expand(h, 0, 23);
  const days = dayPhrase(dom, dow);
  const months = monthPhrase(mon);
  if (!mins?.length || !hours?.length || !days || months === null) return null;
  const tail = (parts: string[]) => parts.filter(Boolean).join(', ');

  // Horários fixos: "Todos os dias às 03:00", "De segunda a sexta às 08:00 e 18:00".
  const fixedHours = hours.length <= 6 && regularStep(hours, 24) === null && !(hours.length >= 3 && contiguous(hours));
  if (mins.length === 1 && fixedHours) {
    const times = joinPt(hours.map(hour => hhmm(hour, mins[0])));
    return tail([`${cap(days.text)} às ${times}`, months]);
  }

  // Repetições dentro do dia: "A cada 15 minutos", "De hora em hora, em ponto".
  let every: string;
  let window = '';
  if (mins.length === 1) {
    const m = mins[0];
    const at = m === 0 ? 'em ponto' : `aos ${m} minutos`;
    const hourStep = hours.length === 24 ? 1 : regularStep(hours, 24);
    if (hourStep !== null) {
      every = hourStep === 1 ? `de hora em hora, ${at}` : `a cada ${hourStep} horas, ${at}`;
    } else if (contiguous(hours)) {
      every = 'de hora em hora';
      window = `das ${hhmm(hours[0], m)} às ${hhmm(hours[hours.length - 1], m)}`;
    } else {
      return null;
    }
  } else {
    const n = mins.length === 60 ? 1 : regularStep(mins, 60);
    if (n === null) return null;
    every = n === 1 ? 'a cada minuto' : `a cada ${n} minutos`;
    if (hours.length !== 24) {
      if (!contiguous(hours)) return null;
      window = `das ${hhmm(hours[0], 0)} às ${hhmm(hours[hours.length - 1], 60 - n)}`;
    }
  }
  return tail([cap(every), window, days.everyDay ? '' : days.text, months]);
}

/** Fuso de uma data RFC 3339 da prévia em minutos (-180 = UTC-03:00); null se não tiver. */
export function serverOffset(iso: string): number | null {
  if (/Z$/i.test(iso)) return 0;
  const m = /([+-])(\d{2}):(\d{2})$/.exec(iso);
  return m ? (m[1] === '-' ? -1 : 1) * (Number(m[2]) * 60 + Number(m[3])) : null;
}

export function offsetLabel(minutes: number): string {
  const sign = minutes < 0 ? '-' : '+';
  const abs = Math.abs(minutes);
  return `UTC${sign}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`;
}

const WEEKDAY_SHORT = ['dom', 'seg', 'ter', 'qua', 'qui', 'sex', 'sáb'];

/** "qui 11/12 03:00" no horário do servidor (lido do próprio texto, sem converter fuso). */
export function formatServerTime(iso: string): string {
  const [year, month, day] = iso.slice(0, 10).split('-').map(Number);
  const weekday = new Date(Date.UTC(year, month - 1, day)).getUTCDay();
  return `${WEEKDAY_SHORT[weekday]} ${pad(day)}/${pad(month)} ${iso.slice(11, 16)}`;
}

/**
 * Próxima execução no horário do servidor, o mesmo da regra ("sex 11/12 08:00"); quando o navegador
 * está em outro fuso, acrescenta o fuso do servidor para não parecer o horário local.
 */
export function formatNextRun(iso: string): string {
  const offset = serverOffset(iso);
  const mine = -new Date(iso).getTimezoneOffset();
  const text = formatServerTime(iso);
  return offset === null || offset === mine ? text : `${text} (servidor, ${offsetLabel(offset)})`;
}

/** A mesma data no horário de quem está usando a tela. */
export function formatLocalTime(iso: string): string {
  const d = new Date(iso);
  return `${WEEKDAY_SHORT[d.getDay()]} ${pad(d.getDate())}/${pad(d.getMonth() + 1)} ${hhmm(d.getHours(), d.getMinutes())}`;
}
