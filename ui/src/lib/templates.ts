import { emptyAction, type Action, type EnvVar, type PipelineInput } from '@/api/types';

/** O que um modelo preenche num pipeline novo (o resto vem do formulario). */
export type TemplateFill = Pick<PipelineInput, 'env' | 'actions' | 'on_failure' | 'on_success' | 'on_recovery' | 'on_cancel' | 'on_waiting' | 'on_suppressed'>;

export interface PipelineTemplate {
  id: string;
  name: string;
  /** uma linha para a lista de modelos */
  description: string;
  /** o que o usuario ainda precisa fazer depois de criar */
  todo: string[];
  build(): TemplateFill;
}

function shell(name: string, script: string, extra: Partial<Action> = {}): Action {
  // comandos de bash: no Windows o padrao seria pwsh
  return { ...emptyAction('shell'), name, script, shell: 'bash', ...extra };
}

function changed(globs: string): Action['conditions'] {
  return [{ kind: 'changed_files', key: globs, value: '' }];
}

// O token do Git vai pelo ambiente (GIT_CONFIG_*, git 2.31+): nao aparece na linha de comando (ps) nem fica
// gravado em .git/config. O branch entra sempre depois de refs/heads/ ou refs/remotes/, nunca vira opcao do git.
const GIT_UPDATE = [
  'set -e',
  'if [ -n "$GIT_TOKEN" ]; then',
  '  export GIT_CONFIG_COUNT=1',
  '  export GIT_CONFIG_KEY_0=http.extraHeader',
  '  export GIT_CONFIG_VALUE_0="Authorization: token $GIT_TOKEN"',
  'fi',
  'git fetch --prune origin "+refs/heads/$DEPLOYER_BRANCH:refs/remotes/origin/$DEPLOYER_BRANCH"',
  'git reset --hard "refs/remotes/origin/$DEPLOYER_BRANCH"',
  'git log -1 --oneline',
].join('\n');

const CAKEPHP: PipelineTemplate = {
  id: 'cakephp',
  name: 'Deploy CakePHP',
  description: 'git fetch + reset, composer e migrations só quando mudarem, limpa cache e ajusta permissões (CakePHP 4).',
  todo: [
    'Em Configurações, aponte a pasta de trabalho para a pasta do site no servidor (onde está o .git).',
    'Se o repositório pedir login, preencha a variável secreta GIT_TOKEN (o token vai para o git pelo ambiente: precisa de git 2.31 ou mais novo).',
    'Os avisos do Teams vêm desligados: configure o webhook e ligue as ações.',
    'As ações usam bash, git, composer e chmod: o servidor precisa ter essas ferramentas (Linux).',
  ],
  build(): TemplateFill {
    const env: EnvVar[] = [{ key: 'GIT_TOKEN', value: '', secret: true }];
    return {
      env,
      actions: [
        shell('Baixar código (git)', GIT_UPDATE),
        shell('Dependências (composer)', 'set -e\ncomposer install --no-dev --optimize-autoloader --no-interaction', {
          conditions: changed('composer.json, composer.lock'),
        }),
        shell('Migrations', 'set -e\nbin/cake migrations migrate', {
          conditions: changed('config/Migrations/**'),
        }),
        shell('Limpar cache', 'set -e\nbin/cake cache clear_all\nbin/cake schema_cache clear\nbin/cake schema_cache build'),
        shell('Permissões', 'chmod -R u+rwX,g+rwX tmp logs'),
      ],
      on_failure: [
        { ...emptyAction('teams'), name: 'Avisar falha no Teams', disabled: true, only_first_failure: true },
      ],
      on_success: [],
      on_recovery: [{ ...emptyAction('teams'), name: 'Avisar que voltou ao normal', disabled: true }],
      on_cancel: [],
      on_waiting: [],
      on_suppressed: [],
    };
  },
};

export const PIPELINE_TEMPLATES: PipelineTemplate[] = [CAKEPHP];
