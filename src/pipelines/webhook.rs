//! Webhook de push por projeto (`POST /hooks/{webhook_key}`, com o segredo do projeto). Aceita os
//! formatos do GitHub, do GitLab e do Gitea (e dos compativeis Forgejo e Gogs): reconhece o provedor
//! pelos cabecalhos, autentica a entrega e dispara os pipelines "Ao fazer push" do branch.
//!
//! - GitHub, Gitea, Forgejo, Gogs: HMAC-SHA256 hex do corpo em `X-Hub-Signature-256` (`sha256=...`),
//!   `X-Gitea-Signature`, `X-Forgejo-Signature` ou `X-Gogs-Signature`; evento `push`.
//! - GitLab: o proprio segredo em `X-Gitlab-Token`; evento `Push Hook`.
//!
//! Todo push autenticado e valido entra na linha do tempo do projeto (`activity`), com os pipelines
//! disparados ou o motivo de nada ter sido disparado. O que nao passa da autenticacao nao e gravado.

use crate::activity::{PipelineSkip, PushActivity, PushPipeline, PushReason};
use crate::infra::Id;
use crate::infra::events::Event;
use crate::infra::http::{ApiError, ApiResult, AppState};
use crate::pipelines::TriggerMode;
use crate::projects::Project;
use crate::runs::runner::TriggerInfo;
use crate::users::session::tokens_match;
use anyhow::Result;
use axum::Json;
use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;

/// Mesmo limite padrao do axum para corpos lidos de uma vez.
const MAX_BODY: usize = 2 * 1024 * 1024;

pub(crate) fn verify_signature(secret: &str, body: &[u8], sig_hex: &str) -> bool {
    let Ok(signature) = hex::decode(sig_hex) else {
        return false;
    };
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(body);
    mac.verify_slice(&signature).is_ok()
}

struct PushInfo {
    repository: Option<String>,
    /// Ref completo do push (`refs/heads/...`, `refs/tags/...`).
    git_ref: String,
    /// O push apaga o ref (`deleted` ou `after` zerado).
    deleted: bool,
    /// None para tag ou push que apaga o branch: nao dispara nada.
    branch: Option<String>,
    commit: String,
    commit_message: Option<String>,
    triggered_by: Option<String>,
}

/// Campos de push dos tres formatos; cada provedor preenche os seus.
#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    git_ref: String,
    #[serde(default)]
    after: Option<String>,
    /// GitHub: true quando o push apaga o branch.
    #[serde(default)]
    deleted: bool,
    /// GitHub e Gitea.
    head_commit: Option<PushCommit>,
    /// GitLab (e os demais): commits do push.
    #[serde(default)]
    commits: Vec<PushCommit>,
    /// GitHub (`name`) e Gitea (`login`, `username`).
    pusher: Option<PushUser>,
    /// GitHub e Gitea: conta que disparou o evento.
    sender: Option<PushUser>,
    /// GitLab.
    user_username: Option<String>,
    /// GitHub e Gitea: `full_name` ("dono/nome").
    repository: Option<PushRepository>,
    /// GitLab: `path_with_namespace` ("grupo/projeto").
    project: Option<PushProject>,
}

#[derive(Deserialize)]
struct PushRepository {
    full_name: Option<String>,
}

#[derive(Deserialize)]
struct PushProject {
    path_with_namespace: Option<String>,
}

#[derive(Deserialize)]
struct PushCommit {
    id: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct PushUser {
    login: Option<String>,
    username: Option<String>,
    name: Option<String>,
}

fn parse_push(body: &[u8]) -> Result<PushInfo> {
    let payload: PushPayload = serde_json::from_slice(body)?;
    let deleted = payload.deleted
        || payload
            .after
            .as_deref()
            .is_some_and(|after| !after.is_empty() && after.bytes().all(|byte| byte == b'0'));
    let branch = payload
        .git_ref
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty() && !deleted)
        .map(str::to_owned);
    let commit = match (branch.as_ref(), payload.after.as_deref()) {
        (_, Some(after)) => after.chars().take(8).collect(),
        (None, None) => String::new(),
        (Some(_), None) => anyhow::bail!("campo after ausente"),
    };
    // GitHub e Gitea mandam o ultimo commit em head_commit; o GitLab so na lista (o de `after`).
    let after = payload.after.as_deref();
    let commit_message = payload
        .head_commit
        .or_else(|| {
            let position = payload
                .commits
                .iter()
                .position(|commit| commit.id.as_deref().is_some_and(|id| Some(id) == after));
            match position {
                Some(index) => Some(payload.commits.into_iter().nth(index)?),
                None => payload.commits.into_iter().last(),
            }
        })
        .and_then(|commit| commit.message)
        .and_then(|message| message.lines().next().map(str::to_owned));
    let filled = |value: Option<String>| value.filter(|value| !value.is_empty());
    let (pusher_login, pusher_username, pusher_name) = payload
        .pusher
        .map(|user| (user.login, user.username, user.name))
        .unwrap_or_default();
    let triggered_by = filled(pusher_login)
        .or_else(|| filled(pusher_username))
        .or_else(|| filled(payload.user_username))
        .or_else(|| filled(payload.sender.and_then(|user| user.login)))
        .or_else(|| filled(pusher_name));
    let repository = payload
        .repository
        .and_then(|repo| repo.full_name)
        .or_else(|| {
            payload
                .project
                .and_then(|project| project.path_with_namespace)
        });
    Ok(PushInfo {
        repository,
        git_ref: payload.git_ref,
        deleted,
        branch,
        commit,
        commit_message,
        triggered_by,
    })
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// GitLab manda o segredo em `X-Gitlab-Token`; os demais assinam o corpo com HMAC-SHA256.
fn authenticate(secret: &str, headers: &HeaderMap, body: &[u8]) -> ApiResult<()> {
    let valid = if headers.contains_key("x-gitlab-event") || headers.contains_key("x-gitlab-token")
    {
        header(headers, "x-gitlab-token").is_some_and(|token| tokens_match(secret, token))
    } else {
        header(headers, "x-hub-signature-256")
            .and_then(|value| value.strip_prefix("sha256="))
            .or_else(|| header(headers, "x-gitea-signature"))
            .or_else(|| header(headers, "x-forgejo-signature"))
            .or_else(|| header(headers, "x-gogs-signature"))
            .is_some_and(|signature| verify_signature(secret, body, signature))
    };
    if valid {
        Ok(())
    } else {
        Err(ApiError::unauthorized())
    }
}

/// Eventos que nao sao push (ex.: o `ping` do GitHub ao criar o webhook) sao ignorados com 200.
/// Sem cabecalho de evento, o corpo e lido como push.
fn is_push(headers: &HeaderMap) -> bool {
    [
        "x-github-event",
        "x-gitea-event",
        "x-forgejo-event",
        "x-gogs-event",
        "x-gitlab-event",
    ]
    .iter()
    .find_map(|name| header(headers, name))
    .is_none_or(|event| event == "push" || event == "Push Hook")
}

/// Tipo e nome do ref para a linha do tempo: branch, tag ou outro (com o ref completo).
fn ref_parts(git_ref: &str) -> (&'static str, String) {
    if let Some(branch) = git_ref.strip_prefix("refs/heads/") {
        ("branch", branch.to_owned())
    } else if let Some(tag) = git_ref.strip_prefix("refs/tags/") {
        ("tag", tag.to_owned())
    } else {
        ("other", git_ref.to_owned())
    }
}

/// Registro do push na linha do tempo, ainda sem `reason` e sem `pipelines`.
fn push_activity(push: &PushInfo) -> PushActivity {
    let (ref_type, ref_name) = ref_parts(&push.git_ref);
    PushActivity {
        repository: push.repository.clone(),
        ref_type: ref_type.to_owned(),
        ref_name,
        // Push que apaga o ref traz `after` zerado: nao e um commit de verdade.
        commit: Some(push.commit.clone()).filter(|commit| !commit.is_empty() && !push.deleted),
        commit_message: push.commit_message.clone(),
        triggered_by: push.triggered_by.clone(),
        reason: None,
        pipelines: Vec::new(),
    }
}

/// Motivo de um push sem branch (tag, branch apagado ou outro ref).
fn no_branch_reason(push: &PushInfo, activity: &PushActivity) -> PushReason {
    match activity.ref_type.as_str() {
        "tag" => PushReason::Tag,
        "branch" if push.deleted => PushReason::BranchDeleted,
        _ => PushReason::OtherRef,
    }
}

/// Grava o push na linha do tempo e avisa os administradores. Nunca derruba o webhook.
fn record_push(state: &AppState, project_id: Id, push: &PushActivity) {
    match state.db.record_push(project_id, push) {
        Ok(_) => state.events.publish(Event::ActivityAdded { project_id }),
        Err(error) => {
            tracing::warn!(project_id, %error, "falha ao registrar o push na atividade");
        }
    }
}

const INVALID_BRANCH: &str = "Branch do push com caracteres não permitidos: use só letras, números, \
     '.', '_', '/' e '-' (sem '-' no início, '..', '//' ou '/' no fim, até 255 caracteres). Nenhum pipeline \
     foi disparado.";

/// Corta textos longos vindos do push (ex.: nome de branch recusado) antes de gravar na linha do tempo.
fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn repo_matches(project: &Project, push: &PushInfo) -> bool {
    project.repo.as_deref().is_none_or(|repo| {
        repo.is_empty()
            || push
                .repository
                .as_deref()
                .is_some_and(|name| repo.eq_ignore_ascii_case(name))
    })
}

/// `POST /hooks/{webhook_key}`: autentica com o segredo do projeto dono da chave e dispara os
/// pipelines "Ao fazer push" ligados desse projeto no branch do push. Chave fora do formato ou
/// desconhecida responde 404 antes de ler o corpo. Push de outro repositorio (quando o projeto
/// define `repo`) responde 400 para aparecer como falha nas entregas do provedor.
/// Depois de autenticado e lido, o push vai para a linha do tempo do projeto com o resultado
/// (pipelines disparados, desligados e pausados, ou o motivo); a resposta continua sendo so a
/// lista dos runs criados.
pub(crate) async fn project_webhook(
    State(state): State<AppState>,
    key: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let not_found = || ApiError::not_found("webhook nao encontrado");
    let Path(key) = key.map_err(|_| not_found())?;
    if !crate::infra::is_random_key(&key) {
        return Err(not_found());
    }
    let project = state
        .db
        .get_project_by_webhook_key(&key)?
        .ok_or_else(not_found)?;
    let Some(secret) = project.webhook_secret.as_deref() else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Webhook do projeto desligado: gere o segredo em Configurações do projeto → Webhook"
                .into(),
        ));
    };
    // O corpo so e lido depois de achar o projeto pela chave e confirmar que ele tem segredo.
    let body = axum::body::to_bytes(body, MAX_BODY).await.map_err(|_| {
        ApiError::bad_request("nao foi possivel ler o corpo do webhook (limite de 2 MB)")
    })?;
    authenticate(secret, &headers, &body)?;
    if !is_push(&headers) {
        return Ok(Json(json!({ "ignored": true, "runs": [] })).into_response());
    }
    let push = parse_push(&body).map_err(|error| ApiError::bad_request(&error.to_string()))?;
    let mut activity = push_activity(&push);
    if !repo_matches(&project, &push) {
        activity.reason = Some(PushReason::OtherRepo);
        record_push(&state, project.id, &activity);
        return Err(ApiError::bad_request(&format!(
            "push do repositorio {}, mas o projeto {} espera {}",
            push.repository.as_deref().unwrap_or("(sem nome)"),
            project.name,
            project.repo.as_deref().unwrap_or_default(),
        )));
    }
    let Some(branch) = &push.branch else {
        activity.reason = Some(no_branch_reason(&push, &activity));
        record_push(&state, project.id, &activity);
        return Ok(Json(Vec::<crate::runs::Run>::new()).into_response());
    };
    // O branch vira DEPLOYER_BRANCH: fora do conjunto seguro nao dispara nada.
    if super::branch::validate_name(branch).is_err() {
        activity.reason = Some(PushReason::InvalidBranch);
        activity.ref_name = shorten(&activity.ref_name, 255);
        record_push(&state, project.id, &activity);
        return Err(ApiError::bad_request(INVALID_BRANCH));
    }
    let mut runs = Vec::new();
    // Desligados e pausados entram no laco (sem disparar) para aparecer na linha do tempo.
    for pipeline in state
        .db
        .list_pipelines(false)?
        .into_iter()
        .filter(|pipeline| {
            pipeline.project_id == project.id
                && pipeline.trigger == TriggerMode::OnPush
                && pipeline.branch_matches(branch)
        })
    {
        let mut item = PushPipeline {
            pipeline_id: pipeline.id,
            name: pipeline.name.clone(),
            run_id: None,
            run_number: None,
            skipped: None,
        };
        if pipeline.disabled {
            item.skipped = Some(PipelineSkip::Disabled);
        } else if pipeline.paused_at.is_some() {
            item.skipped = Some(PipelineSkip::Paused);
        } else {
            let pipeline_id = pipeline.id;
            let started = state
                .runner
                .start_on_push(
                    pipeline,
                    TriggerInfo {
                        trigger: "push".into(),
                        triggered_by: push.triggered_by.clone(),
                        commit: Some(push.commit.clone()),
                        commit_message: push.commit_message.clone(),
                        branch: Some(branch.clone()),
                        ..Default::default()
                    },
                )
                .await?;
            match started {
                Some(run) => {
                    item.run_id = Some(run.id);
                    item.run_number = Some(run.number);
                    runs.push(run);
                }
                // Desligado ou pausado entre a listagem e a admissao do runner.
                None => item.skipped = Some(current_skip(&state, pipeline_id)),
            }
        }
        activity.pipelines.push(item);
    }
    activity.reason = if activity.pipelines.is_empty() {
        Some(PushReason::NoPipeline)
    } else if activity.pipelines.iter().all(|item| item.run_id.is_none()) {
        Some(PushReason::AllOff)
    } else {
        None
    };
    record_push(&state, project.id, &activity);
    Ok(Json(runs).into_response())
}

/// Por que o runner recusou o disparo automatico agora (lido do banco; sem o pipeline, pausado).
fn current_skip(state: &AppState, pipeline_id: Id) -> PipelineSkip {
    match state.db.get_pipeline(pipeline_id, true) {
        Ok(Some(pipeline)) if pipeline.disabled => PipelineSkip::Disabled,
        _ => PipelineSkip::Paused,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Push no formato do Gitea (GitHub e igual, com `pusher.name` no lugar de `login`).
    pub(crate) const PUSH: &str = r#"{
        "ref": "refs/heads/develop",
        "after": "1234567890abcdef",
        "head_commit": {"message": "Primeira linha\nSegunda linha"},
        "pusher": {"login": "dev"},
        "repository": {"full_name": "Equipe/Deploy"}
    }"#;

    /// Push no formato do GitLab: sem head_commit, commits em lista e projeto em `project`.
    pub(crate) const GITLAB_PUSH: &str = r#"{
        "object_kind": "push",
        "ref": "refs/heads/develop",
        "before": "0000000000000000000000000000000000000001",
        "after": "abcdef0123456789",
        "user_username": "dev-gitlab",
        "project": {"path_with_namespace": "equipe/deploy"},
        "repository": {"name": "deploy"},
        "commits": [
            {"id": "abcdef0123456789", "message": "Ultimo commit\ncorpo"},
            {"id": "1111111111111111", "message": "Commit anterior"}
        ]
    }"#;

    pub(crate) fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn separa_tipo_e_nome_do_ref() {
        assert_eq!(
            ref_parts("refs/heads/feature/x"),
            ("branch", "feature/x".to_owned())
        );
        assert_eq!(ref_parts("refs/tags/v1.2"), ("tag", "v1.2".to_owned()));
        assert_eq!(
            ref_parts("refs/pull/1/head"),
            ("other", "refs/pull/1/head".to_owned())
        );
    }

    #[test]
    fn shorten_corta_por_caractere() {
        assert_eq!(shorten("main", 255), "main");
        assert_eq!(shorten("ação-longa", 4), "ação…");
        assert_eq!(
            shorten(&"x".repeat(300), 255),
            format!("{}…", "x".repeat(255))
        );
    }

    #[test]
    fn checks_signatures() {
        let signature = sign("wh", PUSH.as_bytes());
        assert!(verify_signature("wh", PUSH.as_bytes(), &signature));
        assert!(!verify_signature("outro", PUSH.as_bytes(), &signature));
        assert!(!verify_signature("wh", PUSH.as_bytes(), "hex invalido"));
    }

    #[test]
    fn authenticates_each_provider() {
        let body = PUSH.as_bytes();
        let signature = sign("segredo", body);
        let headers = |pairs: &[(&'static str, String)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, value.parse().unwrap());
            }
            headers
        };
        let ok = |pairs: &[(&'static str, String)]| {
            authenticate("segredo", &headers(pairs), body).is_ok()
        };
        assert!(ok(&[(
            "x-hub-signature-256",
            format!("sha256={signature}")
        )]));
        assert!(ok(&[("x-gitea-signature", signature.clone())]));
        assert!(ok(&[("x-forgejo-signature", signature.clone())]));
        assert!(ok(&[("x-gogs-signature", signature.clone())]));
        assert!(ok(&[
            ("x-gitlab-event", "Push Hook".into()),
            ("x-gitlab-token", "segredo".into())
        ]));
        // Sem o prefixo do GitHub, assinatura errada, token errado ou nada: 401.
        assert!(!ok(&[("x-hub-signature-256", signature.clone())]));
        assert!(!ok(&[("x-gitea-signature", sign("outro", body))]));
        assert!(!ok(&[
            ("x-gitlab-event", "Push Hook".into()),
            ("x-gitlab-token", "outro".into())
        ]));
        // Com cabecalho do GitLab, uma assinatura HMAC nao substitui o token.
        assert!(!ok(&[
            ("x-gitlab-event", "Push Hook".into()),
            ("x-gitea-signature", signature)
        ]));
        assert!(!ok(&[]));
    }

    #[test]
    fn recognizes_push_events() {
        let headers = |name: &'static str, value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            headers
        };
        assert!(is_push(&HeaderMap::new()));
        assert!(is_push(&headers("x-github-event", "push")));
        assert!(is_push(&headers("x-gitea-event", "push")));
        assert!(is_push(&headers("x-gitlab-event", "Push Hook")));
        assert!(!is_push(&headers("x-github-event", "ping")));
        assert!(!is_push(&headers("x-gitea-event", "issues")));
        assert!(!is_push(&headers("x-gitlab-event", "Tag Push Hook")));
    }

    #[test]
    fn parses_push_from_each_provider() {
        let push = parse_push(PUSH.as_bytes()).unwrap();
        assert_eq!(push.branch.as_deref(), Some("develop"));
        assert_eq!(push.commit, "12345678");
        assert_eq!(push.commit_message.as_deref(), Some("Primeira linha"));
        assert_eq!(push.triggered_by.as_deref(), Some("dev"));
        assert_eq!(push.repository.as_deref(), Some("Equipe/Deploy"));

        let github = parse_push(
            br#"{"ref":"refs/heads/main","after":"cafe0000cafe","deleted":false,
                "head_commit":{"message":"Do GitHub"},"pusher":{"name":"octo","email":"o@x"},
                "sender":{"login":"octo-sender"},"repository":{"full_name":"org/app"}}"#,
        )
        .unwrap();
        assert_eq!(github.branch.as_deref(), Some("main"));
        assert_eq!(github.commit_message.as_deref(), Some("Do GitHub"));
        assert_eq!(github.triggered_by.as_deref(), Some("octo-sender"));
        assert_eq!(github.repository.as_deref(), Some("org/app"));

        let gitlab = parse_push(GITLAB_PUSH.as_bytes()).unwrap();
        assert_eq!(gitlab.branch.as_deref(), Some("develop"));
        assert_eq!(gitlab.commit, "abcdef01");
        assert_eq!(gitlab.commit_message.as_deref(), Some("Ultimo commit"));
        assert_eq!(gitlab.triggered_by.as_deref(), Some("dev-gitlab"));
        assert_eq!(gitlab.repository.as_deref(), Some("equipe/deploy"));

        // Push que apaga o branch (after zerado ou deleted) e tag nao disparam nada.
        let deleted = parse_push(
            br#"{"ref":"refs/heads/develop","after":"0000000000000000000000000000000000000000"}"#,
        )
        .unwrap();
        assert_eq!(deleted.branch, None);
        let deleted =
            parse_push(br#"{"ref":"refs/heads/develop","after":"abc","deleted":true}"#).unwrap();
        assert_eq!(deleted.branch, None);
        let push = parse_push(br#"{"ref":"refs/tags/v1","pusher":{"username":"dev"}}"#).unwrap();
        assert_eq!(push.branch, None);
        assert_eq!(push.triggered_by.as_deref(), Some("dev"));
        assert!(parse_push(b"{").is_err());
    }
}
