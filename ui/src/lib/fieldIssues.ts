// Erros por campo dos formularios (estilo Buddy: borda vermelha e mensagem embaixo do campo).
//
// Contrato:
// - Marque o container do campo com `data-field="<nome>"` (ex.: <div class="fld" data-field="schedule">).
//   Nomes iguais aos `field` que a API devolve: "name", "schedule", "env.2.key", "timeout_secs"...
// - O `save` do ModalDialog (e o `validate()` dos componentes de campos) pode devolver:
//     string                 -> erro geral, no rodape do modal (como antes)
//     FieldIssue | FieldIssue[] -> cada campo fica vermelho com a mensagem embaixo;
//                                  o primeiro ganha foco (abre <details> fechado e rola ate ele)
//     null / undefined / true -> ok
// - ApiError com `field` (resposta 400 da API com {"error","field"}) e tratado do mesmo jeito.
// - O erro do campo some quando o usuario edita qualquer input dentro dele.
// - Botao que remove/reordena linhas de lista deve ter o atributo `data-clears-errors` (apaga todos os erros).
export type FieldIssue = { field: string; message: string };
export type Validation = string | FieldIssue | FieldIssue[] | null | undefined;

export const issue = (field: string, message: string): FieldIssue => ({ field, message });

export function isIssue(v: unknown): v is FieldIssue {
  return !!v && typeof v === 'object' && typeof (v as FieldIssue).field === 'string' && typeof (v as FieldIssue).message === 'string';
}

/** Normaliza para lista de issues (vazia se nao houver erro de campo). */
export function issuesOf(v: unknown): FieldIssue[] {
  if (Array.isArray(v)) return v.filter(isIssue);
  return isIssue(v) ? [v] : [];
}

/** Junta varias validacoes: devolve a primeira string geral, ou todas as issues juntas, ou null. */
export function combine(...vs: Validation[]): Validation {
  const all: FieldIssue[] = [];
  for (const v of vs) {
    if (typeof v === 'string' && v) return v;
    all.push(...issuesOf(v));
  }
  return all.length ? all : null;
}

/** Erro existe? (string nao vazia ou ao menos uma issue) */
export const hasError = (v: Validation) => (typeof v === 'string' ? !!v : issuesOf(v).length > 0);

/** Nome de variavel de ambiente aceito pelo shell (igual ao servidor). */
export const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
