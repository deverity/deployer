//! Barramento de eventos em tempo real (runner -> interface via SSE).

use crate::infra::Id;
use crate::runs::{LogLine, Run, Status};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// Eventos em tempo real enviados a interface por SSE (`GET /api/events`).
// A variante RunCreated carrega o Run inteiro; os eventos passam por um canal broadcast e
// boxar so essa variante espalharia mudancas por todos os pontos que publicam/leem o evento.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunCreated {
        run: Run,
    },
    RunStatus {
        run_id: Id,
        pipeline_id: Id,
        status: Status,
    },
    StepStatus {
        run_id: Id,
        step: usize,
        status: Status,
        exit_code: Option<i32>,
    },
    Log {
        line: LogLine,
    },
    PipelineChanged {
        pipeline_id: Id,
    },
    /// O changeset do run foi (re)calculado; a interface busca em `GET /api/runs/{id}/changes`.
    RunChanges {
        run_id: Id,
    },
    /// Novo registro na linha do tempo do projeto (push recebido). So administradores recebem.
    ActivityAdded {
        project_id: Id,
    },
}

// ---------------------------------------------------------------- projetos e usuarios

#[derive(Clone)]
pub struct Events {
    tx: broadcast::Sender<Event>,
}

impl Events {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(4096);
        Self { tx }
    }

    /// Publica um evento. Sem ninguem ouvindo, o evento e descartado (o banco guarda o historico).
    pub fn publish(&self, ev: Event) {
        let _ = self.tx.send(ev);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}
