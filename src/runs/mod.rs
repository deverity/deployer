//! Execucoes: fila e execucao dos passos (runner), logs e mudancas de codigo (changeset).

pub mod api;
pub mod changeset;
pub mod runner;
pub mod scheduler;
pub mod store;
pub mod targets;

use crate::infra::Id;
use crate::pipelines::StepGroup;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    /// Parado numa acao de aprovacao, esperando alguem aprovar ou rejeitar.
    Waiting,
    Success,
    Failed,
    Cancelled,
    Skipped,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Success => "success",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
            Status::Skipped => "skipped",
        }
    }
    pub fn parse(s: &str) -> Option<Status> {
        Some(match s {
            "queued" => Status::Queued,
            "running" => Status::Running,
            "waiting" => Status::Waiting,
            "success" => Status::Success,
            "failed" => Status::Failed,
            "cancelled" => Status::Cancelled,
            "skipped" => Status::Skipped,
            _ => return None,
        })
    }
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Status::Success | Status::Failed | Status::Cancelled | Status::Skipped
        )
    }
}

/// Uma execucao de pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: Id,
    pub pipeline_id: Id,
    /// Numero sequencial por pipeline (#1, #2...), como no Buddy.
    pub number: i64,
    pub status: Status,
    /// "manual", "push" ou "retry".
    pub trigger: String,
    /// Quem disparou ou autor do push, se conhecido.
    pub triggered_by: Option<String>,
    /// Commit (sha curto) e mensagem, se vier do webhook.
    pub commit: Option<String>,
    pub commit_message: Option<String>,
    /// Branch real da execucao (push, escolhido no Executar ou o do pipeline). None em runs antigos.
    #[serde(default)]
    pub branch: Option<String>,
    /// HEAD da pasta do pipeline no ultimo run com sucesso anterior (base do changeset).
    #[serde(default)]
    pub pre_commit: Option<String>,
    /// HEAD da pasta do pipeline visto por ultimo neste run (depois das acoes que mudam o codigo).
    #[serde(default)]
    pub head_commit: Option<String>,
    /// Acao de aprovacao: quem aprovou/rejeitou por ultimo (nome do usuario) e quando.
    #[serde(default)]
    pub approved_by: Option<String>,
    #[serde(default)]
    pub approved_at: Option<String>,
    /// Comentario de quem disparou (modal Executar) -> DEPLOYER_RUN_COMMENT.
    #[serde(default)]
    pub comment: Option<String>,
    /// Variaveis so deste run (sobrescrevem as do pipeline; nunca secretas).
    #[serde(default)]
    pub run_vars: Vec<RunVar>,
    /// Encerrado pela acao "Encerrar execucao" no grupo principal (nao vira base das mudancas).
    #[serde(default)]
    pub early_exit: bool,
    /// O tempo limite da execucao (Pipeline.timeout_secs) estourou e interrompeu uma acao.
    #[serde(default)]
    pub timed_out: bool,
    /// As linhas de log foram apagadas pela retencao (o run continua; a tela mostra o aviso).
    #[serde(default)]
    pub logs_pruned: bool,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
    pub steps: Vec<RunStep>,
}

/// Resultado de uma acao dentro de uma execucao.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunStep {
    /// Posicao do passo na execucao (ver `Pipeline::all_steps`): 0..n somando todos os grupos.
    pub index: usize,
    #[serde(default)]
    pub group: StepGroup,
    pub name: String,
    pub status: Status,
    /// Falhou numa acao com continue_on_error ("Erro ignorado"); o status continua failed.
    #[serde(default)]
    pub suppressed: bool,
    pub exit_code: Option<i32>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// Variavel so de um run (modal Executar). Gravada em `runs.run_vars` (JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunVar {
    pub key: String,
    pub value: String,
}

/// Corpo opcional de POST /api/pipelines/{id}/run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunInput {
    /// Branch real quando o pipeline usa padrao.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub vars: Vec<RunVar>,
}

/// Valor usado no run (aba Valores; `GET /api/runs/{id}/values`). Gravado em `runs.vals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunValue {
    pub key: String,
    /// Texto secreto vem mascarado. Arquivo e chave SSH mostram o caminho.
    pub value: String,
    pub secret: bool,
    #[serde(default, skip_serializing_if = "crate::pipelines::EnvKind::is_text")]
    pub kind: crate::pipelines::EnvKind,
    /// "pipeline" (variaveis do pipeline), "deployer" (DEPLOYER_*) ou "action" (definida por uma
    /// acao via $DEPLOYER_ENV_FILE).
    pub source: String,
}

/// Uma linha de log de uma acao.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub run_id: Id,
    pub step: usize,
    /// Numero da linha dentro do passo (0..n), para paginar e evitar duplicatas na UI.
    pub seq: i64,
    /// "out", "err" ou "sys" (mensagens do proprio deployer).
    pub stream: String,
    pub text: String,
    pub ts: String,
}

/// Mudancas de codigo de um run: commits e arquivos entre `base` e `head` na pasta do pipeline.
/// Listas limitadas (`MAX_COMMITS`, `MAX_FILES`); os totais e contadores contam tudo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Changeset {
    /// Commit de comparacao (sha completo). None = primeiro commit do repositorio.
    pub base: Option<String>,
    pub head: String,
    /// true se a base veio do ultimo run com sucesso; false = sem deploy anterior, compara com o pai do HEAD.
    pub from_previous_run: bool,
    pub commits: Vec<ChangeCommit>,
    pub total_commits: usize,
    pub files: Vec<ChangeFile>,
    pub total_files: usize,
    pub added: usize,
    pub changed: usize,
    pub deleted: usize,
    pub additions: u64,
    pub deletions: u64,
}

impl Changeset {
    pub const MAX_COMMITS: usize = 100;
    pub const MAX_FILES: usize = 500;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeCommit {
    pub sha: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeFile {
    /// Letra do git: A (adicionado), M (alterado), D (removido), R (renomeado), C (copiado), T (tipo).
    pub status: String,
    pub path: String,
    /// Caminho anterior, em renomeados e copiados.
    pub old_path: Option<String>,
    /// Linhas adicionadas/removidas. None = arquivo binario.
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}
