//! Linha do tempo do projeto: pushes recebidos pelo webhook e execucoes dos pipelines.

pub mod api;
pub mod store;

use crate::infra::Id;
use crate::runs::Status;
use serde::{Deserialize, Serialize};

/// Maximo de registros guardados por projeto (pushes e execucoes juntos).
pub const MAX_PER_PROJECT: i64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Push,
    Run,
}

impl ActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActivityKind::Push => "push",
            ActivityKind::Run => "run",
        }
    }
}

/// Por que o push nao disparou nada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushReason {
    OtherRepo,
    Tag,
    BranchDeleted,
    OtherRef,
    NoPipeline,
    AllOff,
    /// Branch com caractere fora do conjunto seguro (ver pipelines::branch::validate_name): nada dispara.
    InvalidBranch,
}

/// Por que um pipeline do branch ficou de fora.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineSkip {
    Disabled,
    Paused,
}

/// Pipeline avaliado por um push: disparado (run_id) ou ignorado (skipped).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushPipeline {
    pub pipeline_id: Id,
    /// Nome no momento do push; a API devolve o nome atual.
    pub name: String,
    #[serde(default)]
    pub run_id: Option<Id>,
    #[serde(default)]
    pub run_number: Option<i64>,
    #[serde(default)]
    pub skipped: Option<PipelineSkip>,
}

/// Push recebido (coluna activity.push, JSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushActivity {
    pub repository: Option<String>,
    /// "branch", "tag" ou "other".
    pub ref_type: String,
    /// Nome do branch ou da tag; ref completo quando "other".
    pub ref_name: String,
    /// sha curto (8), como o webhook grava no run.
    pub commit: Option<String>,
    pub commit_message: Option<String>,
    pub triggered_by: Option<String>,
    pub reason: Option<PushReason>,
    #[serde(default)]
    pub pipelines: Vec<PushPipeline>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushOutcome {
    Triggered,
    Ignored,
}

/// Execucao como aparece na linha do tempo (sem passos; status sempre o atual).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActivityRun {
    /// Algum passo com erro ignorado (para "Sucesso com aviso").
    pub suppressed: bool,
    pub run_id: Id,
    pub pipeline_id: Id,
    pub pipeline_name: String,
    pub number: i64,
    pub status: Status,
    pub trigger: String,
    pub triggered_by: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub commit_message: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityItem {
    Push {
        id: Id,
        created_at: String,
        push: PushActivity,
        outcome: PushOutcome,
    },
    Run {
        id: Id,
        created_at: String,
        run: ActivityRun,
    },
}

impl ActivityItem {
    pub fn id(&self) -> Id {
        match self {
            ActivityItem::Push { id, .. } | ActivityItem::Run { id, .. } => *id,
        }
    }
}

/// Resposta de GET /api/projects/{id}/activity.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActivityPage {
    pub items: Vec<ActivityItem>,
    /// Passe em `before` para a proxima pagina; None = acabou.
    pub next_before: Option<Id>,
}
