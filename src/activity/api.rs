//! Rota da linha do tempo do projeto.
//!
//! GET /api/projects/{id}/activity?before={id}&limit={n}&kind={push|run} -> ActivityPage
//! - projeto via `visible_project` (404 para quem esta fora);
//! - `limit` padrao 50, entre 1 e 200; `kind` ausente = tudo;
//! - membro so ve execucoes de pipelines que ve e pushes com algum pipeline visivel (pushes sem
//!   pipeline aparecem para todos os membros do projeto).

use crate::activity::store::{ActivityRow, RowEntry};
use crate::activity::{ActivityItem, ActivityKind, ActivityPage, PushOutcome};
use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::http::{ApiResult, AppState};
use crate::pipelines::api::can_see_pipeline;
use crate::projects::api::visible_project;
use crate::users::{Role, User};
use anyhow::Result;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/projects/{id}/activity", get(project_activity))
}

#[derive(Deserialize)]
struct ActivityQuery {
    before: Option<Id>,
    limit: Option<usize>,
    kind: Option<ActivityKind>,
}

/// O que o usuario pode ver, calculado uma vez por requisicao.
struct Visibility {
    /// Nome atual de cada pipeline existente (itens de push mostram o nome atual).
    names: HashMap<Id, String>,
    /// None = administrador (ve tudo); Some = pipelines do projeto que o membro ve.
    visible: Option<HashSet<Id>>,
}

impl Visibility {
    fn sees(&self, pipeline_id: Id) -> bool {
        self.visible
            .as_ref()
            .is_none_or(|visible| visible.contains(&pipeline_id))
    }

    /// Aplica as regras de permissao a uma linha; None = some para este usuario.
    fn item(&self, row: ActivityRow) -> Option<ActivityItem> {
        match row.entry {
            RowEntry::Unreadable => None,
            RowEntry::Run(run) => self.sees(run.pipeline_id).then_some(ActivityItem::Run {
                id: row.id,
                created_at: row.created_at,
                run,
            }),
            RowEntry::Push(mut push) => {
                let had_pipelines = !push.pipelines.is_empty();
                push.pipelines.retain(|item| self.sees(item.pipeline_id));
                push.pipelines.retain_mut(|item| {
                    let Some(name) = self.names.get(&item.pipeline_id) else {
                        return false;
                    };
                    item.name.clone_from(name);
                    true
                });
                if had_pipelines && push.pipelines.is_empty() && self.visible.is_some() {
                    return None;
                }
                let outcome = if push.pipelines.iter().any(|item| item.run_id.is_some()) {
                    PushOutcome::Triggered
                } else {
                    PushOutcome::Ignored
                };
                Some(ActivityItem::Push {
                    id: row.id,
                    created_at: row.created_at,
                    push,
                    outcome,
                })
            }
        }
    }
}

async fn project_activity(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    id: Result<Path<Id>, PathRejection>,
    query: Result<Query<ActivityQuery>, QueryRejection>,
) -> ApiResult<Json<ActivityPage>> {
    let Path(id) = id?;
    let project = visible_project(&state.db, &user, id)?;
    let Query(query) = query?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let visibility = visibility(&state.db, &user, project.id)?;
    Ok(Json(page(
        &state.db,
        project.id,
        query.before,
        limit,
        query.kind,
        &visibility,
    )?))
}

fn visibility(db: &Db, user: &User, project_id: Id) -> ApiResult<Visibility> {
    let pipelines = db.list_pipelines(true)?;
    let visible = if user.role == Role::Admin {
        None
    } else {
        let mut visible = HashSet::new();
        for pipeline in pipelines.iter().filter(|p| p.project_id == project_id) {
            if can_see_pipeline(db, user, pipeline)? {
                visible.insert(pipeline.id);
            }
        }
        Some(visible)
    };
    let names = pipelines
        .into_iter()
        .map(|pipeline| (pipeline.id, pipeline.name))
        .collect();
    Ok(Visibility { names, visible })
}

/// Le blocos de `limit` linhas fisicas a partir de `before` e filtra ate juntar `limit` itens.
/// Linhas ilegiveis ou filtradas nao encerram a paginacao: so um bloco menor que o pedido encerra.
fn page(
    db: &Db,
    project_id: Id,
    before: Option<Id>,
    limit: usize,
    kind: Option<ActivityKind>,
    visibility: &Visibility,
) -> Result<ActivityPage> {
    let mut items = Vec::with_capacity(limit);
    let mut cursor = before;
    loop {
        let rows = db.list_activity(project_id, cursor, limit, kind)?;
        let full = rows.len() == limit;
        for row in rows {
            cursor = Some(row.id);
            if let Some(item) = visibility.item(row) {
                items.push(item);
                if items.len() == limit {
                    let next_before = items.last().map(ActivityItem::id);
                    return Ok(ActivityPage { items, next_before });
                }
            }
        }
        if !full {
            return Ok(ActivityPage {
                items,
                next_before: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::PushActivity;
    use crate::infra::db::test_support::*;

    fn push(ref_name: &str) -> PushActivity {
        PushActivity {
            repository: Some("minha-org/loja".into()),
            ref_type: "tag".into(),
            ref_name: ref_name.into(),
            commit: None,
            commit_message: None,
            triggered_by: Some("deploy".into()),
            reason: Some(crate::activity::PushReason::Tag),
            pipelines: vec![],
        }
    }

    #[test]
    fn linha_ilegivel_nao_encerra_a_paginacao() {
        let db = test_db();
        let loja = db
            .create_project(&project_input("Loja", vec![]))
            .unwrap()
            .id;
        let ids: Vec<Id> = (0..5)
            .map(|index| db.record_push(loja, &push(&format!("v{index}"))).unwrap())
            .collect();
        db.lock()
            .unwrap()
            .execute("UPDATE activity SET push = '{' WHERE id = ?1", [ids[2]])
            .unwrap();
        let admin = Visibility {
            names: HashMap::new(),
            visible: None,
        };

        let mut seen = Vec::new();
        let mut before = None;
        for _ in 0..10 {
            let page = page(&db, loja, before, 2, None, &admin).unwrap();
            assert!(page.items.len() <= 2);
            seen.extend(page.items.iter().map(ActivityItem::id));
            before = page.next_before;
            if before.is_none() {
                break;
            }
        }
        assert_eq!(before, None, "a paginacao precisa terminar");
        assert_eq!(seen, vec![ids[4], ids[3], ids[1], ids[0]]);
    }
}
