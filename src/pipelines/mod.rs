//! Pipelines: acoes (shell, SSH, SFTP, FTP, copia local, notificacoes, webhook, aprovacao), variaveis, gatilho e grupos.

pub mod api;
pub mod badge;
pub mod branch;
pub(crate) mod env;
pub mod permissions;
pub mod schedule;
pub mod store;
pub mod webhook;

use crate::infra::Id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Como o pipeline e disparado.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    /// So pelo botao "Executar" na interface (ou pela API).
    #[default]
    Manual,
    /// Tambem por push no branch do pipeline (webhook do projeto).
    OnPush,
}

/// Tipo da acao.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// Script no shell do host.
    #[default]
    Shell,
    /// Mensagem num canal do Microsoft Teams (webhook de entrada / Workflows), POST com Adaptive Card.
    Teams,
    /// Mensagem pelo bot do Telegram (POST https://api.telegram.org/bot<token>/sendMessage) e,
    /// opcionalmente, o log como arquivo (sendDocument). Parametros em `params`: `TELEGRAM_PARSE_MODE`
    /// e `TELEGRAM_ATTACH_LOG`.
    Telegram,
    /// Script rodando num servidor externo por SSH (integracao `ssh`). `script` = comandos,
    /// `workdir` = pasta remota (cd antes de rodar).
    Ssh,
    /// Envio de arquivos por SFTP (integracao `ssh`). Parametros em `params` (ver `SFTP_*`).
    Sftp,
    /// Envio de arquivos por FTP ou FTPS (integracao `ftp`). Mesmos `params` da Sftp (source, target,
    /// changed_only, delete_removed, ignore) mais temp_upload (padrao "true"); sem chmod.
    Ftp,
    /// Sincroniza duas pastas locais. Parametros em `params` (ver `COPY_*`).
    Copy,
    /// E-mail por SMTP (integracao `smtp`). `script` = corpo; `params`: to, cc, subject, html.
    Email,
    /// Requisicao HTTP generica. `url` = endereco; `script` = corpo; `params`: method, headers
    /// (uma por linha "Nome: valor"), expect_status (ex.: "2xx" ou "200"). Integracao `webhook` opcional
    /// (url base + cabecalhos/segredos).
    Webhook,
    /// Mensagem num canal do Discord (webhook). Integracao `discord` ou `url` na acao.
    Discord,
    /// Mensagem num canal do Slack (incoming webhook). Integracao `slack` ou `url` na acao.
    Slack,
    /// Para o run ate alguem aprovar ou rejeitar na interface. `script` = pergunta ("Subir para Producao?").
    Approval,
    /// Termina a execucao naquele ponto. No grupo principal o run termina com sucesso e as acoes
    /// seguintes do grupo ficam skipped; em outro grupo encerra so aquele grupo. `script` = mensagem
    /// opcional para o log (aceita ${VAR}).
    EarlyExit,
}

impl ActionKind {
    /// Tipo de integracao que a acao pode usar (None = nao usa integracao).
    pub fn integration_kind(self) -> Option<crate::integrations::IntegrationKind> {
        use crate::integrations::IntegrationKind as I;
        Some(match self {
            ActionKind::Ssh | ActionKind::Sftp => I::Ssh,
            ActionKind::Ftp => I::Ftp,
            ActionKind::Email => I::Smtp,
            ActionKind::Teams => I::Teams,
            ActionKind::Telegram => I::Telegram,
            ActionKind::Discord => I::Discord,
            ActionKind::Slack => I::Slack,
            ActionKind::Webhook => I::Webhook,
            ActionKind::Shell | ActionKind::Approval | ActionKind::Copy | ActionKind::EarlyExit => {
                return None;
            }
        })
    }
}

/// Pasta de origem relativa ao workdir da acao ou do pipeline (padrao ".").
pub(crate) const COPY_SOURCE: &str = "source";
/// Pasta de destino absoluta no host do deployer.
pub(crate) const COPY_TARGET: &str = "target";
/// Remove entradas ausentes na origem quando "true" (padrao "false").
pub(crate) const COPY_DELETE_REMOVED: &str = "delete_removed";
/// Globs ignorados, um por linha (padrao ".git").
pub(crate) const COPY_IGNORE: &str = "ignore";
/// "true" = copia so o que mudou desde a ultima copia, pelo registro do destino (padrao "false":
/// compara cada arquivo com o destino).
pub(crate) const COPY_CHANGED_ONLY: &str = "changed_only";

/// Telegram: formato da mensagem ("markdown", "markdown_v2", "html"; vazio = texto puro).
pub(crate) const TELEGRAM_PARSE_MODE: &str = "parse_mode";
/// Telegram: anexar log ("failed_step" = passo que fez o grupo principal falhar, "run" = execucao inteira; vazio = nao).
pub(crate) const TELEGRAM_ATTACH_LOG: &str = "attach_log";

/// Condicao para a acao rodar. `Action::condition_mode` define como combinar as condicoes.
/// Se o passo for pulado pelas condicoes, o log informa o motivo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub kind: ConditionKind,
    /// ChangedFiles: glob(s) separados por virgula ou quebra de linha (ex.: "composer.lock",
    /// "config/Migrations/**"). Var*: nome da variavel. TriggeredBy/Weekday: vazio.
    /// HourRange: hora inicial. ActionStatus: nome da acao referenciada.
    #[serde(default)]
    pub key: String,
    /// Var*/TriggeredBy: valor comparado (aceita ${VAR}). ChangedFiles: vazio.
    /// Weekday: lista de dias 0-6. HourRange: hora final. ActionStatus: resultado esperado.
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionKind {
    /// Algum arquivo do changeset do run casa com o glob.
    ChangedFiles,
    /// Variavel igual ao valor.
    VarIs,
    /// Variavel diferente do valor.
    VarIsNot,
    /// Variavel contem o valor.
    VarContains,
    /// Quem disparou (DEPLOYER_TRIGGERED_BY) e igual ao valor.
    TriggeredBy,
    /// Dia da semana na hora local do servidor; 0 = domingo.
    Weekday,
    /// Faixa de hora local: inicio incluido, fim excluido.
    HourRange,
    /// Resultado de outra acao do mesmo run.
    ActionStatus,
}

/// Como as condicoes de uma acao se combinam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionMode {
    /// Todas precisam valer (E).
    #[default]
    All,
    /// Basta uma valer (OU).
    Any,
}

pub(crate) const ACTION_RESULTS: [&str; 4] = ["success", "failed", "skipped", "suppressed"];

/// Dias da semana ordenados e sem repeticao.
pub(crate) fn parse_weekdays(text: &str) -> Result<Vec<u32>, &'static str> {
    let mut days = [false; 7];
    for part in text.split(|ch: char| ch == ',' || ch.is_whitespace()) {
        match part.as_bytes() {
            [] => {}
            [day @ b'0'..=b'6'] => days[usize::from(day - b'0')] = true,
            _ => return Err("Dia da semana inválido: use 0 (domingo) a 6 (sábado)"),
        }
    }
    let days: Vec<_> = (0..7).filter(|&day| days[day as usize]).collect();
    if days.is_empty() {
        return Err("Escolha pelo menos um dia da semana");
    }
    Ok(days)
}

/// Hora H:MM ou HH:MM em minutos desde a meia-noite.
pub(crate) fn parse_hour(text: &str) -> Option<u32> {
    let (hour, minute) = text.trim().split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::IntegrationKind;

    #[test]
    fn acao_ftp_serializa_como_ftp_e_usa_integracao_ftp() {
        let value = serde_json::to_value(ActionKind::Ftp).unwrap();
        assert_eq!(value, "ftp");
        assert_eq!(
            serde_json::from_value::<ActionKind>(value).unwrap(),
            ActionKind::Ftp
        );
        assert_eq!(
            ActionKind::Ftp.integration_kind(),
            Some(IntegrationKind::Ftp)
        );
    }

    #[test]
    fn early_exit_serializa_e_nao_usa_integracao() {
        let value = serde_json::to_value(ActionKind::EarlyExit).unwrap();
        assert_eq!(value, "early_exit");
        let back: ActionKind = serde_json::from_value(value).unwrap();
        assert_eq!(back, ActionKind::EarlyExit);
        assert!(ActionKind::EarlyExit.integration_kind().is_none());
        let labels = [
            (StepGroup::Main, "Ao executar"),
            (StepGroup::OnFailure, "Em caso de falha"),
            (StepGroup::OnSuccess, "Em caso de sucesso"),
            (StepGroup::OnRecovery, "Voltou ao normal"),
            (StepGroup::OnCancel, "Ao cancelar"),
            (StepGroup::OnWaiting, "Aguardando aprovação"),
            (StepGroup::OnSuppressed, "Ao ignorar erro"),
        ];
        for (group, label) in labels {
            assert_eq!(group.label(), label);
        }
    }

    #[test]
    fn parse_weekdays_aceita_lista_e_recusa_invalido() {
        assert_eq!(parse_weekdays("1,2, 3"), Ok(vec![1, 2, 3]));
        assert_eq!(parse_weekdays("6\n0 6"), Ok(vec![0, 6]));
        for list in ["", " , "] {
            assert_eq!(
                parse_weekdays(list),
                Err("Escolha pelo menos um dia da semana")
            );
        }
        for list in ["7", "1-5", "seg", "01"] {
            assert_eq!(
                parse_weekdays(list),
                Err("Dia da semana inválido: use 0 (domingo) a 6 (sábado)")
            );
        }
    }

    #[test]
    fn parse_hour_aceita_hh_mm() {
        for (hour, minutes) in [("8:00", 480), (" 08:05 ", 485), ("23:59", 1439)] {
            assert_eq!(parse_hour(hour), Some(minutes));
        }
        for hour in ["24:00", "8", "8:5", "08:60", "aa:bb", "", "+8:00", "08:0 "] {
            assert_eq!(parse_hour(hour), None);
        }
    }

    #[test]
    fn acao_antiga_tem_modo_todas() {
        let action: Action = serde_json::from_str(r#"{"name":"Publicar"}"#).unwrap();
        assert_eq!(action.condition_mode, ConditionMode::All);
        assert!(
            serde_json::from_str::<Action>(r#"{"name":"Publicar","condition_mode":"invalid"}"#)
                .is_err()
        );
    }
}

/// Uma acao do pipeline (um "bloco" na interface).
///
/// Acoes de notificacao (Teams/Telegram) usam `script` como texto da mensagem (vazio = mensagem
/// padrao com pipeline, numero, status, passo que falhou, commit e link). Em `script`, `url`,
/// `token` e `chat_id` o runner troca `${VAR}` pelas variaveis do pipeline e pelas DEPLOYER_*.
/// Recomendado: guardar URL do Teams e token do Telegram em variavel secreta e usar `${NOME}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// Nome mostrado no bloco, ex.: "Migrations e cache".
    pub name: String,
    #[serde(default)]
    pub kind: ActionKind,
    /// Shell: script executado (pode ter varias linhas). Teams/Telegram: texto da mensagem.
    #[serde(default)]
    pub script: String,
    /// Teams: URL do webhook. Telegram: base da API opcional (padrao https://api.telegram.org;
    /// util para proxy e testes).
    #[serde(default)]
    pub url: Option<String>,
    /// Telegram: token do bot.
    #[serde(default)]
    pub token: Option<String>,
    /// Telegram: id do chat/grupo/canal.
    #[serde(default)]
    pub chat_id: Option<String>,
    /// Pasta onde o script roda; None = workdir do pipeline.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Shell: "bash", "sh", "pwsh" ou "cmd"; None = padrao do sistema (bash no Linux, pwsh no Windows).
    #[serde(default)]
    pub shell: Option<String>,
    /// Se true, falha desta acao nao interrompe o pipeline.
    #[serde(default)]
    pub continue_on_error: bool,
    /// Tempo maximo em segundos; None = sem limite.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Acao desligada: continua no pipeline, mas o passo fica `skipped` ("Desligada" no log).
    #[serde(default)]
    pub disabled: bool,
    /// Tentativas extras quando falha (0 = nao tenta de novo). O log mostra "Tentativa 2/3".
    #[serde(default)]
    pub retries: u32,
    /// Espera entre tentativas, em segundos.
    #[serde(default)]
    pub retry_interval_secs: u64,
    /// Condicoes para rodar (vazio = sempre).
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// Como combinar as condicoes: todas (padrao) ou qualquer uma.
    #[serde(default)]
    pub condition_mode: ConditionMode,
    /// Integracao cadastrada usada pela acao (servidor SSH, SMTP, canal do Teams...).
    /// Precisa ser do tipo `kind.integration_kind()` e do mesmo projeto do pipeline (ou global).
    #[serde(default)]
    pub integration_id: Option<Id>,
    /// Parametros especificos do tipo (chaves documentadas em cada tipo de `ActionKind`).
    /// Os valores aceitam ${VAR}.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// "Avisar so na primeira falha": pula a acao (skipped, com motivo) se o run finalizado anterior
    /// do pipeline (ignorando cancelados/pulados) tambem falhou. Pensado para on_failure.
    #[serde(default)]
    pub only_first_failure: bool,
}

/// Tipo da variavel. Arquivos e chaves recebem um caminho no ambiente do run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvKind {
    #[default]
    Text,
    File,
    SshKey,
}

impl EnvKind {
    pub fn is_text(&self) -> bool {
        *self == Self::Text
    }
}

/// Variavel de ambiente. Se `secret`, o conteudo e mascarado na API e nos logs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvVar {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub secret: bool,
    /// Para arquivo ou chave SSH, `value` guarda o conteudo.
    #[serde(default, skip_serializing_if = "EnvKind::is_text")]
    pub kind: EnvKind,
    /// Permissao octal do arquivo (600 por padrao, ignorada no Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_mode: Option<String>,
    /// Persistente (pipeline/projeto, so texto): o valor escrito por uma acao em $DEPLOYER_ENV_FILE e gravado
    /// aqui no fim de um run com sucesso.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persistent: bool,
    /// "Pode ser alterada ao executar" (so texto nao secreto do pipeline; a API limpa nos demais casos): membro com
    /// nivel Executar pode trocar o valor em Executar com opcoes. Sem a marca, so quem gerencia o pipeline troca.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub editable: bool,
    /// Versao da variavel persistente: +1 a cada gravacao por execucao. So o runner muda; a API mantem o salvo e usa
    /// o valor recebido apenas para detectar tela desatualizada.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub persist_rev: u64,
    /// Quando uma execucao gravou o valor pela ultima vez (ISO 8601, `infra::now`). So para exibir; nao e versao.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted_at: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    pub id: Id,
    /// Projeto dono do pipeline (ver `Project`).
    pub project_id: Id,
    /// Nivel padrao para membros do projeto; nao e serializado na API do pipeline.
    #[serde(skip)]
    pub member_access: MemberAccess,
    /// Nivel efetivo do usuario logado; preenchido somente nas respostas HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<PipelineAccess>,
    pub name: String,
    /// Branch observado pelo gatilho OnPush: nome (develop), padrao (release/*, feature/**)
    /// ou lista separada por virgula. Ver pipelines::branch.
    pub branch: String,
    pub trigger: TriggerMode,
    /// Pasta padrao das acoes (ex.: "/var/www/loja").
    pub workdir: String,
    pub env: Vec<EnvVar>,
    /// Grupo principal ("Ao executar").
    pub actions: Vec<Action>,
    /// Rodam depois do grupo principal se ele falhou ("Em caso de falha").
    #[serde(default)]
    pub on_failure: Vec<Action>,
    /// Rodam depois do grupo principal se ele terminou com sucesso ("Em caso de sucesso").
    #[serde(default)]
    pub on_success: Vec<Action>,
    /// Rodam quando este run deu certo e o run anterior terminado do pipeline tinha falhado
    /// ("Voltou ao normal"). Rodam depois de on_success.
    #[serde(default)]
    pub on_recovery: Vec<Action>,
    /// Rodam quando o run e cancelado ("Ao cancelar"), inclusive ao rejeitar uma aprovacao.
    #[serde(default)]
    pub on_cancel: Vec<Action>,
    /// Rodam uma vez por execução, antes da primeira espera por aprovação.
    #[serde(default)]
    pub on_waiting: Vec<Action>,
    /// Rodam no fim quando o run terminou com sucesso, mas alguma acao falhou com continue_on_error
    /// ("Ao ignorar erro"). Rodam depois de on_success/on_recovery.
    #[serde(default)]
    pub on_suppressed: Vec<Action>,
    /// Endereco do site publicado (botao "Abrir site", DEPLOYER_SITE_URL). So http/https.
    #[serde(default)]
    pub site_url: Option<String>,
    /// Pipeline desligado: webhook e agendamento ignoram; executar/rodar de novo -> 409.
    #[serde(default)]
    pub disabled: bool,
    /// Executar manualmente exige comentario (DEPLOYER_RUN_COMMENT).
    #[serde(default)]
    pub require_comment: bool,
    /// Fila esperta: um run novo de push/agendamento pula os runs de push/agendamento ainda na fila
    /// (nunca manual nem retry). Desligada em pipelines antigos.
    #[serde(default)]
    pub skip_queued: bool,
    /// Agendamento: cron de 5 campos (minuto hora dia mes dia-da-semana), hora local do servidor.
    #[serde(default)]
    pub schedule: Option<String>,
    /// Calculado pela API (nao gravado): proxima execucao agendada, ISO 8601 com fuso do servidor.
    #[serde(default)]
    pub next_run_at: Option<String>,
    /// Tempo limite do run inteiro em segundos (alem do limite de cada acao). None = sem limite.
    /// A espera por aprovacao e os grupos Em caso de falha e Ao cancelar nao contam.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Limite de falhas seguidas para pausar push e agendamento (0 = desligado).
    #[serde(default)]
    pub pause_after_failures: u32,
    /// Quando o disparo automatico foi pausado (None = nao pausado).
    #[serde(default)]
    pub paused_at: Option<String>,
    /// Run cuja falha pausou o pipeline.
    #[serde(default)]
    pub paused_run_id: Option<Id>,
    /// Numero desse run, para a tela.
    #[serde(default)]
    pub paused_run_number: Option<i64>,
    /// Falhas seguidas contadas quando pausou.
    #[serde(default)]
    pub paused_failures: Option<u32>,
    /// Falhas seguidas na ordem de termino (zera com sucesso ou Retomar).
    #[serde(skip)]
    pub consecutive_failures: u32,
    /// Chave aleatoria da URL publica do badge (GET /badges/{badge_key}.svg). So vai para quem gerencia.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Nivel padrao ou excecao individual para membros de um projeto.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberAccess {
    #[default]
    Run,
    View,
    None,
}

impl MemberAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::View => "view",
            Self::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "run" => Some(Self::Run),
            "view" => Some(Self::View),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Acesso efetivo mostrado ao usuario atual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineAccess {
    Manage,
    Run,
    View,
    None,
}

/// Dados para criar/editar um pipeline (sem id e datas).
/// Campos do pacote 1 (`site_url` ... `schedule`): ausente (None) = mantem o valor gravado ao editar
/// (padrao ao criar); texto vazio = apaga.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PipelineInput {
    /// Obrigatorio na API: o projeto precisa existir (senao 400).
    #[serde(default)]
    pub project_id: Id,
    pub name: String,
    pub branch: String,
    pub trigger: TriggerMode,
    pub workdir: String,
    #[serde(default)]
    pub env: Vec<EnvVar>,
    pub actions: Vec<Action>,
    #[serde(default)]
    pub on_failure: Vec<Action>,
    #[serde(default)]
    pub on_success: Vec<Action>,
    #[serde(default)]
    pub on_recovery: Vec<Action>,
    #[serde(default)]
    pub on_cancel: Vec<Action>,
    #[serde(default)]
    pub on_waiting: Vec<Action>,
    /// Rodam no fim quando o run terminou com sucesso, mas alguma acao falhou com continue_on_error
    /// ("Ao ignorar erro"). Rodam depois de on_success/on_recovery.
    #[serde(default)]
    pub on_suppressed: Vec<Action>,
    #[serde(default)]
    pub site_url: Option<String>,
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub require_comment: Option<bool>,
    #[serde(default)]
    pub skip_queued: Option<bool>,
    #[serde(default)]
    pub schedule: Option<String>,
    /// Tempo limite do run inteiro. None = mantem o gravado (sem limite ao criar); Some(0) = remove;
    /// Some(n) = n segundos.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// None mantem o valor gravado ao editar (0 ao criar).
    #[serde(default)]
    pub pause_after_failures: Option<u32>,
}

/// Grupo de acoes a que um passo pertence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepGroup {
    #[default]
    Main,
    OnFailure,
    OnSuccess,
    OnRecovery,
    OnCancel,
    OnWaiting,
    OnSuppressed,
}

impl StepGroup {
    pub fn as_str(self) -> &'static str {
        match self {
            StepGroup::Main => "main",
            StepGroup::OnFailure => "on_failure",
            StepGroup::OnSuccess => "on_success",
            StepGroup::OnRecovery => "on_recovery",
            StepGroup::OnCancel => "on_cancel",
            StepGroup::OnWaiting => "on_waiting",
            StepGroup::OnSuppressed => "on_suppressed",
        }
    }
    /// Nome do grupo como aparece na interface.
    pub fn label(self) -> &'static str {
        match self {
            StepGroup::Main => "Ao executar",
            StepGroup::OnFailure => "Em caso de falha",
            StepGroup::OnSuccess => "Em caso de sucesso",
            StepGroup::OnRecovery => "Voltou ao normal",
            StepGroup::OnCancel => "Ao cancelar",
            StepGroup::OnWaiting => "Aguardando aprovação",
            StepGroup::OnSuppressed => "Ao ignorar erro",
        }
    }
    pub fn parse(s: &str) -> Option<StepGroup> {
        Some(match s {
            "main" => StepGroup::Main,
            "on_failure" => StepGroup::OnFailure,
            "on_success" => StepGroup::OnSuccess,
            "on_recovery" => StepGroup::OnRecovery,
            "on_cancel" => StepGroup::OnCancel,
            "on_waiting" => StepGroup::OnWaiting,
            "on_suppressed" => StepGroup::OnSuppressed,
            _ => return None,
        })
    }
}

impl Pipeline {
    /// O branch do push ou da execucao casa com o branch do pipeline.
    pub fn branch_matches(&self, branch: &str) -> bool {
        branch::matches(&self.branch, branch)
    }

    /// O branch do pipeline e padrao ou lista.
    pub fn has_branch_pattern(&self) -> bool {
        branch::is_pattern(&self.branch)
    }

    /// Todas as acoes na ordem dos passos de uma execucao. on_waiting e on_suppressed
    /// ficam no fim para preservar os indices existentes de RunStep/LogLine.
    pub fn all_steps(&self) -> Vec<(StepGroup, &Action)> {
        let groups = [
            (StepGroup::Main, &self.actions),
            (StepGroup::OnFailure, &self.on_failure),
            (StepGroup::OnSuccess, &self.on_success),
            (StepGroup::OnRecovery, &self.on_recovery),
            (StepGroup::OnCancel, &self.on_cancel),
            (StepGroup::OnWaiting, &self.on_waiting),
            (StepGroup::OnSuppressed, &self.on_suppressed),
        ];
        groups
            .into_iter()
            .flat_map(|(group, list)| list.iter().map(move |a| (group, a)))
            .collect()
    }

    /// Faixa de indices (em `all_steps`) de cada grupo.
    pub fn group_range(&self, group: StepGroup) -> std::ops::Range<usize> {
        let lens = [
            self.actions.len(),
            self.on_failure.len(),
            self.on_success.len(),
            self.on_recovery.len(),
            self.on_cancel.len(),
            self.on_waiting.len(),
            self.on_suppressed.len(),
        ];
        let i = group as usize;
        let start: usize = lens[..i].iter().sum();
        start..start + lens[i]
    }
}
