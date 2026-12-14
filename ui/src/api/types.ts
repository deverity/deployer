// Tipos da API, espelhando os modelos do servidor (src/<dominio>/mod.rs). Mudou la, muda aqui.

export type Id = number;

// ---------------------------------------------------------------- users
export type Role = 'admin' | 'member';

export interface User {
  id: Id;
  username: string;
  name: string;
  role: Role;
  active: boolean;
  created_at: string;
}

export interface UserInput {
  username: string;
  name: string;
  role: Role;
  active: boolean;
  /** Obrigatoria ao criar; vazia/ausente ao editar mantem a atual. */
  password?: string | null;
}

export interface AuthStatus {
  needs_setup: boolean;
  user: User | null;
}

export interface SetupStatus {
  needs_setup: boolean;
  platform?: 'windows' | 'linux' | 'macos';
  package_manager?: 'winget' | 'apt' | 'dnf' | 'apk' | null;
  can_elevate?: boolean;
  data_dir?: string;
  config_path?: string;
  version?: string;
}

export interface SetupTool {
  id: string;
  name: string;
  purpose: string;
  level: 'required' | 'recommended' | 'optional';
  found: boolean;
  usable: boolean;
  needs_path: boolean;
  path: string | null;
  version: string | null;
  install: { available: boolean; command: string | null; manual: string | null };
}

export interface SetupJob {
  id: string;
  tool: string;
  status: 'running' | 'success' | 'failed';
  exit_code: number | null;
  log: string[];
  hint: string | null;
}

export interface SetupConfigFile {
  addr: string;
  public_url: string;
  token: string;
  extra_path: string[];
  /** IPs ou faixas CIDR dos proxies reversos cujo X-Forwarded-For vale para o limite de login. */
  trusted_proxies: string[];
}

export interface SetupConfig {
  file: SetupConfigFile;
  effective: {
    [K in keyof SetupConfigFile]: { value: SetupConfigFile[K]; source: 'env' | 'file' | 'default' };
  };
  restart_needed: boolean;
  config_path: string;
}

export interface ServiceInfo {
  platform: NonNullable<SetupStatus['platform']>;
  kind: 'systemd' | 'windows-task';
  filename: string;
  content: string;
  instructions: string;
  warnings: string[];
}

// ---------------------------------------------------------------- projects
export interface Project {
  id: Id;
  name: string;
  description: string;
  repo: string | null;
  members: Id[];
  env: EnvVar[];
  /** Segredo do webhook do projeto, mascarado; null = webhook desligado. */
  webhook_secret: string | null;
  /** Chave aleatória da URL do webhook (POST /hooks/{chave}); só vem para administradores. */
  webhook_key: string | null;
  created_at: string;
  updated_at: string;
}

/** Corpo de POST/PUT /api/projects. No PUT, description, repo, members e env ausentes mantêm o valor salvo
 *  (a tela manda tudo); repo null ou vazio apaga. */
export interface ProjectInput {
  name: string;
  description: string;
  repo: string | null;
  members: Id[];
  env: EnvVar[];
  /** Máscara mantém o salvo, "" apaga. */
  webhook_secret: string;
}

// ---------------------------------------------------------------- pipelines
export type TriggerMode = 'manual' | 'on_push';
export type PipelineAccess = 'manage' | 'run' | 'view';
export type MemberAccessLevel = 'run' | 'view' | 'none';

export interface PipelinePermissionUser {
  user_id: Id;
  name: string;
  username: string;
  /** null = segue o padrão do projeto para este pipeline */
  level: MemberAccessLevel | null;
}

export interface PipelinePermissions {
  member_access: MemberAccessLevel;
  users: PipelinePermissionUser[];
}

export interface PipelinePermissionsInput {
  member_access: MemberAccessLevel;
  overrides: { user_id: Id; level: MemberAccessLevel }[];
}

export type ActionKind = 'shell' | 'ssh' | 'sftp' | 'ftp' | 'copy' | 'teams' | 'telegram' | 'discord' | 'slack' | 'email' | 'webhook' | 'approval' | 'early_exit';
/** Grupo de acoes do pipeline (campo do Pipeline). */
export type ActionGroup = 'actions' | 'on_failure' | 'on_success' | 'on_recovery' | 'on_cancel' | 'on_waiting' | 'on_suppressed';
/** Grupo do passo na execucao (RunStep.group). */
export type StepGroup = 'main' | 'on_failure' | 'on_success' | 'on_recovery' | 'on_cancel' | 'on_waiting' | 'on_suppressed';

export type ConditionKind = 'changed_files' | 'var_is' | 'var_is_not' | 'var_contains' | 'triggered_by'
  | 'weekday' | 'hour_range' | 'action_status';
export type ConditionMode = 'all' | 'any';
/** Condição para a ação rodar, combinada conforme condition_mode. */
export interface Condition {
  kind: ConditionKind;
  /** Globs, nome da variável, início HH:MM (hour_range) ou nome da ação (action_status). */
  key: string;
  /** var_* / triggered_by: valor comparado (aceita ${VAR}); weekday: "1,2,3";
   * hour_range: fim HH:MM; action_status: 'success' | 'failed' | 'skipped' | 'suppressed'. */
  value: string;
}

export interface Action {
  name: string;
  kind: ActionKind;
  script: string;
  url: string | null;
  token: string | null;
  chat_id: string | null;
  workdir: string | null;
  shell: string | null;
  continue_on_error: boolean;
  timeout_secs: number | null;
  /** desligada: fica no pipeline mas o passo e pulado */
  disabled: boolean;
  /** tentativas extras quando falha */
  retries: number;
  retry_interval_secs: number;
  conditions: Condition[];
  condition_mode: ConditionMode;
  /** integracao usada (ssh/sftp -> 'ssh', ftp -> 'ftp', email -> 'smtp', teams, telegram, discord, slack, webhook) */
  integration_id: Id | null;
  /** parametros do tipo; valores aceitam ${VAR}. Chaves documentadas em src/pipelines/mod.rs e connectors/*.rs:
   *  sftp: source, target, changed_only, delete_removed, ignore, chmod_files, chmod_dirs
   *  ftp: source, target, changed_only, delete_removed, ignore, temp_upload
   *  copy: source, target, changed_only, delete_removed, ignore
   *  email: to, cc, subject, html
   *  webhook: method, headers, content_type, expect_status
   *  telegram: parse_mode ('' | 'markdown' | 'markdown_v2' | 'html'), attach_log ('' | 'failed_step' | 'run') */
  params: Record<string, string>;
  /** "avisar so na primeira falha": pula se o run anterior tambem falhou (pensado para on_failure) */
  only_first_failure: boolean;
}

/** Acao nova com todos os campos no padrao. */
export function emptyAction(kind: ActionKind = 'shell'): Action {
  return {
    name: '', kind, script: '', url: null, token: null, chat_id: null, workdir: null, shell: null,
    continue_on_error: false, timeout_secs: null, disabled: false, retries: 0, retry_interval_secs: 0,
    conditions: [], condition_mode: 'all', integration_id: null, params: {}, only_first_failure: false,
  };
}

export type EnvKind = 'text' | 'file' | 'ssh_key';

export interface EnvVar {
  key: string;
  value: string;
  secret: boolean;
  /** Ausente para texto. */
  kind?: EnvKind;
  /** Permissão octal do arquivo, com padrão 600. */
  file_mode?: string | null;
  /** Em variáveis de texto do pipeline ou projeto, salva o valor escrito pela ação se a execução terminar com sucesso. */
  persistent?: boolean;
  /** "Pode ser alterada ao executar": só em variável de texto não secreta do pipeline (o servidor limpa nas demais).
   *  Membro com nível Executar só troca as marcadas em Executar com opções; quem gerencia troca qualquer uma. */
  editable?: boolean;
  /** Versão da última gravação por execução. Devolva como veio ao salvar. */
  persist_rev?: number;
  /** Data da última gravação por execução, apenas para exibição. */
  persisted_at?: string | null;
}

export interface Pipeline {
  id: Id;
  project_id: Id;
  /** Ausente em servidores antigos; nesses casos membros podem executar e admins gerenciam. */
  access?: PipelineAccess;
  name: string;
  /** Nome (develop), padrão (release/*, feature/**) ou lista separada por vírgula. */
  branch: string;
  trigger: TriggerMode;
  workdir: string;
  env: EnvVar[];
  actions: Action[];
  on_failure: Action[];
  on_success: Action[];
  /** "Voltou ao normal": run ok depois de um que falhou */
  on_recovery: Action[];
  /** "Ao cancelar" (inclusive aprovacao rejeitada) */
  on_cancel: Action[];
  /** Antes da primeira espera por aprovação em cada execução. */
  on_waiting: Action[];
  /** "Ao ignorar erro": no fim, quando o run deu certo mas alguma ação falhou com "seguir em caso de falha" */
  on_suppressed: Action[];
  /** link do site publicado (botao "Abrir site", DEPLOYER_SITE_URL); so http/https */
  site_url: string | null;
  /** desligado: webhook e agendamento ignoram; executar -> 409 */
  disabled: boolean;
  /** executar manualmente exige comentario */
  require_comment: boolean;
  /** Fila esperta: push/agendamento pula as execuções automáticas do mesmo branch ainda na fila. */
  skip_queued: boolean;
  /** cron de 5 campos (minuto hora dia mes dia-da-semana), hora local do servidor */
  schedule: string | null;
  /** calculado pelo servidor: proxima execucao agendada (ISO com fuso) */
  next_run_at: string | null;
  /** tempo limite do run inteiro em segundos; null = sem limite */
  timeout_secs: number | null;
  /** Pausa push e agendamento após N falhas seguidas. 0 desliga. */
  pause_after_failures: number;
  /** Data da pausa do disparo automático, quando houver. */
  paused_at: string | null;
  paused_run_id: Id | null;
  paused_run_number: number | null;
  paused_failures: number | null;
  /** chave da URL pública do badge (/badges/{chave}.svg); só para quem gerencia */
  badge_key?: string;
  created_at: string;
  updated_at: string;
}

/** Corpo de POST/PUT /api/pipelines. Campos do pacote 1 ausentes = mantem o valor gravado; '' apaga.
 *  Monte sempre com toPipelineInput (lib/pipelineInput.ts). */
export type PipelineInput = Omit<Pipeline, 'id' | 'access' | 'created_at' | 'updated_at' | 'next_run_at' | 'site_url' | 'disabled' | 'require_comment' | 'skip_queued' | 'schedule' | 'timeout_secs' | 'pause_after_failures' | 'paused_at' | 'paused_run_id' | 'paused_run_number' | 'paused_failures' | 'badge_key'> & {
  site_url?: string;
  disabled?: boolean;
  require_comment?: boolean;
  skip_queued?: boolean;
  schedule?: string;
  /** tempo limite do run inteiro em segundos; 0 remove; ausente mantem o gravado */
  timeout_secs?: number;
  pause_after_failures?: number;
};

/** Variavel so de um run (modal Executar). So nomes que existem no pipeline e nao sao secretos. */
export interface RunVar {
  key: string;
  value: string;
}

/** Corpo opcional de POST /api/pipelines/{id}/run */
export interface RunInput {
  /** Branch real quando o branch do pipeline é um padrão. */
  branch?: string;
  comment?: string;
  vars?: RunVar[];
}

// ---------------------------------------------------------------- runs
export type Status = 'queued' | 'running' | 'waiting' | 'success' | 'failed' | 'cancelled' | 'skipped';
/** 'manual' | 'push' | 'schedule' | 'retry' ... (texto livre do servidor). */
export type RunTrigger = string;

export interface RunStep {
  index: number;
  group: StepGroup;
  name: string;
  status: Status;
  /** falhou numa ação com continue_on_error ("Erro ignorado") */
  suppressed?: boolean;
  exit_code: number | null;
  started_at: string | null;
  finished_at: string | null;
}

export interface Run {
  id: Id;
  pipeline_id: Id;
  number: number;
  status: Status;
  trigger: RunTrigger;
  triggered_by: string | null;
  commit: string | null;
  commit_message: string | null;
  /** Branch real da execução; null em execuções antigas. */
  branch: string | null;
  pre_commit: string | null;
  head_commit: string | null;
  /** aprovacao (acao approval): quem aprovou/rejeitou e quando */
  approved_by: string | null;
  approved_at: string | null;
  /** comentario de quem disparou (modal Executar) */
  comment: string | null;
  /** variaveis so deste run */
  run_vars: RunVar[];
  /** encerrado pela acao early_exit no grupo principal (nao vira base das mudancas) */
  early_exit?: boolean;
  /** o tempo limite da execução estourou */
  timed_out?: boolean;
  /** as linhas de log foram apagadas pela retenção (o run continua) */
  logs_pruned?: boolean;
  started_at: string | null;
  finished_at: string | null;
  created_at: string;
  steps: RunStep[];
}

export interface LogLine {
  run_id: Id;
  step: number;
  seq: number;
  /** 'out' | 'err' | 'sys' */
  stream: string;
  text: string;
  ts: string;
}

export interface ChangeCommit {
  sha: string;
  short: string;
  author: string;
  date: string;
  subject: string;
}

export interface ChangeFile {
  /** 'A' adicionado, 'M' alterado, 'D' removido, 'R' renomeado ... */
  status: string;
  path: string;
  old_path: string | null;
  additions: number | null;
  deletions: number | null;
}

export interface Changeset {
  base: string | null;
  head: string;
  from_previous_run: boolean;
  commits: ChangeCommit[];
  total_commits: number;
  files: ChangeFile[];
  total_files: number;
  added: number;
  changed: number;
  deleted: number;
  additions: number;
  deletions: number;
}

/** Valor usado no run (aba Valores). Textos secretos vêm como '********'. */
export interface RunValue {
  key: string;
  value: string;
  secret: boolean;
  /** Para arquivo e chave SSH, value é o caminho do arquivo. */
  kind?: EnvKind;
  /** 'global' | 'project' | 'pipeline' | 'run' | 'deployer' | 'action' */
  source: string;
}

/** Corpo de POST /api/runs/{id}/approve. Comentário: até 500 caracteres, uma linha só. */
export interface ApproveInput {
  approve: boolean;
  comment?: string;
}

/** Corpo opcional de POST /api/runs/{id}/retry: comentário novo (vence o da execução original).
 *  Pipeline que exige comentário e execução original sem comentário: 409 sem ele. */
export interface RetryInput {
  comment?: string;
}

// ---------------------------------------------------------------- integracoes
export type IntegrationKind = 'ssh' | 'ftp' | 'smtp' | 'teams' | 'telegram' | 'discord' | 'slack' | 'webhook';

/** Valor que a API devolve no lugar de cada segredo guardado; mande de volta para manter. */
export const SECRET_MASK = '********';

/** Chaves por tipo (ver src/integrations/mod.rs):
 *  ssh: settings host, port, username, host_key; secrets password, private_key, passphrase
 *  ftp: settings host, port, username, tls ('explicit'|'implicit'|'none'), verify_cert, mode ('passive'|'active'), timeout_secs; secrets password
 *  smtp: settings host, port, username, from, tls ('starttls'|'tls'|'none'); secrets password
 *  teams/discord/slack: secrets url
 *  telegram: settings chat_id, api_url; secrets token
 *  webhook: settings base_url, headers; secrets auth_header */
export interface Integration {
  id: Id;
  /** null = global (todos os projetos) */
  project_id: Id | null;
  kind: IntegrationKind;
  name: string;
  settings: Record<string, string>;
  secrets: Record<string, string>;
  created_at: string;
  updated_at: string;
}

export interface IntegrationInput {
  project_id: Id | null;
  kind: IntegrationKind;
  name: string;
  settings: Record<string, string>;
  /** SECRET_MASK ou ausente = mantem; '' = apaga. Na edicao, mudar o destino (host, porta,
   *  usuario, URL base) ou o tipo exige digitar os segredos de novo (400 no campo do segredo). */
  secrets: Record<string, string>;
  /** ssh, so na edicao/teste com id: apaga a host_key guardada (vazia sem isto mantem a guardada) */
  forget_host_key?: boolean;
}

/** Resposta de POST /api/integrations/{id}/test e POST /api/integrations/test (rascunho) */
export interface TestResult {
  ok: boolean;
  message: string;
  /** ssh: impressao da chave do servidor (SHA256:...) */
  host_key: string | null;
}

// ---------------------------------------------------------------- eventos (SSE /api/events)
export type ServerEvent =
  | { type: 'run_created'; run: Run }
  | { type: 'run_status'; run_id: Id; pipeline_id: Id; status: Status }
  | { type: 'step_status'; run_id: Id; step: number; status: Status; exit_code: number | null }
  | { type: 'log'; line: LogLine }
  | { type: 'pipeline_changed'; pipeline_id: Id }
  | { type: 'run_changes'; run_id: Id }
  /** novo registro na linha do tempo do projeto (push recebido); so administradores recebem */
  | { type: 'activity_added'; project_id: Id };

// ---------------------------------------------------------------- atividade (GET /api/projects/{id}/activity)
export type PushReason = 'other_repo' | 'tag' | 'branch_deleted' | 'other_ref' | 'no_pipeline' | 'all_off' | 'invalid_branch';
export type PipelineSkip = 'disabled' | 'paused';
export interface PushPipeline { pipeline_id: Id; name: string; run_id: Id | null; run_number: number | null; skipped: PipelineSkip | null }
export interface PushActivity {
  repository: string | null; ref_type: 'branch' | 'tag' | 'other'; ref_name: string;
  commit: string | null; commit_message: string | null; triggered_by: string | null;
  reason: PushReason | null; pipelines: PushPipeline[];
}
export interface ActivityRun {
  /** algum passo com erro ignorado ("Sucesso com aviso") */
  suppressed: boolean;
  run_id: Id; pipeline_id: Id; pipeline_name: string; number: number; status: Status; trigger: RunTrigger;
  triggered_by: string | null; branch: string | null; commit: string | null; commit_message: string | null;
  started_at: string | null; finished_at: string | null;
}
export type ActivityItem =
  | { kind: 'push'; id: Id; created_at: string; push: PushActivity; outcome: 'triggered' | 'ignored' }
  | { kind: 'run'; id: Id; created_at: string; run: ActivityRun };
export interface ActivityPage { items: ActivityItem[]; next_before: Id | null }

/** Destino de envio (SFTP, FTP ou Copiar arquivos) e o que recebeu no ultimo envio com sucesso. */
export interface DeployTarget {
  id: Id;
  pipeline_id: Id;
  kind: 'sftp' | 'ftp' | 'copy';
  /** Nome da acao no ultimo envio. */
  action_name: string;
  /** Destino legivel: "Servidor:/var/www/app" (SFTP/FTP) ou a pasta (Copiar). */
  target: string;
  commit_sha: string | null;
  /** Arquivos no destino depois do ultimo envio. */
  files: number;
  run_id: Id | null;
  run_number: number | null;
  updated_at: string;
}

// ---------------------------------------------------------------- atualização do deployer (GET /api/update, só admin)
/** Valor de configuração e de onde veio (variável de ambiente vence o arquivo). */
export interface UpdateSetting { value: string; source: 'env' | 'file' | 'default' }

export interface UpdateRelease {
  /** "0.3.0" */
  version: string;
  /** "v0.3.0" */
  tag: string;
  name: string;
  /** Markdown cru: mostrar como texto, nunca como HTML. */
  notes: string;
  published_at: string | null;
  prerelease: boolean;
  url: string;
  installable: boolean;
  /** Por que não dá para instalar (quando installable = false). */
  reason: string | null;
}

export type UpdatePhase = 'downloading' | 'verifying' | 'backup' | 'restarting' | 'failed';

export interface UpdateJob {
  kind: 'install' | 'rollback';
  /** Versão de destino. */
  version: string;
  phase: UpdatePhase;
  downloaded: number;
  total: number | null;
  error: string | null;
  started_at: string;
}

export interface UpdatePrevious {
  version: string;
  since: string;
  /** Cópia do banco feita antes de sair dessa versão; null = sem cópia. */
  backup_at: string | null;
}

export interface UpdateHistoryEntry {
  at: string;
  kind: 'update' | 'rollback' | 'auto_rollback';
  from: string;
  to: string;
  ok: boolean;
  message: string | null;
}

export interface UpdateInfo {
  current: string;
  platform: string;
  /** Muda a cada reinício do processo. */
  process_started_at: string;
  /** Nome do binário desta plataforma; null = sem binário publicado. */
  asset: string | null;
  repo: UpdateSetting;
  /** value SECRET_MASK quando há token. */
  token: UpdateSetting;
  checked_at: string | null;
  check_error: string | null;
  checking: boolean;
  latest: string | null;
  update_available: boolean;
  /** Mais nova primeiro. */
  releases: UpdateRelease[];
  /** Motivos prontos para mostrar; com algum, instalar e voltar respondem 409. */
  blockers: string[];
  active_runs: number;
  job: UpdateJob | null;
  previous: UpdatePrevious | null;
  /** Mais recente primeiro. */
  history: UpdateHistoryEntry[];
}

/** Corpo de PUT /api/update/settings. token: SECRET_MASK mantém o salvo, '' apaga; repo '' volta ao padrão. */
export interface UpdateSettingsInput { repo: string; token: string }
