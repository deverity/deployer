//! Testes de integracao da API HTTP inteira (router + middleware + banco em memoria).

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::infra::http::*;
use crate::pipelines::webhook::tests::{PUSH, sign};
use crate::pipelines::{Pipeline, PipelineInput, TriggerMode};
use crate::projects::{Project, ProjectInput};
use crate::runs::Run;
use crate::runs::runner::Runner;
use crate::users::{Role, User};
use serde_json::json;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};

async fn request(addr: SocketAddr, request: &str) -> String {
    request_from(addr, request, "127.0.0.1:0".parse().unwrap()).await
}

async fn request_from(addr: SocketAddr, request: &str, source: SocketAddr) -> String {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind(source).unwrap();
    let mut stream = socket.connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
        .await
        .expect("HTTP response timeout")
        .unwrap();
    response
}

fn assert_status(response: &str, status: u16) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{response}"
    );
}

async fn serve(db: Db, token: Option<&str>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    serve_configured(db, token, false).await
}

async fn serve_configured(
    db: Db,
    token: Option<&str>,
    secure_cookie: bool,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    serve_with(db, token, secure_cookie, Default::default()).await
}

/// Servidor com configuracao propria (public_url, trusted_proxies...).
async fn serve_with(
    db: Db,
    token: Option<&str>,
    secure_cookie: bool,
    running: crate::setup::config::Effective,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let data = tempfile::tempdir().unwrap();
    let events = Events::new();
    let app = router(AppState {
        runner: Runner::new(db.clone(), events.clone()),
        db,
        events,
        token: token.map(str::to_owned),
        data_dir: data.path().to_owned(),
        setup_code: Some("ABCDEFGH2345".into()),
        running: running.into(),
    })
    .layer(axum::Extension(crate::users::session::SecureSessionCookie(
        secure_cookie,
    )));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _data = data;
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (addr, server)
}

async fn send(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> String {
    request(addr, &format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )).await
}

fn body(response: &str) -> &str {
    response.split_once("\r\n\r\n").unwrap().1
}

fn session_header(response: &str) -> String {
    let cookie = response
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap();
    assert!(cookie.contains("; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000"));
    format!("Cookie: {}\r\n", cookie.split(';').next().unwrap())
}

fn memory_db() -> Db {
    Db::open(std::path::Path::new(":memory:")).unwrap()
}

fn new_project(db: &Db, name: &str, repo: Option<&str>, members: Vec<Id>) -> Project {
    db.create_project(&ProjectInput {
        name: name.into(),
        description: String::new(),
        repo: repo.map(str::to_owned),
        members,
        webhook_secret: None,
    })
    .unwrap()
}

fn pipeline_input(project_id: Id, trigger: TriggerMode) -> PipelineInput {
    PipelineInput {
        project_id,
        name: "Deploy".into(),
        branch: "develop".into(),
        trigger,
        workdir: ".".into(),
        env: vec![crate::pipelines::EnvVar {
            key: "KEY".into(),
            value: "privado".into(),
            secret: true,
            ..Default::default()
        }],
        actions: vec![],
        on_success: vec![],
        on_recovery: vec![],
        on_cancel: vec![],
        on_failure: vec![],
        ..Default::default()
    }
}

const BEARER: &str = "Authorization: Bearer segredo\r\n";

#[tokio::test]
async fn http_env_file_kinds_validate_mask_and_export() {
    use crate::pipelines::EnvKind;
    use serde_json::Value;

    let db = memory_db();
    let project = new_project(&db, "Loja", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    let pipeline = db.create_pipeline(&input).unwrap();
    let path = format!("/api/pipelines/{}", pipeline.id);
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let decode = |response: &str| serde_json::from_str::<Value>(body(response)).unwrap();

    input.env[0].kind = EnvKind::SshKey;
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &serde_json::to_string(&input).unwrap(),
    )
    .await;
    assert_status(&response, 400);
    assert_eq!(decode(&response)["field"], "env.0.value");

    let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";
    input.env[0].value = key.into();
    input.env[0].secret = false;
    input.env[0].file_mode = Some(" 0400 ".into());
    input.env.push(crate::pipelines::EnvVar {
        key: "CONFIG".into(),
        value: "a=1\nb=2\n".into(),
        kind: EnvKind::File,
        ..Default::default()
    });
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &serde_json::to_string(&input).unwrap(),
    )
    .await;
    assert_status(&response, 200);
    let saved = db.get_pipeline(pipeline.id, false).unwrap().unwrap();
    assert!(saved.env[0].secret);
    assert_eq!(saved.env[0].value, format!("{key}\n"));
    let fetched = send(addr, "GET", &path, BEARER, "").await;
    assert_status(&fetched, 200);
    let fetched = decode(&fetched);
    assert_eq!(
        fetched["env"][0],
        json!({"key":"KEY","value":"","kind":"ssh_key","secret":true,"file_mode":"0400"})
    );

    let settings = "/api/settings/env";
    let invalid = json!({"env": [{"key":"CONFIG","value":"a=1","kind":"file","file_mode":"abc"}]});
    let response = send(addr, "PUT", settings, BEARER, &invalid.to_string()).await;
    assert_status(&response, 400);
    assert_eq!(decode(&response)["field"], "env.0.file_mode");
    let response = send(
        addr,
        "PUT",
        settings,
        BEARER,
        &json!({"env": [fetched["env"][0]]}).to_string(),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        decode(&response)["env"][0]["value"],
        crate::integrations::SECRET_MASK
    );

    let project_path = format!("/api/projects/{}", project.id);
    let update = json!({"name":"Loja","env":[fetched["env"][1]]});
    let response = send(addr, "PUT", &project_path, BEARER, &update.to_string()).await;
    assert_status(&response, 200);
    assert_eq!(decode(&response)["env"][0]["kind"], "file");

    let response = send(addr, "GET", &format!("{path}/export"), BEARER, "").await;
    assert_status(&response, 200);
    let document = decode(&response);
    assert_eq!(document["pipeline"]["env"][0], fetched["env"][0]);
    let import = json!({"project_id": project.id, "name": "Loja importada", "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &import.to_string(),
    )
    .await;
    assert_status(&response, 201);
    let imported = decode(&response);
    assert_eq!(imported["pipeline"]["env"][0], fetched["env"][0]);
    assert!(
        imported["warnings"]
            .as_array()
            .unwrap()
            .contains(&json!("Preencha o valor da variável secreta KEY"))
    );

    let run = json!({"vars":[{"key":"CONFIG","value":"outra configuração"}]});
    let response = send(
        addr,
        "POST",
        &format!("{path}/run"),
        BEARER,
        &run.to_string(),
    )
    .await;
    assert_status(&response, 400);
    assert_eq!(decode(&response)["field"], "vars.0.key");
    server.abort();
}

#[tokio::test]
async fn http_persistent_vars_rules_and_export() {
    use crate::infra::now;
    use crate::pipelines::{EnvKind, EnvVar};
    use serde_json::Value;

    let db = memory_db();
    let project = new_project(&db, "Loja", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.env = vec![EnvVar {
        key: "CONTADOR".into(),
        value: "1".into(),
        persistent: true,
        ..Default::default()
    }];
    let pipeline = db.create_pipeline(&input).unwrap();
    let path = format!("/api/pipelines/{}", pipeline.id);
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let decode = |response: &str| serde_json::from_str::<Value>(body(response)).unwrap();
    let saved = |db: &Db| db.get_pipeline(pipeline.id, false).unwrap().unwrap().env[0].clone();

    // Global persistente e persistente nao texto sao recusados.
    let global = json!({"env": [{"key": "VERSAO", "value": "1", "persistent": true}]});
    let response = send(
        addr,
        "PUT",
        "/api/settings/env",
        BEARER,
        &global.to_string(),
    )
    .await;
    assert_status(&response, 400);
    let error = decode(&response);
    assert_eq!(error["field"], "env.0.persistent");
    assert_eq!(
        error["error"],
        "Variáveis globais não podem ser persistentes."
    );
    assert!(db.global_env().unwrap().is_empty());

    let mut file = input.clone();
    file.env[0].kind = EnvKind::File;
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &serde_json::to_string(&file).unwrap(),
    )
    .await;
    assert_status(&response, 400);
    let error = decode(&response);
    assert_eq!(error["field"], "env.0.persistent");
    assert_eq!(
        error["error"],
        "Só variáveis do tipo texto podem ser persistentes."
    );

    // Uma execucao grava depois que a tela abriu: salvar a tela antiga mantem o valor da execucao.
    db.persist_pipeline_var(pipeline.id, "CONTADOR", "2", &now())
        .unwrap();
    let stored = saved(&db);
    assert_eq!(stored.persist_rev, 1);
    let mut form = input.clone();
    form.env[0].value = "10".into();
    form.env[0].persist_rev = 0;
    let stale = serde_json::to_value(&form).unwrap();
    let mut stale_with_rev = stale.clone();
    stale_with_rev["env"][0]["persist_rev"] = json!(0);
    for body in [&stale_with_rev, &stale] {
        // Com o persist_rev antigo e sem o campo.
        let response = send(addr, "PUT", &path, BEARER, &body.to_string()).await;
        assert_status(&response, 200);
        let env = &decode(&response)["env"][0];
        assert_eq!(env["value"], "2");
        assert_eq!(env["persist_rev"], 1);
        assert_eq!(env["persistent"], true);
        assert_eq!(env["persisted_at"], json!(stored.persisted_at));
        assert_eq!(saved(&db), stored);
    }

    // Com o persist_rev atual, o admin troca o valor.
    form.env[0].persist_rev = 1;
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &serde_json::to_string(&form).unwrap(),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(decode(&response)["env"][0]["value"], "10");
    let current = saved(&db);
    assert_eq!((current.value.as_str(), current.persist_rev), ("10", 1));

    // Mesma regra no projeto (chave sem diferenciar maiusculas).
    let project_path = format!("/api/projects/{}", project.id);
    let update =
        json!({"name": "Loja", "env": [{"key": "VERSAO", "value": "1", "persistent": true}]});
    let response = send(addr, "PUT", &project_path, BEARER, &update.to_string()).await;
    assert_status(&response, 200);
    db.persist_project_var(project.id, "VERSAO", "2", &now())
        .unwrap();
    let stale =
        json!({"name": "Loja", "env": [{"key": "versao", "value": "7", "persistent": true}]});
    let response = send(addr, "PUT", &project_path, BEARER, &stale.to_string()).await;
    assert_status(&response, 200);
    let env = &decode(&response)["env"][0];
    assert_eq!(
        (env["value"].as_str(), env["persist_rev"].as_u64()),
        (Some("2"), Some(1))
    );
    let fresh = json!({"name": "Loja", "env": [{"key": "VERSAO", "value": "7", "persistent": true, "persist_rev": 1}]});
    let response = send(addr, "PUT", &project_path, BEARER, &fresh.to_string()).await;
    assert_status(&response, 200);
    assert_eq!(decode(&response)["env"][0]["value"], "7");

    // Export leva `persistent` e o valor atual, sem versao nem data.
    let response = send(addr, "GET", &format!("{path}/export"), BEARER, "").await;
    assert_status(&response, 200);
    let mut document = decode(&response);
    assert_eq!(
        document["pipeline"]["env"][0],
        json!({"key": "CONTADOR", "value": "10", "secret": false, "persistent": true})
    );

    // Importacao cria sem versao nem data, mesmo com campos forjados no documento.
    let import = json!({"project_id": project.id, "name": "Loja importada", "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &import.to_string(),
    )
    .await;
    assert_status(&response, 201);
    let imported = decode(&response);
    assert_eq!(
        imported["pipeline"]["env"][0],
        document["pipeline"]["env"][0]
    );
    document["pipeline"]["env"][0]["persist_rev"] = json!(5);
    document["pipeline"]["env"][0]["persisted_at"] = json!("2026-01-02T03:04:05-03:00");
    let import = json!({"project_id": project.id, "name": "Loja forjada", "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &import.to_string(),
    )
    .await;
    assert_status(&response, 201);
    for created in [imported, decode(&response)] {
        let id = created["pipeline"]["id"].as_i64().unwrap();
        let var = db.get_pipeline(id, false).unwrap().unwrap().env[0].clone();
        assert!(var.persistent);
        assert_eq!(var.value, "10");
        assert_eq!(var.persist_rev, 0);
        assert_eq!(var.persisted_at, None);
    }
    server.abort();
}

#[tokio::test]
async fn http_pipeline_export_and_import_round_trip() {
    use crate::integrations::{IntegrationInput, IntegrationKind};
    use crate::pipelines::{Action, ActionKind, Condition, ConditionKind, ConditionMode};
    use serde_json::Value;

    let db = memory_db();
    let source = new_project(&db, "Origem", None, vec![]);
    let destination = new_project(&db, "Destino", None, vec![]);
    let missing = new_project(&db, "Sem integração", None, vec![]);
    let mut integration = IntegrationInput {
        project_id: Some(source.id),
        kind: IntegrationKind::Ssh,
        name: "Servidor".into(),
        settings: Default::default(),
        secrets: [("password".into(), "senha-ssh".into())].into(),
    };
    let source_integration = db.create_integration(&integration).unwrap();
    integration.project_id = Some(destination.id);
    let destination_integration = db.create_integration(&integration).unwrap();
    let mut input = pipeline_input(source.id, TriggerMode::OnPush);
    input.name = "Deploy Produção".into();
    input.pause_after_failures = Some(7);
    input.actions = vec![Action {
        name: "Validar".into(),
        script: "echo ok".into(),
        conditions: vec![
            Condition {
                kind: ConditionKind::ChangedFiles,
                key: "src/**".into(),
                value: String::new(),
            },
            Condition {
                kind: ConditionKind::HourRange,
                key: "22:00".into(),
                value: "06:00".into(),
            },
        ],
        condition_mode: ConditionMode::Any,
        ..Default::default()
    }];
    input.on_success = vec![Action {
        name: "Publicar".into(),
        kind: ActionKind::Ssh,
        script: "echo publicado".into(),
        integration_id: Some(source_integration.id),
        ..Default::default()
    }];
    input.on_suppressed = vec![Action {
        name: "Avisar erro ignorado".into(),
        kind: ActionKind::Ssh,
        integration_id: Some(source_integration.id),
        ..Default::default()
    }];
    let original = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let export_path = format!("/api/pipelines/{}/export", original.id);
    let export = send(addr, "GET", &export_path, BEARER, "").await;
    assert_status(&export, 200);
    assert!(
        export
            .contains("content-disposition: attachment; filename=\"pipeline-deploy-produ-o.json\"")
    );
    assert!(!export.contains("privado"));
    assert!(!export.contains("senha-ssh"));
    let mut document: Value = serde_json::from_str(body(&export)).unwrap();
    assert_eq!(document["format"], "deployer-pipeline");
    assert_eq!(document["version"], 1);
    chrono::DateTime::parse_from_rfc3339(document["exported_at"].as_str().unwrap()).unwrap();
    assert!(document["pipeline"].get("project_id").is_none());
    assert!(document["pipeline"].get("id").is_none());
    assert!(document["pipeline"].get("access").is_none());
    assert!(document["pipeline"].get("member_access").is_none());
    assert_eq!(document["pipeline"]["pause_after_failures"], 7);
    assert!(document["pipeline"].get("paused_at").is_none());
    assert!(document["pipeline"].get("consecutive_failures").is_none());
    assert_eq!(
        document["pipeline"]["env"][0],
        json!({"key": "KEY", "value": "", "secret": true})
    );
    assert_eq!(
        document["pipeline"]["on_success"][0]["integration_id"],
        source_integration.id
    );
    assert_eq!(
        document["integrations"]["on_success.0"],
        json!({"kind": "ssh", "name": "Servidor"})
    );
    assert_eq!(
        document["integrations"]["on_suppressed.0"],
        json!({"kind": "ssh", "name": "Servidor"})
    );

    let path = "/api/pipelines/import";
    let request = json!({"project_id": destination.id, "name": "Cópia", "document": document});
    let response = send(addr, "POST", path, BEARER, &request.to_string()).await;
    assert_status(&response, 201);
    let result: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(result["pipeline"]["access"], "manage");
    let restored: Pipeline = serde_json::from_value(result["pipeline"].clone()).unwrap();
    assert_ne!(restored.id, original.id);
    assert_eq!(restored.project_id, destination.id);
    assert_eq!(restored.name, "Cópia");
    assert_eq!(restored.pause_after_failures, 7);
    assert_eq!(restored.paused_at, None);
    assert_eq!(restored.actions, input.actions);
    assert_eq!(
        restored.on_success[0].integration_id,
        Some(destination_integration.id)
    );
    assert_eq!(
        restored.on_suppressed[0].integration_id,
        Some(destination_integration.id)
    );
    assert!(restored.disabled);
    let warnings = result["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2);
    assert!(warnings.contains(&json!("Preencha o valor da variável secreta KEY")));
    let saved = db.get_pipeline(restored.id, false).unwrap().unwrap();
    assert!(saved.env[0].secret);
    assert!(saved.env[0].value.is_empty());
    assert_eq!(saved.member_access, crate::pipelines::MemberAccess::Run);
    let imported_overrides: i64 = db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pipeline_permissions WHERE pipeline_id = ?1",
            [restored.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(imported_overrides, 0);

    document["pipeline"]["trigger"] = json!("manual");
    document["pipeline"]["disabled"] = json!(true);
    let mut request = json!({"project_id": missing.id, "document": document});
    let response = send(addr, "POST", path, BEARER, &request.to_string()).await;
    assert_status(&response, 201);
    let result: Value = serde_json::from_str(body(&response)).unwrap();
    assert!(result["pipeline"]["on_success"][0]["integration_id"].is_null());
    assert_eq!(result["pipeline"]["disabled"], true);
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("Servidor"))
    );

    integration.project_id = None;
    let global = db.create_integration(&integration).unwrap();
    request["document"]["pipeline"]["schedule"] = json!("0 3 * * *");
    let response = send(addr, "POST", path, BEARER, &request.to_string()).await;
    assert_status(&response, 201);
    let result: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(result["pipeline"]["disabled"], true);
    assert_eq!(
        result["pipeline"]["on_success"][0]["integration_id"],
        global.id
    );
    server.abort();
}

#[tokio::test]
async fn http_pipeline_export_redacts_inline_action_credentials() {
    use crate::pipelines::{Action, ActionKind};
    use serde_json::Value;

    let db = memory_db();
    let source = new_project(&db, "Origem", None, vec![]);
    let destination = new_project(&db, "Destino", None, vec![]);
    let mut input = pipeline_input(source.id, TriggerMode::Manual);
    input.env.clear();
    input.actions = vec![Action {
        name: "Telegram".into(),
        kind: ActionKind::Telegram,
        token: Some("CANARIO-123".into()),
        url: Some("https://api.telegram.org".into()),
        chat_id: Some("12345".into()),
        ..Default::default()
    }];
    input.on_failure = vec![Action {
        name: "Teams".into(),
        kind: ActionKind::Teams,
        url: Some("https://teams.example/webhook/CANARIO-123".into()),
        ..Default::default()
    }];
    input.on_success = vec![Action {
        name: "Webhook".into(),
        kind: ActionKind::Webhook,
        url: Some("https://user:CANARIO-123@example.test/hook?token=CANARIO-123&keep=yes".into()),
        params: [(
            "headers".into(),
            "Authorization: Bearer CANARIO-123\nX-Api-Key: CANARIO-123".into(),
        )]
        .into(),
        ..Default::default()
    }];
    input.on_waiting = vec![Action {
        name: "Avisar aprovação".into(),
        kind: ActionKind::Teams,
        url: Some("https://teams.example/webhook/CANARIO-123".into()),
        ..Default::default()
    }];
    input.on_suppressed = vec![Action {
        name: "Avisar erro ignorado".into(),
        kind: ActionKind::Teams,
        url: Some("https://teams.example/webhook/CANARIO-123".into()),
        ..Default::default()
    }];
    let original = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;

    let export_path = format!("/api/pipelines/{}/export", original.id);
    let export = send(addr, "GET", &export_path, BEARER, "").await;
    assert_status(&export, 200);
    assert!(!export.contains("CANARIO-123"), "{export}");
    let document: Value = serde_json::from_str(body(&export)).unwrap();
    assert_eq!(
        document["redacted"],
        json!([
            "actions.0.token",
            "actions.0.url",
            "on_failure.0.url",
            "on_success.0.url",
            "on_success.0.params.headers:Authorization",
            "on_success.0.params.headers:X-Api-Key",
            "on_waiting.0.url",
            "on_suppressed.0.url"
        ])
    );
    assert_eq!(document["pipeline"]["actions"][0]["chat_id"], "12345");
    assert_eq!(document["pipeline"]["actions"][0]["token"], "");
    assert_eq!(document["pipeline"]["actions"][0]["url"], "");
    assert_eq!(
        document["pipeline"]["on_success"][0]["url"],
        "https://example.test/hook?token=&keep=yes"
    );
    assert_eq!(
        document["pipeline"]["on_success"][0]["params"]["headers"],
        "Authorization: \nX-Api-Key: "
    );
    assert_eq!(document["pipeline"]["on_waiting"][0]["url"], "");
    assert_eq!(document["pipeline"]["on_suppressed"][0]["url"], "");

    let imported = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &json!({"project_id": destination.id, "document": document}).to_string(),
    )
    .await;
    assert_status(&imported, 201);
    let result: Value = serde_json::from_str(body(&imported)).unwrap();
    let warnings = result["warnings"].as_array().unwrap();
    for (needle, group) in [
        ("token da ação \"Telegram\"", "grupo Ações"),
        ("URL da ação \"Telegram\"", "grupo Ações"),
        ("URL da ação \"Teams\"", "grupo Em caso de falha"),
        ("URL da ação \"Webhook\"", "grupo Em caso de sucesso"),
        ("cabeçalho \"Authorization\"", "grupo Em caso de sucesso"),
        ("cabeçalho \"X-Api-Key\"", "grupo Em caso de sucesso"),
        (
            "URL da ação \"Avisar aprovação\"",
            "grupo Aguardando aprovação",
        ),
        (
            "URL da ação \"Avisar erro ignorado\"",
            "grupo Ao ignorar erro",
        ),
    ] {
        assert!(
            warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|warning| warning.contains(needle) && warning.contains(group))
            }),
            "aviso ausente: {needle} / {group}; {warnings:?}"
        );
    }
    let restored: Pipeline = serde_json::from_value(result["pipeline"].clone()).unwrap();
    assert_eq!(restored.on_waiting.len(), 1);
    assert_eq!(restored.on_waiting[0].name, "Avisar aprovação");
    assert_eq!(restored.on_waiting[0].url.as_deref(), Some(""));
    server.abort();
}

#[tokio::test]
async fn http_pipeline_import_validation_and_permissions() {
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(
            &UserInput {
                username: "import-member".into(),
                name: "Member".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("membro"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let visible = new_project(&db, "Visível", None, vec![member.id]);
    let hidden = new_project(&db, "Oculto", None, vec![]);
    let visible_input = pipeline_input(visible.id, TriggerMode::Manual);
    let visible_pipeline = db.create_pipeline(&visible_input).unwrap();
    let hidden_pipeline = db
        .create_pipeline(&pipeline_input(hidden.id, TriggerMode::Manual))
        .unwrap();
    let (addr, server) = serve(db, Some("segredo")).await;

    let path = "/api/pipelines/import";
    let cookie = "Cookie: deployer_session=membro\r\n";
    let mut request = json!({"project_id": visible.id, "document": {
        "format": "deployer-pipeline", "version": 2, "pipeline": visible_input
    }});
    assert_status(
        &send(addr, "POST", path, cookie, &request.to_string()).await,
        403,
    );
    for (pipeline, expected) in [(visible_pipeline, 403), (hidden_pipeline, 404)] {
        let path = format!("/api/pipelines/{}/export", pipeline.id);
        assert_status(&send(addr, "GET", &path, cookie, "").await, expected);
    }

    let response = send(addr, "POST", path, BEARER, &request.to_string()).await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "document");
    request["document"]["version"] = json!(1);
    request["document"]["pipeline"]["actions"] = json!([{"name": ""}]);
    let response = send(addr, "POST", path, BEARER, &request.to_string()).await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "actions.0.name");
    server.abort();
}

#[tokio::test]
async fn http_setup_login_password_and_admin_guards() {
    let (addr, server) = serve(memory_db(), Some("segredo")).await;
    let response = send(addr, "GET", "/api/auth/status", "", "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body(&response)).unwrap(),
        json!({"needs_setup": true, "user": null})
    );
    let setup_body = r#"{"username":"ADMIN","name":"Admin","password":"senha-segura"}"#;
    let code = "X-Setup-Code: ABCDEFGH2345\r\n";
    let response = send(addr, "POST", "/api/auth/setup", code, setup_body).await;
    assert_status(&response, 201);
    assert!(!response.contains(
        "; Secure
"
    ));
    let setup_cookie = session_header(&response);
    let admin: User = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(admin.username, "admin");
    assert_eq!(admin.role, Role::Admin);
    assert_status(
        &send(addr, "POST", "/api/auth/setup", code, setup_body).await,
        409,
    );

    let response = send(addr, "GET", "/api/auth/status", &setup_cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body(&response)).unwrap(),
        json!({"needs_setup": false, "user": admin})
    );
    let response = send(
        addr,
        "POST",
        "/api/auth/login",
        "",
        r#"{"username":"admin","password":"errada"}"#,
    )
    .await;
    assert_status(&response, 401);
    assert_eq!(body(&response), r#"{"error":"Usuário ou senha inválidos"}"#);
    let response = send(
        addr,
        "POST",
        "/api/auth/login",
        "",
        r#"{"username":"admin","password":"senha-segura"}"#,
    )
    .await;
    assert_status(&response, 200);
    let login_cookie = session_header(&response);

    let admin_path = format!("/api/users/{}", admin.id);
    let response = send(addr, "DELETE", &admin_path, &login_cookie, "").await;
    assert_status(&response, 409);
    assert!(body(&response).contains("si mesmo"));
    assert_status(&send(addr, "DELETE", &admin_path, BEARER, "").await, 409);
    assert_status(
        &send(
            addr,
            "PUT",
            &admin_path,
            BEARER,
            r#"{"username":"admin","name":"Admin","role":"member"}"#,
        )
        .await,
        409,
    );
    assert_status(
        &send(
            addr,
            "PUT",
            &admin_path,
            BEARER,
            r#"{"username":"admin","name":"Admin","role":"admin","active":false}"#,
        )
        .await,
        409,
    );

    assert_status(
        &send(
            addr,
            "POST",
            "/api/auth/password",
            BEARER,
            r#"{"current":"senha-segura","new":"senha-nova"}"#,
        )
        .await,
        401,
    );
    assert_status(
        &send(
            addr,
            "POST",
            "/api/auth/password",
            &login_cookie,
            r#"{"current":"senha-segura","new":"senha-nova"}"#,
        )
        .await,
        204,
    );
    assert_status(
        &send(addr, "GET", "/api/users", &setup_cookie, "").await,
        401,
    );
    assert_status(
        &send(addr, "GET", "/api/users", &login_cookie, "").await,
        200,
    );
    let response = send(addr, "POST", "/api/auth/logout", &login_cookie, "").await;
    assert_status(&response, 204);
    assert!(
        response
            .contains("set-cookie: deployer_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    );
    assert_status(
        &send(addr, "GET", "/api/users", &login_cookie, "").await,
        401,
    );
    server.abort();
}

fn running_with(file: crate::setup::config::FileConfig) -> crate::setup::config::Effective {
    crate::setup::config::resolve(&file, &|_| None)
}

fn header_line<'a>(response: &'a str, name: &str) -> Option<&'a str> {
    let head = response.split_once("\r\n\r\n").unwrap().0;
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

#[tokio::test]
async fn http_security_headers_on_every_response() {
    let (addr, server) = serve(memory_db(), None).await;
    for (path, status) in [
        ("/api/auth/status", 200),
        // Sem sessao, o middleware de autenticacao responde antes do fallback.
        ("/api/rota-inexistente", 401),
        ("/rota-inexistente", 404),
        ("/assets/inexistente.js", 404),
    ] {
        let response = send(addr, "GET", path, "", "").await;
        assert_status(&response, status);
        assert_eq!(
            header_line(&response, "x-frame-options"),
            Some("DENY"),
            "{path}"
        );
        assert_eq!(
            header_line(&response, "content-security-policy"),
            Some("frame-ancestors 'none'"),
            "{path}"
        );
        assert_eq!(
            header_line(&response, "x-content-type-options"),
            Some("nosniff"),
            "{path}"
        );
        assert_eq!(
            header_line(&response, "referrer-policy"),
            Some("same-origin"),
            "{path}"
        );
    }
    // O bloqueio de CSRF tambem leva os cabecalhos.
    let response = send(
        addr,
        "POST",
        "/api/auth/logout",
        "Sec-Fetch-Site: cross-site\r\n",
        "",
    )
    .await;
    assert_status(&response, 403);
    assert_eq!(header_line(&response, "x-frame-options"), Some("DENY"));
    server.abort();
}

#[tokio::test]
async fn http_csrf_blocks_cross_origin_writes() {
    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let admin_body = r#"{"username":"admin","name":"Admin","password":"senha-segura"}"#;
    let cross = send(
        addr,
        "POST",
        "/api/auth/setup",
        "X-Setup-Code: ABCDEFGH2345\r\nOrigin: http://evil.example\r\n",
        admin_body,
    )
    .await;
    assert_status(&cross, 403);
    assert_eq!(
        body(&cross),
        r#"{"error":"Requisição de outra origem bloqueada"}"#
    );
    assert_eq!(db.count_users().unwrap(), 0);
    let setup = send(
        addr,
        "POST",
        "/api/auth/setup",
        "X-Setup-Code: ABCDEFGH2345\r\nOrigin: http://x\r\nSec-Fetch-Site: same-origin\r\n",
        admin_body,
    )
    .await;
    assert_status(&setup, 201);
    let cookie = session_header(&setup);

    // DELETE de usuario inexistente: 404 quando passa, 403 quando a origem e bloqueada.
    let delete =
        |headers: String| async move { send(addr, "DELETE", "/api/users/999", &headers, "").await };
    for allowed in [
        // Mesma origem (o send usa Host: x), sem cabecalhos de navegador e Sec-Fetch-Site.
        "",
        "Origin: http://x\r\n",
        "Origin: HTTP://X:80\r\n",
        "Sec-Fetch-Site: same-origin\r\n",
        "Sec-Fetch-Site: none\r\n",
        // Sec-Fetch-Site decide sozinho (atras de proxy o Host pode ser o endereco interno).
        "Sec-Fetch-Site: same-origin\r\nOrigin: https://deploy.example\r\n",
    ] {
        let response = delete(format!("{cookie}{allowed}")).await;
        assert_status(&response, 404);
    }
    for blocked in [
        "Origin: http://evil.example\r\n",
        "Origin: http://x:8100\r\n",
        "Origin: https://x.evil.example\r\n",
        "Origin: null\r\n",
        "Origin: file://x\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
        "Sec-Fetch-Site: same-site\r\n",
        "Sec-Fetch-Site: same-site\r\nOrigin: http://x\r\n",
    ] {
        let response = delete(format!("{cookie}{blocked}")).await;
        assert_status(&response, 403);
        assert!(body(&response).contains("outra origem"), "{blocked}");
    }
    // Automacao com Bearer (sem Origin) passa; leitura de outra origem nao e barrada aqui.
    assert_status(&delete(BEARER.into()).await, 404);
    assert_status(
        &delete(format!("{BEARER}Origin: http://evil.example\r\n")).await,
        403,
    );
    assert_status(
        &send(
            addr,
            "GET",
            "/api/users",
            &format!("{cookie}Sec-Fetch-Site: cross-site\r\n"),
            "",
        )
        .await,
        200,
    );
    // Login, logout e configuracao tambem sao protegidos; o webhook fica fora.
    let login = r#"{"username":"admin","password":"senha-segura"}"#;
    assert_status(
        &send(
            addr,
            "POST",
            "/api/auth/login",
            "Sec-Fetch-Site: cross-site\r\n",
            login,
        )
        .await,
        403,
    );
    assert_status(
        &send(
            addr,
            "PUT",
            "/api/setup/config",
            &format!("{cookie}Origin: http://evil.example\r\n"),
            "{}",
        )
        .await,
        403,
    );
    let logout = send(
        addr,
        "POST",
        "/api/auth/logout",
        &format!("{cookie}Sec-Fetch-Site: same-site\r\n"),
        "",
    )
    .await;
    assert_status(&logout, 403);
    assert_status(&send(addr, "GET", "/api/users", &cookie, "").await, 200);
    let hook = format!("/hooks/{}", "0".repeat(32));
    let response = send(
        addr,
        "POST",
        &hook,
        "Origin: http://evil.example\r\nSec-Fetch-Site: cross-site\r\n",
        "{}",
    )
    .await;
    assert_status(&response, 404);
    server.abort();

    // A origem da URL publica vale mesmo quando o Host e o endereco interno do proxy.
    let running = running_with(crate::setup::config::FileConfig {
        public_url: Some("https://deploy.example/ci".into()),
        ..Default::default()
    });
    let (addr, server) = serve_with(db, Some("segredo"), true, running).await;
    let delete =
        |headers: String| async move { send(addr, "DELETE", "/api/users/999", &headers, "").await };
    for allowed in [
        "Origin: https://deploy.example\r\n",
        "Origin: https://deploy.example:443\r\n",
    ] {
        assert_status(&delete(format!("{BEARER}{allowed}")).await, 404);
    }
    for blocked in [
        "Origin: http://deploy.example\r\n",
        "Origin: https://deploy.example:8443\r\n",
        "Origin: https://outro.example\r\n",
    ] {
        assert_status(&delete(format!("{BEARER}{blocked}")).await, 403);
    }
    server.abort();
}

#[tokio::test]
async fn http_member_access_and_trigger_attribution() {
    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let response = send(
        addr,
        "POST",
        "/api/users",
        BEARER,
        r#"{"username":"dev","name":"Dev da Equipe","password":"senha-segura"}"#,
    )
    .await;
    assert_status(&response, 201);
    let member: User = serde_json::from_str(body(&response)).unwrap();
    let visible = new_project(&db, "Visivel", None, vec![member.id]);
    let hidden = new_project(&db, "Privado", None, vec![]);
    let pipeline = db
        .create_pipeline(&pipeline_input(visible.id, TriggerMode::Manual))
        .unwrap();
    let private_pipeline = db
        .create_pipeline(&pipeline_input(hidden.id, TriggerMode::Manual))
        .unwrap();
    let private_run = db
        .create_run(&private_pipeline, "manual", None, None, None)
        .unwrap();
    let response = send(
        addr,
        "POST",
        "/api/auth/login",
        "",
        r#"{"username":"dev","password":"senha-segura"}"#,
    )
    .await;
    assert_status(&response, 200);
    let cookie = session_header(&response);

    let response = send(addr, "GET", "/api/projects", &cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Vec<Project>>(body(&response)).unwrap(),
        // A chave da URL do webhook so vai para administradores.
        vec![Project {
            webhook_key: None,
            ..visible.clone()
        }]
    );
    for path in [
        format!("/api/projects/{}", hidden.id),
        format!("/api/pipelines?project={}", hidden.id),
        format!("/api/pipelines/{}", private_pipeline.id),
        format!("/api/runs/{}", private_run.id),
        format!("/api/runs/{}/steps/0/logs", private_run.id),
    ] {
        assert_status(&send(addr, "GET", &path, &cookie, "").await, 404);
    }
    let response = send(
        addr,
        "POST",
        "/api/pipelines",
        &cookie,
        &serde_json::to_string(&pipeline_input(pipeline.project_id, TriggerMode::Manual)).unwrap(),
    )
    .await;
    assert_status(&response, 403);
    assert_eq!(body(&response), r#"{"error":"Sem permissao"}"#);

    let response = send(
        addr,
        "POST",
        &format!("/api/pipelines/{}/run", pipeline.id),
        &cookie,
        "",
    )
    .await;
    assert_status(&response, 202);
    let run: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(run.trigger, "manual");
    assert_eq!(run.triggered_by.as_deref(), Some("Dev da Equipe"));
    let response = send(
        addr,
        "POST",
        &format!("/api/runs/{}/retry", run.id),
        &cookie,
        "",
    )
    .await;
    assert_status(&response, 202);
    let retry: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(retry.trigger, "retry");
    assert_eq!(retry.triggered_by, run.triggered_by);
    let response = send(addr, "GET", "/api/runs?limit=1", &cookie, "").await;
    assert_status(&response, 200);
    let runs: Vec<Run> = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, retry.id);
    server.abort();
}

#[tokio::test]
async fn http_member_gets_redacted_actions_and_changes_only_editable_vars() {
    use crate::pipelines::{Action, ActionKind, EnvVar};
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(
            &UserInput {
                username: "operador".into(),
                name: "Operador".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("operador-token"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let cookie = "Cookie: deployer_session=operador-token\r\n";
    let project = new_project(&db, "Loja", None, vec![member.id]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.env.push(EnvVar {
        key: "DESTINO".into(),
        value: "/srv/app".into(),
        ..Default::default()
    });
    input.env.push(EnvVar {
        key: "VERSAO".into(),
        value: "1".into(),
        editable: true,
        ..Default::default()
    });
    // Desligadas: so a configuracao importa aqui.
    input.on_failure = vec![
        Action {
            name: "Teams".into(),
            kind: ActionKind::Teams,
            url: Some("https://teams.exemplo/hook/segredo".into()),
            disabled: true,
            ..Default::default()
        },
        Action {
            name: "Webhook".into(),
            kind: ActionKind::Webhook,
            url: Some("https://api.exemplo/deploy?token=abc".into()),
            params: [("headers".to_owned(), "Authorization: Bearer abc".to_owned())].into(),
            disabled: true,
            ..Default::default()
        },
    ];
    let pipeline = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let path = format!("/api/pipelines/{}", pipeline.id);

    // Membro recebe as acoes sem credenciais; admin recebe tudo (edita).
    for (auth, member_view) in [(cookie, true), (BEARER, false)] {
        let response = send(addr, "GET", &path, auth, "").await;
        assert_status(&response, 200);
        let single: Value = serde_json::from_str(body(&response)).unwrap();
        let response = send(addr, "GET", "/api/pipelines", auth, "").await;
        assert_status(&response, 200);
        let listed: Value = serde_json::from_str(body(&response)).unwrap();
        for found in [&single, &listed[0]] {
            let (teams, webhook) = (&found["on_failure"][0], &found["on_failure"][1]);
            if member_view {
                assert_eq!(teams["url"], "");
                assert_eq!(webhook["url"], "https://api.exemplo/deploy?token=");
                assert_eq!(webhook["params"]["headers"], "Authorization: ");
            } else {
                assert_eq!(teams["url"], "https://teams.exemplo/hook/segredo");
                assert_eq!(webhook["url"], "https://api.exemplo/deploy?token=abc");
                assert_eq!(webhook["params"]["headers"], "Authorization: Bearer abc");
            }
            assert!(found["env"][1].get("editable").is_none());
            assert_eq!(found["env"][2]["editable"], true);
        }
    }

    // Executar com opcoes: membro so troca a variavel alteravel; admin troca qualquer uma.
    let run_path = format!("{path}/run");
    let destino = r#"{"vars":[{"key":"DESTINO","value":"/tmp/outro"}]}"#;
    let response = send(addr, "POST", &run_path, cookie, destino).await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "vars.0.key");
    assert_eq!(
        error["error"],
        "Variável não pode ser alterada ao executar: DESTINO"
    );
    let response = send(
        addr,
        "POST",
        &run_path,
        cookie,
        r#"{"vars":[{"key":"versao","value":"2"}]}"#,
    )
    .await;
    assert_status(&response, 202);
    let member_run: Run = serde_json::from_str(body(&response)).unwrap();
    let response = send(addr, "POST", &run_path, BEARER, destino).await;
    assert_status(&response, 202);
    let admin_run: Run = serde_json::from_str(body(&response)).unwrap();

    // Rodar de novo revalida os valores com o acesso de quem pede.
    let retry = |run: &Run| format!("/api/runs/{}/retry", run.id);
    let response = send(addr, "POST", &retry(&admin_run), cookie, "").await;
    assert_status(&response, 400);
    assert!(
        body(&response).contains("Use Executar com opções"),
        "{response}"
    );
    assert_status(
        &send(addr, "POST", &retry(&admin_run), BEARER, "").await,
        202,
    );
    assert_status(
        &send(addr, "POST", &retry(&member_run), cookie, "").await,
        202,
    );

    // Exigir comentario: sem comentario na execucao original, o retry pede um.
    input.require_comment = Some(true);
    db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
    let response = send(addr, "POST", &retry(&member_run), cookie, "").await;
    assert_status(&response, 409);
    assert!(body(&response).contains("exige comentário"), "{response}");
    let response = send(
        addr,
        "POST",
        &retry(&member_run),
        cookie,
        r#"{"comment":"a\u001b[2Kb"}"#,
    )
    .await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "comment");
    let response = send(
        addr,
        "POST",
        &retry(&member_run),
        cookie,
        r#"{"comment":" de novo "}"#,
    )
    .await;
    assert_status(&response, 202);
    let repeated: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(repeated.comment.as_deref(), Some("de novo"));
    assert_eq!(repeated.run_vars, member_run.run_vars);

    // Comentario da aprovacao: sem quebra de linha (validado antes de procurar a espera).
    let response = send(
        addr,
        "POST",
        &format!("/api/runs/{}/approve", member_run.id),
        cookie,
        r#"{"approve":true,"comment":"ok\nAprovado por Admin"}"#,
    )
    .await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "comment");

    // Exportar e importar preservam a marca.
    let response = send(addr, "GET", &format!("{path}/export"), BEARER, "").await;
    assert_status(&response, 200);
    let document: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(document["pipeline"]["env"][2]["editable"], true);
    let import = json!({"project_id": project.id, "name": "Importado", "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &import.to_string(),
    )
    .await;
    assert_status(&response, 201);
    let imported: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(imported["pipeline"]["env"][2]["editable"], true);
    assert!(imported["pipeline"]["env"][1].get("editable").is_none());
    server.abort();
}

#[tokio::test]
async fn http_project_put_keeps_omitted_fields_and_drops_orphan_permissions() {
    use crate::infra::db::test_support::user_input;
    use serde_json::Value;

    let db = memory_db();
    let alice = db.create_user(&user_input("alice", "Alice"), "h").unwrap();
    let bob = db.create_user(&user_input("bob", "Bob"), "h").unwrap();
    let project = db
        .create_project(&ProjectInput {
            name: "Loja".into(),
            description: "Site da loja".into(),
            repo: Some("minha-org/loja".into()),
            members: vec![alice.id, bob.id],
            webhook_secret: None,
        })
        .unwrap();
    let other = new_project(&db, "Outro", None, vec![alice.id]);
    let pipeline = db
        .create_pipeline(&pipeline_input(project.id, TriggerMode::Manual))
        .unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let project_path = format!("/api/projects/{}", project.id);
    let permissions_path = format!("/api/pipelines/{}/permissions", pipeline.id);
    let put = async |path: &str, payload: Value| {
        let response = send(addr, "PUT", path, BEARER, &payload.to_string()).await;
        assert_status(&response, 200);
        serde_json::from_str::<Value>(body(&response)).unwrap()
    };
    let levels = async || {
        let response = send(addr, "GET", &permissions_path, BEARER, "").await;
        assert_status(&response, 200);
        let page: Value = serde_json::from_str(body(&response)).unwrap();
        page["users"]
            .as_array()
            .unwrap()
            .iter()
            .map(|user| (user["user_id"].as_i64().unwrap(), user["level"].clone()))
            .collect::<Vec<_>>()
    };
    let overrides = json!({"member_access": "run", "overrides": [
        {"user_id": alice.id, "level": "view"},
        {"user_id": bob.id, "level": "none"}
    ]});
    put(&permissions_path, overrides.clone()).await;

    // Nome vazio: 400 no campo name, ao criar e ao editar.
    for name in ["", "   "] {
        for (method, path) in [("POST", "/api/projects"), ("PUT", project_path.as_str())] {
            let response = send(
                addr,
                method,
                path,
                BEARER,
                &json!({"name": name}).to_string(),
            )
            .await;
            assert_status(&response, 400);
            let error: Value = serde_json::from_str(body(&response)).unwrap();
            assert_eq!(error["field"], "name");
            assert_eq!(error["error"], "Informe o nome do projeto");
        }
    }

    // So o nome: descricao, repo, membros e excecoes ficam.
    let saved = put(&project_path, json!({"name": "Loja 2"})).await;
    assert_eq!(saved["name"], "Loja 2");
    assert_eq!(saved["description"], "Site da loja");
    assert_eq!(saved["repo"], "minha-org/loja");
    assert_eq!(saved["members"], json!([alice.id, bob.id]));
    assert_eq!(levels().await.len(), 2);
    // repo null (como a interface manda) apaga.
    let saved = put(&project_path, json!({"name": "Loja 2", "repo": null})).await;
    assert_eq!(saved["repo"], Value::Null);
    assert_eq!(saved["description"], "Site da loja");

    // Tirar bob apaga a excecao dele; incluido de novo, segue o padrao do pipeline.
    put(
        &project_path,
        json!({"name": "Loja 2", "members": [alice.id]}),
    )
    .await;
    assert_eq!(levels().await, [(alice.id, json!("view"))]);
    put(
        &project_path,
        json!({"name": "Loja 2", "members": [alice.id, bob.id]}),
    )
    .await;
    assert_eq!(
        levels().await,
        [(alice.id, json!("view")), (bob.id, Value::Null)]
    );

    // Mudar o pipeline de projeto: fica so a excecao de quem e membro do novo.
    put(&permissions_path, overrides).await;
    let mut moved = serde_json::to_value(pipeline_input(other.id, TriggerMode::Manual)).unwrap();
    moved["env"][0]["value"] = json!("");
    put(&format!("/api/pipelines/{}", pipeline.id), moved).await;
    assert_eq!(levels().await, [(alice.id, json!("view"))]);
    let count: i64 = db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pipeline_permissions WHERE user_id = ?1",
            [bob.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    server.abort();
}

#[tokio::test]
async fn http_pipeline_permissions_access_filtering_and_validation() {
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let create_user = |username: &str, name: &str, role| {
        db.create_user(
            &UserInput {
                username: username.into(),
                name: name.into(),
                role,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap()
    };
    let runner = create_user("runner", "Zed Runner", Role::Member);
    let denied = create_user("denied", "Ana Denied", Role::Member);
    let viewer = create_user("viewer", "Bia Viewer", Role::Member);
    let outsider = create_user("outsider", "Outsider", Role::Member);
    let admin = create_user("permission-admin", "Admin", Role::Admin);
    for (user, token) in [
        (&runner, "runner-token"),
        (&denied, "denied-token"),
        (&viewer, "viewer-token"),
    ] {
        db.create_session(user.id, &token_hash(token), "2999-01-01T00:00:00+00:00")
            .unwrap();
    }

    let project = new_project(
        &db,
        "Permissoes",
        None,
        vec![runner.id, denied.id, viewer.id],
    );
    let pipeline = db
        .create_pipeline(&pipeline_input(project.id, TriggerMode::Manual))
        .unwrap();
    let run = db
        .create_run(&pipeline, "manual", None, None, None)
        .unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let pipeline_path = format!("/api/pipelines/{}", pipeline.id);
    let permissions_path = format!("{pipeline_path}/permissions");
    let run_path = format!("/api/runs/{}", run.id);
    let runner_cookie = "Cookie: deployer_session=runner-token\r\n";
    let denied_cookie = "Cookie: deployer_session=denied-token\r\n";
    let viewer_cookie = "Cookie: deployer_session=viewer-token\r\n";

    let response = send(addr, "GET", &permissions_path, BEARER, "").await;
    assert_status(&response, 200);
    let initial: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(initial["member_access"], "run");
    assert_eq!(initial["users"].as_array().unwrap().len(), 3);
    assert_eq!(initial["users"][0]["name"], "Ana Denied");
    assert_eq!(initial["users"][0]["level"], Value::Null);

    assert_status(
        &send(addr, "GET", &permissions_path, viewer_cookie, "").await,
        403,
    );
    assert_status(
        &send(
            addr,
            "PUT",
            &permissions_path,
            viewer_cookie,
            r#"{"member_access":"run","overrides":[]}"#,
        )
        .await,
        403,
    );
    for (payload, field, message) in [
        (
            json!({"member_access":"manage","overrides":[]}),
            "member_access",
            "Informe run, view ou none para o acesso dos membros",
        ),
        (
            json!({"member_access":"run","overrides":[{"user_id":viewer.id,"level":"manage"}]}),
            "overrides.0.level",
            "Informe run, view ou none",
        ),
        (
            json!({"member_access":"run","overrides":[{"user_id":999999,"level":"run"}]}),
            "overrides.0.user_id",
            "Usuário não é membro do projeto",
        ),
        (
            json!({"member_access":"run","overrides":[{"user_id":admin.id,"level":"run"}]}),
            "overrides.0.user_id",
            "Usuário não é membro do projeto",
        ),
        (
            json!({"member_access":"run","overrides":[{"user_id":outsider.id,"level":"run"}]}),
            "overrides.0.user_id",
            "Usuário não é membro do projeto",
        ),
        (
            json!({"member_access":"run","overrides":[
                {"user_id":viewer.id,"level":"run"},
                {"user_id":viewer.id,"level":"view"}
            ]}),
            "overrides.1.user_id",
            "Usuário repetido",
        ),
    ] {
        let response = send(addr, "PUT", &permissions_path, BEARER, &payload.to_string()).await;
        assert_status(&response, 400);
        let error: Value = serde_json::from_str(body(&response)).unwrap();
        assert_eq!(error["field"], field, "{response}");
        assert_eq!(error["error"], message, "{response}");
    }

    let update = json!({
        "member_access": "view",
        "overrides": [
            {"user_id": runner.id, "level": "run"},
            {"user_id": denied.id, "level": "none"}
        ]
    });
    let response = send(addr, "PUT", &permissions_path, BEARER, &update.to_string()).await;
    assert_status(&response, 200);
    let updated: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(updated["member_access"], "view");
    assert_eq!(updated["users"][0]["level"], "none");

    let response = send(addr, "GET", &pipeline_path, BEARER, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["access"],
        "manage"
    );
    let mut forged_pipeline: Value =
        serde_json::to_value(pipeline_input(project.id, TriggerMode::Manual)).unwrap();
    forged_pipeline["access"] = json!("view");
    forged_pipeline["member_access"] = json!("none");
    let update_response = send(
        addr,
        "PUT",
        &pipeline_path,
        BEARER,
        &forged_pipeline.to_string(),
    )
    .await;
    assert_status(&update_response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&update_response)).unwrap()["access"],
        "manage"
    );
    let response = send(addr, "GET", &permissions_path, BEARER, "").await;
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["member_access"],
        "view"
    );
    let response = send(addr, "GET", &pipeline_path, runner_cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["access"],
        "run"
    );
    let response = send(addr, "GET", &pipeline_path, viewer_cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["access"],
        "view"
    );

    let response = send(addr, "GET", "/api/pipelines", viewer_cookie, "").await;
    assert_status(&response, 200);
    let listed: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(listed[0]["access"], "view");
    let response = send(
        addr,
        "GET",
        &format!("/api/pipelines?project={}", project.id),
        viewer_cookie,
        "",
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()[0]["access"],
        "view"
    );
    let response = send(addr, "GET", "/api/runs", viewer_cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Vec<Run>>(body(&response)).unwrap()[0].id,
        run.id
    );
    let response = send(
        addr,
        "GET",
        &format!("/api/runs?pipeline={}", pipeline.id),
        viewer_cookie,
        "",
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Vec<Run>>(body(&response)).unwrap()[0].id,
        run.id
    );
    for (method, path, payload) in [
        ("POST", format!("{pipeline_path}/run"), String::new()),
        (
            "POST",
            format!("{pipeline_path}/run"),
            r#"{"comment":"opcoes","vars":[]}"#.into(),
        ),
        ("POST", format!("{run_path}/cancel"), String::new()),
        (
            "POST",
            format!("{run_path}/approve"),
            r#"{"approve":true}"#.into(),
        ),
        (
            "POST",
            format!("{run_path}/approve"),
            r#"{"approve":false}"#.into(),
        ),
        ("POST", format!("{run_path}/retry"), String::new()),
    ] {
        let response = send(addr, method, &path, viewer_cookie, &payload).await;
        assert_status(&response, 403);
        assert_eq!(
            body(&response),
            r#"{"error":"Você só pode visualizar este pipeline"}"#
        );
    }
    for path in [
        run_path.clone(),
        format!("{run_path}/steps/0/logs"),
        format!("{run_path}/changes"),
        format!("{run_path}/values"),
    ] {
        assert_status(&send(addr, "GET", &path, viewer_cookie, "").await, 200);
    }

    let response = send(
        addr,
        "POST",
        &format!("{pipeline_path}/run"),
        runner_cookie,
        "",
    )
    .await;
    assert_status(&response, 202);
    let response = send(addr, "GET", "/api/pipelines", denied_cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Vec<Pipeline>>(body(&response))
            .unwrap()
            .len(),
        0
    );
    let response = send(
        addr,
        "GET",
        &format!("/api/pipelines?project={}", project.id),
        denied_cookie,
        "",
    )
    .await;
    assert_status(&response, 200);
    assert!(
        serde_json::from_str::<Vec<Pipeline>>(body(&response))
            .unwrap()
            .is_empty()
    );
    assert_status(
        &send(addr, "GET", &pipeline_path, denied_cookie, "").await,
        404,
    );
    assert_status(
        &send(
            addr,
            "GET",
            &format!("/api/runs?pipeline={}", pipeline.id),
            denied_cookie,
            "",
        )
        .await,
        404,
    );
    let response = send(addr, "GET", "/api/runs", denied_cookie, "").await;
    assert_status(&response, 200);
    assert!(
        serde_json::from_str::<Vec<Run>>(body(&response))
            .unwrap()
            .is_empty()
    );
    for path in [
        run_path.clone(),
        format!("{run_path}/steps/0/logs"),
        format!("{run_path}/changes"),
        format!("{run_path}/values"),
        format!("{pipeline_path}/export"),
    ] {
        assert_status(&send(addr, "GET", &path, denied_cookie, "").await, 404);
    }

    // O PUT substitui todas as excecoes; quem saiu da lista volta ao padrao.
    let replace = json!({
        "member_access": "none",
        "overrides": [{"user_id": viewer.id, "level": "view"}]
    });
    let response = send(addr, "PUT", &permissions_path, BEARER, &replace.to_string()).await;
    assert_status(&response, 200);
    let replaced: Value = serde_json::from_str(body(&response)).unwrap();
    let runner_permission = replaced["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["user_id"] == runner.id)
        .unwrap();
    assert_eq!(runner_permission["level"], Value::Null);
    assert_status(
        &send(addr, "GET", &pipeline_path, runner_cookie, "").await,
        404,
    );

    // Admins continuam com manage mesmo sem excecao e sem pertencer ao projeto.
    let response = send(addr, "GET", &pipeline_path, BEARER, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["access"],
        "manage"
    );

    // Tanto a exclusao do pipeline quanto a do usuario limpam suas excecoes.
    let cleanup = db
        .create_pipeline(&pipeline_input(project.id, TriggerMode::Manual))
        .unwrap();
    db.lock()
        .unwrap()
        .execute(
            "INSERT INTO pipeline_permissions (pipeline_id,user_id,level) VALUES (?1,?2,'view')",
            rusqlite::params![cleanup.id, runner.id],
        )
        .unwrap();
    assert!(db.delete_pipeline(cleanup.id).unwrap());
    let pipeline_rows: i64 = db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pipeline_permissions WHERE pipeline_id = ?1",
            [cleanup.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pipeline_rows, 0);
    db.lock()
        .unwrap()
        .execute(
            "INSERT INTO pipeline_permissions (pipeline_id,user_id,level) VALUES (?1,?2,'view')",
            rusqlite::params![pipeline.id, runner.id],
        )
        .unwrap();
    assert!(db.delete_user(runner.id).unwrap());
    let user_rows: i64 = db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pipeline_permissions WHERE user_id = ?1",
            [runner.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(user_rows, 0);

    server.abort();
}

#[tokio::test]
async fn http_bearer_create_pipeline() {
    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let allowed = new_project(&db, "Deploy", Some("equipe/deploy"), vec![]);
    let response = send(addr, "GET", "/api/pipelines", "", "").await;
    assert_status(&response, 401);
    assert_eq!(body(&response), r#"{"error":"nao autorizado"}"#);
    assert_status(&send(addr, "GET", "/api/pipelines", BEARER, "").await, 200);
    let response = send(addr, "GET", "/", "", "").await;
    assert_status(&response, 200);
    assert!(response.contains("content-type: text/html; charset=utf-8"));
    assert!(response.contains("cache-control: no-cache"));
    // arquivos do Vite (com hash no nome): publicos e com cache longo
    let (asset, _, _) = crate::infra::http::UI_ASSETS
        .iter()
        .find(|(name, _, _)| name.starts_with("assets/") && name.ends_with(".js"))
        .expect("ui/dist sem assets/*.js");
    let response = send(addr, "GET", &format!("/{asset}"), "", "").await;
    assert_status(&response, 200);
    assert!(response.contains("content-type: application/javascript; charset=utf-8"));
    assert!(response.contains("immutable"));
    assert_status(&send(addr, "GET", "/assets/nada.js", "", "").await, 404);
    let response = send(addr, "GET", "/api/inexistente", BEARER, "").await;
    assert_status(&response, 404);
    assert_eq!(body(&response), r#"{"error":"rota nao encontrada"}"#);

    let response = send(
        addr,
        "POST",
        "/api/pipelines",
        BEARER,
        &serde_json::to_string(&pipeline_input(allowed.id, TriggerMode::OnPush)).unwrap(),
    )
    .await;
    assert_status(&response, 201);
    let pipeline: Pipeline = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(pipeline.name, "Deploy");
    assert_eq!(pipeline.env[0].value, "");
    assert_eq!(
        pipeline.access,
        Some(crate::pipelines::PipelineAccess::Manage)
    );
    assert_status(
        &send(
            addr,
            "DELETE",
            &format!("/api/projects/{}", allowed.id),
            BEARER,
            "",
        )
        .await,
        409,
    );
    assert_status(
        &send(
            addr,
            "POST",
            "/api/pipelines",
            BEARER,
            &serde_json::to_string(&pipeline_input(0, TriggerMode::Manual)).unwrap(),
        )
        .await,
        400,
    );
    server.abort();
}

#[tokio::test]
async fn http_pipeline_rejects_duplicate_env_keys() {
    let db = memory_db();
    let project = new_project(&db, "Deploy", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    let pipeline = db.create_pipeline(&input).unwrap();
    input.env = ["TOKEN", "token"]
        .into_iter()
        .map(|key| crate::pipelines::EnvVar {
            key: key.into(),
            value: "valor".into(),
            secret: false,
            ..Default::default()
        })
        .collect();
    let payload = serde_json::to_string(&input).unwrap();
    let (addr, server) = serve(db, Some("segredo")).await;
    let update_path = format!("/api/pipelines/{}", pipeline.id);
    for (method, path) in [("POST", "/api/pipelines"), ("PUT", update_path.as_str())] {
        let response = send(addr, method, path, BEARER, &payload).await;
        assert_status(&response, 400);
        assert_eq!(
            body(&response),
            r#"{"error":"Variável repetida: token","field":"env.1.key"}"#
        );
    }
    server.abort();
}

#[tokio::test]
async fn http_pipeline_update_preserves_exact_legacy_env_keys() {
    let db = memory_db();
    let project = new_project(&db, "Deploy", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.env[0].key = "SERVER-PASS".into();
    let pipeline = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let path = format!("/api/pipelines/{}", pipeline.id);

    input.name = "Deploy renomeado".into();
    let payload = serde_json::to_string(&input).unwrap();
    let response = send(addr, "PUT", &path, BEARER, &payload).await;
    assert_status(&response, 200);
    let saved = db.get_pipeline(pipeline.id, false).unwrap().unwrap();
    assert_eq!(saved.name, input.name);
    assert_eq!(saved.env, input.env);

    input.env.push(crate::pipelines::EnvVar {
        key: "OUTRA-VAR".into(),
        value: "valor".into(),
        secret: false,
        ..Default::default()
    });
    let payload = serde_json::to_string(&input).unwrap();
    let response = send(addr, "PUT", &path, BEARER, &payload).await;
    assert_status(&response, 400);
    let error: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "env.1.key");
    server.abort();
}

#[tokio::test]
async fn http_run_rejects_override_when_legacy_pipeline_has_secret_duplicate() {
    let db = memory_db();
    let project = new_project(&db, "Deploy", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.env.insert(
        0,
        crate::pipelines::EnvVar {
            key: "key".into(),
            value: "público".into(),
            secret: false,
            ..Default::default()
        },
    );
    let pipeline = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db, Some("segredo")).await;
    let response = send(
        addr,
        "POST",
        &format!("/api/pipelines/{}/run", pipeline.id),
        BEARER,
        r#"{"vars":[{"key":"KEY","value":"x"}]}"#,
    )
    .await;
    assert_status(&response, 400);
    assert!(body(&response).contains("Variável secreta"), "{response}");
    server.abort();
}

#[tokio::test]
async fn http_run_validates_input_and_retry_revalidates_it() {
    let db = memory_db();
    let project = new_project(&db, "Deploy", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.env.push(crate::pipelines::EnvVar {
        key: "VERSION".into(),
        value: "1".into(),
        secret: false,
        ..Default::default()
    });
    let pipeline = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let path = format!("/api/pipelines/{}/run", pipeline.id);

    for payload in ["", " \r\n\t "] {
        assert_status(&send(addr, "POST", &path, BEARER, payload).await, 202);
    }
    input.require_comment = Some(true);
    db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
    for (payload, error) in [
        ("", "Comentário obrigatório"),
        (r#"{"comment":"   "}"#, "Comentário obrigatório"),
        (
            r#"{"comment":"deploy\u0000produção"}"#,
            "Comentário com caractere inválido",
        ),
        ("{", "JSON inválido"),
        (
            r#"{"comment":"deploy","vars":[{"key":"key","value":"x"}]}"#,
            "Variável secreta",
        ),
        (
            r#"{"comment":"deploy","vars":[{"key":"OTHER","value":"x"}]}"#,
            "Variável inexistente",
        ),
        (
            r#"{"comment":"deploy","vars":[{"key":"deployer_X","value":"x"}]}"#,
            "Variável reservada",
        ),
        (
            r#"{"comment":"deploy","vars":[{"key":"VERSION","value":"x"},{"key":"version","value":"y"}]}"#,
            "Variável repetida",
        ),
    ] {
        let response = send(addr, "POST", &path, BEARER, payload).await;
        assert_status(&response, 400);
        assert!(body(&response).contains(error), "{response}");
    }
    let response = send(
        addr,
        "POST",
        &path,
        BEARER,
        r#"{"comment":"  deploy\nprodução  ","vars":[{"key":"version","value":"2"}]}"#,
    )
    .await;
    assert_status(&response, 202);
    let run: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(run.comment.as_deref(), Some("deploy\nprodução"));
    assert_eq!(
        run.run_vars,
        [crate::runs::RunVar {
            key: "VERSION".into(),
            value: "2".into()
        }]
    );

    let retry = format!("/api/runs/{}/retry", run.id);
    let response = send(addr, "POST", &retry, BEARER, "").await;
    assert_status(&response, 202);
    let repeated: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(repeated.comment, run.comment);
    assert_eq!(repeated.run_vars, run.run_vars);

    input.env.pop();
    db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
    assert_status(&send(addr, "POST", &retry, BEARER, "").await, 400);

    input.disabled = Some(true);
    db.update_pipeline(pipeline.id, &input).unwrap().unwrap();
    for path in [&path, &retry] {
        let response = send(addr, "POST", path, BEARER, "").await;
        assert_status(&response, 409);
        assert_eq!(body(&response), r#"{"error":"Pipeline desligado"}"#);
    }
    server.abort();
}

#[tokio::test]
async fn http_no_token_still_requires_authentication() {
    let (addr, server) = serve(memory_db(), None).await;
    assert_status(&send(addr, "GET", "/api/projects", "", "").await, 401);
    assert_status(&send(addr, "GET", "/api/projects", BEARER, "").await, 401);
    server.abort();
}

#[tokio::test]
async fn http_admin_reset_revokes_sessions_and_preserves_own_cookie() {
    use crate::users::UserInput;
    use crate::users::password::token_hash;

    let db = memory_db();
    let admin = db
        .create_user(
            &UserInput {
                username: "admin-reset".into(),
                name: "Admin".into(),
                role: Role::Admin,
                active: true,
                password: None,
            },
            "old",
        )
        .unwrap();
    let member = db
        .create_user(
            &UserInput {
                username: "member-reset".into(),
                name: "Member".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "old",
        )
        .unwrap();

    for (id, token) in [
        (admin.id, "atual"),
        (admin.id, "outra"),
        (member.id, "membro"),
    ] {
        db.create_session(id, &token_hash(token), "2999-01-01T00:00:00+00:00")
            .unwrap();
    }
    let (addr, server) = serve(db.clone(), None).await;
    let cookie = "Cookie: deployer_session=atual\r\n";
    let member_path = format!("/api/users/{}", member.id);
    let response = send(
        addr,
        "PUT",
        &member_path,
        cookie,
        r#"{"username":"member-reset","name":"Member","role":"member","password":"senha-nova"}"#,
    )
    .await;
    assert_status(&response, 200);
    assert!(db.session_user(&token_hash("membro")).unwrap().is_none());
    assert!(db.session_user(&token_hash("outra")).unwrap().is_some());

    let admin_path = format!("/api/users/{}", admin.id);
    let response = send(
        addr,
        "PUT",
        &admin_path,
        cookie,
        r#"{"username":"admin-reset","name":"Admin","role":"admin","password":"senha-nova"}"#,
    )
    .await;
    assert_status(&response, 200);
    assert!(db.session_user(&token_hash("outra")).unwrap().is_none());
    assert_status(&send(addr, "GET", "/api/users", cookie, "").await, 200);
    server.abort();
}

#[tokio::test]
async fn http_login_limits_parallel_failures_and_success_resets_counter() {
    use argon2::password_hash::PasswordHasher;

    let db = memory_db();
    let (addr, server) = serve_configured(db.clone(), None, true).await;
    let setup = send(
        addr,
        "POST",
        "/api/auth/setup",
        "X-Setup-Code: ABCDEFGH2345\r\n",
        r#"{"username":"admin","name":"Admin","password":"senha-segura"}"#,
    )
    .await;
    assert_status(&setup, 201);
    assert!(setup.contains("; Max-Age=2592000; Secure\r\n"));
    // Usa um custo reduzido no teste para exercitar varias verificacoes paralelas.
    let admin: User = serde_json::from_str(body(&setup)).unwrap();
    let params = argon2::Params::new(32, 1, 1, None).unwrap();
    let hash = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(b"senha-segura")
        .unwrap()
        .to_string();
    db.set_password(admin.id, &hash, None).unwrap();

    let bad = || {
        send(
            addr,
            "POST",
            "/api/auth/login",
            "",
            r#"{"username":" ADMIN ","password":"errada"}"#,
        )
    };
    let good = || {
        send(
            addr,
            "POST",
            "/api/auth/login",
            "",
            r#"{"username":"admin","password":"senha-segura"}"#,
        )
    };

    let (first, second) = tokio::join!(bad(), bad());
    assert_status(&first, 401);
    assert_status(&second, 401);
    let login = good().await;
    assert_status(&login, 200);
    assert!(login.contains("; Max-Age=2592000; Secure\r\n"));

    let mut failures = tokio::task::JoinSet::new();
    for _ in 0..5 {
        failures.spawn(bad());
    }
    while let Some(response) = failures.join_next().await {
        assert_status(&response.unwrap(), 401);
    }
    let limited = good().await;
    assert_status(&limited, 429);
    assert_eq!(
        body(&limited),
        r#"{"error":"Muitas tentativas. Tente de novo em alguns minutos."}"#
    );

    let payload = r#"{"username":"admin","password":"senha-segura"}"#;
    let other_ip = request_from(
        addr,
        &format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
        "127.0.0.2:0".parse().unwrap(),
    )
    .await;
    assert_status(&other_ip, 200);
    assert_status(&good().await, 429);

    let logout = send(
        addr,
        "POST",
        "/api/auth/logout",
        &session_header(&login),
        "",
    )
    .await;
    assert_status(&logout, 204);
    assert!(logout.contains("; Max-Age=0; Secure\r\n"));
    server.abort();
}

/// Cria o admin pelo codigo de instalacao e troca o hash por um Argon2 barato (testes de login).
async fn setup_cheap_admin(addr: SocketAddr, db: &Db) {
    use argon2::password_hash::PasswordHasher;
    let setup = send(
        addr,
        "POST",
        "/api/auth/setup",
        "X-Setup-Code: ABCDEFGH2345\r\n",
        r#"{"username":"admin","name":"Admin","password":"senha-segura"}"#,
    )
    .await;
    assert_status(&setup, 201);
    let admin: User = serde_json::from_str(body(&setup)).unwrap();
    let params = argon2::Params::new(32, 1, 1, None).unwrap();
    let hash = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(b"senha-segura")
        .unwrap()
        .to_string();
    db.set_password(admin.id, &hash, None).unwrap();
}

async fn login_from(
    addr: SocketAddr,
    source: &str,
    headers: &str,
    username: &str,
    password: &str,
) -> String {
    let payload = format!(r#"{{"username":"{username}","password":"{password}"}}"#);
    request_from(
        addr,
        &format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
        format!("{source}:0").parse().unwrap(),
    )
    .await
}

/// Dispara as tentativas em paralelo (cada falha espera ~1 s) e devolve os status.
async fn parallel_logins(
    addr: SocketAddr,
    source: &'static str,
    headers: &str,
    attempts: Vec<(String, &'static str)>,
) -> Vec<u16> {
    let mut tasks = tokio::task::JoinSet::new();
    for (username, password) in attempts {
        let headers = headers.to_owned();
        tasks.spawn(async move { login_from(addr, source, &headers, &username, password).await });
    }
    let mut statuses = Vec::new();
    while let Some(response) = tasks.join_next().await {
        statuses.push(response.unwrap()[9..12].parse().unwrap());
    }
    statuses
}

#[tokio::test]
async fn http_login_limit_does_not_reveal_existing_users() {
    let db = memory_db();
    let (addr, server) = serve(db.clone(), None).await;
    setup_cheap_admin(addr, &db).await;
    let ip = "127.0.0.1";

    // Falhas com nomes inexistentes diferentes nao freiam outros nomes.
    let ghosts = (0..5).map(|i| (format!("fantasma{i}"), "errada")).collect();
    assert_eq!(parallel_logins(addr, ip, "", ghosts).await, [401; 5]);
    let ghost = login_from(addr, ip, "", "fantasma", "errada").await;
    let admin = login_from(addr, ip, "", "admin", "errada").await;
    assert_status(&ghost, 401);
    assert_status(&admin, 401);
    assert_eq!(body(&ghost), body(&admin));

    // O limite por nome e IP vale igual para quem existe e para quem nao existe.
    let more = ["fantasma", "admin"]
        .into_iter()
        .flat_map(|name| std::iter::repeat_n((name.to_owned(), "errada"), 4))
        .collect();
    assert_eq!(parallel_logins(addr, ip, "", more).await, [401; 8]);
    let ghost = login_from(addr, ip, "", "fantasma", "errada").await;
    let admin = login_from(addr, ip, "", "admin", "senha-segura").await;
    assert_status(&ghost, 429);
    assert_status(&admin, 429);
    assert_eq!(body(&ghost), body(&admin));
    // Outro IP continua entrando.
    assert_status(
        &login_from(addr, "127.0.0.2", "", "admin", "senha-segura").await,
        200,
    );

    // Teto por IP somando todos os nomes: depois dele, existente ou nao, 429.
    let max = crate::users::api::MAX_IP_FAILURES;
    let spray = (0..max).map(|i| (format!("nome{i}"), "errada")).collect();
    assert_eq!(
        parallel_logins(addr, "127.0.0.3", "", spray).await,
        vec![401; max.into()]
    );
    let ghost = login_from(addr, "127.0.0.3", "", "novo", "errada").await;
    let admin = login_from(addr, "127.0.0.3", "", "admin", "senha-segura").await;
    assert_status(&ghost, 429);
    assert_status(&admin, 429);
    assert_eq!(body(&ghost), body(&admin));
    server.abort();
}

#[tokio::test]
async fn http_login_trusted_proxy_uses_forwarded_ip() {
    let forwarded = |ip: &str| format!("X-Forwarded-For: {ip}\r\n");
    let five = || vec![("admin".to_owned(), "errada"); 5];
    let proxy = "127.0.0.1";

    // Sem trusted_proxies o X-Forwarded-For e ignorado (qualquer um poderia forjar).
    let db = memory_db();
    let (addr, server) = serve(db.clone(), None).await;
    setup_cheap_admin(addr, &db).await;
    let statuses = parallel_logins(addr, proxy, &forwarded("203.0.113.5"), five()).await;
    assert_eq!(statuses, [401; 5]);
    let other = forwarded("203.0.113.6");
    assert_status(
        &login_from(addr, proxy, &other, "admin", "senha-segura").await,
        429,
    );
    server.abort();

    // Com o proxy confiavel, cada cliente tem o proprio limite.
    let db = memory_db();
    let running = running_with(crate::setup::config::FileConfig {
        trusted_proxies: Some(vec!["127.0.0.0/8".into()]),
        ..Default::default()
    });
    let (addr, server) = serve_with(db.clone(), None, false, running).await;
    setup_cheap_admin(addr, &db).await;
    let statuses = parallel_logins(addr, proxy, &forwarded("203.0.113.5"), five()).await;
    assert_eq!(statuses, [401; 5]);
    let login = |headers: String| async move {
        login_from(addr, proxy, &headers, "admin", "senha-segura").await
    };
    assert_status(&login(forwarded("203.0.113.5")).await, 429);
    assert_status(&login(forwarded("203.0.113.6")).await, 200);
    // Entrada forjada a esquerda nao escapa: vale a mais a direita que nao e proxy.
    assert_status(&login(forwarded("203.0.113.6, 203.0.113.5")).await, 429);
    assert_status(
        &login(forwarded("203.0.113.5, 203.0.113.6, 127.0.0.9")).await,
        200,
    );
    // Direto no deployer (sem o cabecalho) vale o IP de quem conectou.
    assert_status(&login(String::new()).await, 200);
    server.abort();
}

#[tokio::test]
async fn http_project_webhook_uses_own_secret_and_repository() {
    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let with_secret = |name: &str, repo: Option<&str>, secret: Option<&str>| {
        db.create_project(&ProjectInput {
            name: name.into(),
            description: String::new(),
            repo: repo.map(str::to_owned),
            members: vec![],
            webhook_secret: secret.map(str::to_owned),
        })
        .unwrap()
    };
    let own = with_secret("Proprio", Some("equipe/deploy"), Some("segredo-do-projeto"));
    let other_repo = with_secret("Outro repo", Some("Equipe/Outro"), Some("segredo-do-outro"));
    let no_secret = with_secret("Sem segredo", Some("Equipe/Deploy"), None);
    let any_repo = with_secret("Qualquer", None, Some("segredo-de-qualquer"));
    let pipeline = |project: &Project, edit: fn(&mut PipelineInput)| {
        let mut input = pipeline_input(project.id, TriggerMode::OnPush);
        edit(&mut input);
        db.create_pipeline(&input).unwrap()
    };
    let own_pipeline = pipeline(&own, |_| {});
    let skipped = [
        pipeline(&own, |input| input.trigger = TriggerMode::Manual),
        pipeline(&own, |input| input.disabled = Some(true)),
        pipeline(&own, |input| input.branch = "main".into()),
        pipeline(&other_repo, |_| {}),
        pipeline(&no_secret, |_| {}),
    ];
    let any_pipeline = pipeline(&any_repo, |_| {});
    let signed = |secret: &str, event: &str| {
        format!(
            "X-Gitea-Event: {event}\r\nX-Gitea-Signature: {}\r\n",
            sign(secret, PUSH.as_bytes())
        )
    };
    let hook = |project: &Project| format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    let run_ids = |response: &str| {
        let mut ids: Vec<_> = serde_json::from_str::<Vec<Run>>(body(response))
            .unwrap()
            .iter()
            .map(|run| run.pipeline_id)
            .collect();
        ids.sort_unstable();
        ids
    };

    let response = send(addr, "POST", &hook(&no_secret), &signed("x", "push"), PUSH).await;
    assert_status(&response, 403);
    assert!(body(&response).contains("Webhook do projeto desligado"));
    // Chave desconhecida, fora do formato ou o id do projeto: 404 sem processar.
    for path in [
        "/hooks/0123456789abcdef0123456789abcdef".to_owned(),
        hook(&own).to_uppercase().replace("/HOOKS/", "/hooks/"),
        format!("/hooks/{}", own.id),
        "/hooks/..%2F".to_owned(),
    ] {
        let response = send(addr, "POST", &path, &signed("x", "push"), PUSH).await;
        assert_status(&response, 404);
        assert_eq!(body(&response), r#"{"error":"webhook nao encontrado"}"#);
    }
    // O segredo de outro projeto nao abre este.
    for wrong in ["errado", "segredo-de-qualquer"] {
        assert_status(
            &send(addr, "POST", &hook(&own), &signed(wrong, "push"), PUSH).await,
            401,
        );
    }
    let response = send(
        addr,
        "POST",
        &hook(&own),
        &signed("segredo-do-projeto", "issues"),
        PUSH,
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(body(&response), r#"{"ignored":true,"runs":[]}"#);
    let response = send(
        addr,
        "POST",
        &hook(&other_repo),
        &signed("segredo-do-outro", "push"),
        PUSH,
    )
    .await;
    assert_status(&response, 400);
    assert!(body(&response).contains("Equipe/Deploy"));

    // So o pipeline ligado, "Ao fazer push", do branch e do projeto do hook.
    let response = send(
        addr,
        "POST",
        &hook(&own),
        &signed("segredo-do-projeto", "push"),
        PUSH,
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(run_ids(&response), vec![own_pipeline.id]);
    // Projeto sem `repo` aceita push de qualquer repositorio.
    let response = send(
        addr,
        "POST",
        &hook(&any_repo),
        &signed("segredo-de-qualquer", "push"),
        PUSH,
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(run_ids(&response), vec![any_pipeline.id]);
    for pipeline in &skipped {
        assert!(db.list_runs(Some(pipeline.id), 10).unwrap().is_empty());
    }
    assert_eq!(db.list_runs(Some(own_pipeline.id), 10).unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn http_pipeline_pause_after_failures_and_resume() {
    use crate::infra::db::test_support::user_input;
    use crate::pipelines::store::PauseChange;
    use crate::runs::Status;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(&user_input("membro", "Membro"), "hash")
        .unwrap();
    let outsider = db
        .create_user(&user_input("visitante", "Visitante"), "hash")
        .unwrap();
    for (user, token) in [(member.id, "membro"), (outsider.id, "visitante")] {
        db.create_session(user, &token_hash(token), "2999-01-01T00:00:00+00:00")
            .unwrap();
    }

    let secret = "segredo-de-teste";
    let project = db
        .create_project(&ProjectInput {
            name: "Loja".into(),
            description: String::new(),
            repo: Some("minha-org/loja".into()),
            members: vec![member.id],
            webhook_secret: Some(secret.into()),
        })
        .unwrap();
    let workdir = tempfile::tempdir().unwrap();
    let mut input = pipeline_input(project.id, TriggerMode::OnPush);
    input.name = "Loja".into();
    input.workdir = workdir.path().to_str().unwrap().into();
    input.pause_after_failures = Some(1);
    let pipeline = db.create_pipeline(&input).unwrap();
    let pause = || {
        let run = db
            .create_run(&pipeline, "manual", None, None, None)
            .unwrap();
        db.set_run_status(run.id, Status::Failed).unwrap();
        assert_eq!(
            db.track_run_result(pipeline.id, run.id, Status::Failed)
                .unwrap(),
            PauseChange::Paused { failures: 1 }
        );
        run.id
    };
    let first_id = pause();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let path = format!("/api/pipelines/{}", pipeline.id);
    let resume = format!("{path}/resume");
    let response = send(addr, "GET", &path, BEARER, "").await;
    assert_status(&response, 200);
    let data: Value = serde_json::from_str(body(&response)).unwrap();
    assert!(data["paused_at"].is_string());
    assert_eq!(data["pause_after_failures"], 1);
    assert_eq!(data["paused_failures"], 1);
    assert_eq!(data["paused_run_id"], first_id);
    assert_eq!(data["paused_run_number"], 1);
    assert!(data.get("consecutive_failures").is_none());

    let hook = format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    let payload = PUSH.replace("Equipe/Deploy", "minha-org/loja");
    let headers = format!(
        "X-Gitea-Event: push\r\nX-Gitea-Signature: {}\r\n",
        sign(secret, payload.as_bytes())
    );
    let response = send(addr, "POST", &hook, &headers, &payload).await;
    assert_status(&response, 200);
    assert_eq!(body(&response), "[]");
    assert_eq!(db.list_runs(Some(pipeline.id), 10).unwrap().len(), 1);

    for (cookie, status) in [
        ("Cookie: deployer_session=membro\r\n", 403),
        ("Cookie: deployer_session=visitante\r\n", 404),
    ] {
        assert_status(&send(addr, "POST", &resume, cookie, "").await, status);
    }
    let response = send(addr, "POST", &resume, BEARER, "").await;
    assert_status(&response, 200);
    let resumed: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(resumed["paused_at"], Value::Null);
    assert_eq!(resumed["access"], "manage");
    assert_eq!(resumed["env"][0]["value"], "");
    assert_status(&send(addr, "POST", &resume, BEARER, "").await, 409);

    let wait_for_success = async |run_id| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while db.get_run(run_id).unwrap().unwrap().status != Status::Success {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            db.get_pipeline(pipeline.id, false)
                .unwrap()
                .unwrap()
                .paused_at,
            None
        );
    };
    pause();
    let response = send(addr, "POST", &format!("{path}/run"), BEARER, "").await;
    assert_status(&response, 202);
    let manual: Run = serde_json::from_str(body(&response)).unwrap();
    wait_for_success(manual.id).await;

    let previous = pause();
    let response = send(
        addr,
        "POST",
        &format!("/api/runs/{previous}/retry"),
        BEARER,
        "",
    )
    .await;
    assert_status(&response, 202);
    let retry: Run = serde_json::from_str(body(&response)).unwrap();
    wait_for_success(retry.id).await;

    let response = send(addr, "POST", &hook, &headers, &payload).await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Vec<Run>>(body(&response))
            .unwrap()
            .len(),
        1
    );

    for invalid in [json!(101), json!(-1), json!(1.5), json!(4294967296u64)] {
        let mut payload = json!(input);
        payload["pause_after_failures"] = invalid;
        let response = send(addr, "PUT", &path, BEARER, &payload.to_string()).await;
        assert_status(&response, 400);
        let error: Value = serde_json::from_str(body(&response)).unwrap();
        assert_eq!(error["field"], "pause_after_failures");
    }
    server.abort();
}

#[tokio::test]
async fn http_branch_pattern_webhook_run_and_retry() {
    let db = memory_db();
    let secret = "segredo-de-teste";
    let project = db
        .create_project(&ProjectInput {
            name: "Loja".into(),
            description: String::new(),
            repo: Some("minha-org/loja".into()),
            members: vec![],
            webhook_secret: Some(secret.into()),
        })
        .unwrap();
    let workdir = tempfile::tempdir().unwrap();
    let mut input = pipeline_input(project.id, TriggerMode::OnPush);
    input.branch = " release/* ".into();
    input.workdir = workdir.path().to_str().unwrap().into();
    let (addr, server) = serve(db, Some("segredo")).await;
    let response = send(
        addr,
        "POST",
        "/api/pipelines",
        BEARER,
        &json!(input).to_string(),
    )
    .await;
    assert_status(&response, 201);
    let pipeline: Pipeline = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(pipeline.branch, "release/*");

    let hook = format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    for ref_name in ["release/1.0", "release/a/b", "develop"] {
        let payload = PUSH
            .replace("Equipe/Deploy", "minha-org/loja")
            .replace("refs/heads/develop", &format!("refs/heads/{ref_name}"));
        let headers = format!(
            "X-Gitea-Event: push\r\nX-Gitea-Signature: {}\r\n",
            sign(secret, payload.as_bytes())
        );
        let response = send(addr, "POST", &hook, &headers, &payload).await;
        assert_status(&response, 200);
        let runs: Vec<Run> = serde_json::from_str(body(&response)).unwrap();
        if ref_name == "release/1.0" {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].branch.as_deref(), Some(ref_name));
        } else {
            assert!(runs.is_empty());
        }
    }

    let pipeline_path = format!("/api/pipelines/{}", pipeline.id);
    let run_path = format!("{pipeline_path}/run");
    for request_body in ["", r#"{"branch":"hotfix/1"}"#] {
        let response = send(addr, "POST", &run_path, BEARER, request_body).await;
        assert_status(&response, 400);
        let error: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
        assert_eq!(error["field"], "branch");
    }
    let response = send(
        addr,
        "POST",
        &run_path,
        BEARER,
        r#"{"branch":"release/2.0"}"#,
    )
    .await;
    assert_status(&response, 202);
    let original: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(original.branch.as_deref(), Some("release/2.0"));
    let retry_path = format!("/api/runs/{}/retry", original.id);
    let response = send(addr, "POST", &retry_path, BEARER, "").await;
    assert_status(&response, 202);
    let retry: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(retry.branch, original.branch);

    input.branch = "hotfix/*".into();
    let response = send(
        addr,
        "PUT",
        &pipeline_path,
        BEARER,
        &json!(input).to_string(),
    )
    .await;
    assert_status(&response, 200);
    let response = send(addr, "POST", &retry_path, BEARER, "").await;
    assert_status(&response, 409);
    assert!(
        body(&response)
            .contains("O branch release/2.0 da execução original não casa mais com hotfix/*")
    );

    input.branch = "main".into();
    let response = send(
        addr,
        "PUT",
        &pipeline_path,
        BEARER,
        &json!(input).to_string(),
    )
    .await;
    assert_status(&response, 200);
    let response = send(addr, "POST", &retry_path, BEARER, "").await;
    assert_status(&response, 202);
    let retry: Run = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(retry.branch.as_deref(), Some("main"));

    input.branch = "release/*".into();
    input.schedule = Some("0 3 * * *".into());
    let response = send(
        addr,
        "PUT",
        &pipeline_path,
        BEARER,
        &json!(input).to_string(),
    )
    .await;
    assert_status(&response, 400);
    let error: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "schedule");
    server.abort();
}

#[tokio::test]
async fn http_unsafe_branch_never_runs() {
    let db = memory_db();
    let secret = "segredo-de-teste";
    let project = db
        .create_project(&ProjectInput {
            name: "Loja".into(),
            description: String::new(),
            repo: None,
            members: vec![],
            webhook_secret: Some(secret.into()),
        })
        .unwrap();
    let mut input = pipeline_input(project.id, TriggerMode::OnPush);
    input.branch = "**".into();
    let pipeline = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;

    // Push: 400, nenhuma execucao e o motivo na linha do tempo.
    let hook = format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    for ref_name in ["x$(id)", "a;b", "-x", "a..b", "ação"] {
        let payload = PUSH.replace("refs/heads/develop", &format!("refs/heads/{ref_name}"));
        let headers = format!(
            "X-Gitea-Event: push\r\nX-Gitea-Signature: {}\r\n",
            sign(secret, payload.as_bytes())
        );
        let response = send(addr, "POST", &hook, &headers, &payload).await;
        assert_status(&response, 400);
        assert!(body(&response).contains("Branch do push com caracteres não permitidos"));
    }
    assert!(db.list_runs(Some(pipeline.id), 10).unwrap().is_empty());
    let response = send(
        addr,
        "GET",
        &format!("/api/projects/{}/activity", project.id),
        BEARER,
        "",
    )
    .await;
    assert_status(&response, 200);
    let page: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    for item in items {
        assert_eq!(item["push"]["reason"], "invalid_branch");
        assert_eq!(item["outcome"], "ignored");
    }

    // Executar com padrao: o branch pedido passa pela mesma regra.
    let run_path = format!("/api/pipelines/{}/run", pipeline.id);
    let response = send(addr, "POST", &run_path, BEARER, r#"{"branch":"a|b"}"#).await;
    assert_status(&response, 400);
    let error: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "branch");
    let response = send(
        addr,
        "POST",
        &run_path,
        BEARER,
        r#"{"branch":"release/1.0"}"#,
    )
    .await;
    assert_status(&response, 202);

    // Rodar de novo uma execucao antiga com branch perigoso: 409.
    let old = db
        .create_run_on_branch(&pipeline, "x$(id)", "push", None, None, None)
        .unwrap();
    let response = send(
        addr,
        "POST",
        &format!("/api/runs/{}/retry", old.id),
        BEARER,
        "",
    )
    .await;
    assert_status(&response, 409);
    assert!(body(&response).contains("caracteres não permitidos"));
    server.abort();
}

#[tokio::test]
async fn http_project_webhook_accepts_github_and_gitlab() {
    use crate::pipelines::webhook::tests::GITLAB_PUSH;

    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let project = db
        .create_project(&ProjectInput {
            name: "Deploy".into(),
            description: String::new(),
            repo: Some("Equipe/Deploy".into()),
            members: vec![],
            webhook_secret: Some("segredo-do-projeto".into()),
        })
        .unwrap();
    db.create_pipeline(&pipeline_input(project.id, TriggerMode::OnPush))
        .unwrap();
    let path = format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    let github = |event: &str, body: &str| {
        format!(
            "X-GitHub-Event: {event}\r\nX-Hub-Signature-256: sha256={}\r\n",
            sign("segredo-do-projeto", body.as_bytes())
        )
    };
    let runs = |response: &str| serde_json::from_str::<Vec<Run>>(body(response)).unwrap();

    // GitHub manda um ping ao criar o webhook: 200 sem executar.
    let ping = r#"{"zen":"Keep it logically awesome.","hook_id":1}"#;
    let response = send(addr, "POST", &path, &github("ping", ping), ping).await;
    assert_status(&response, 200);
    assert_eq!(body(&response), r#"{"ignored":true,"runs":[]}"#);
    let response = send(addr, "POST", &path, &github("push", PUSH), PUSH).await;
    assert_status(&response, 200);
    let run = &runs(&response)[0];
    assert_eq!(run.trigger, "push");
    assert_eq!(run.triggered_by.as_deref(), Some("dev"));

    let gitlab = |token: &str| format!("X-Gitlab-Event: Push Hook\r\nX-Gitlab-Token: {token}\r\n");
    assert_status(
        &send(addr, "POST", &path, &gitlab("errado"), GITLAB_PUSH).await,
        401,
    );
    let response = send(
        addr,
        "POST",
        &path,
        &gitlab("segredo-do-projeto"),
        GITLAB_PUSH,
    )
    .await;
    assert_status(&response, 200);
    let run = &runs(&response)[0];
    assert_eq!(run.commit.as_deref(), Some("abcdef01"));
    assert_eq!(run.commit_message.as_deref(), Some("Ultimo commit"));
    assert_eq!(run.triggered_by.as_deref(), Some("dev-gitlab"));
    server.abort();
}

#[tokio::test]
async fn http_project_webhook_secret_is_masked_kept_and_cleared() {
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    for (secret, field) in [
        ("curto", "webhook_secret"),
        ("com espaco 123456789", "webhook_secret"),
    ] {
        let response = send(
            addr,
            "POST",
            "/api/projects",
            BEARER,
            &json!({"name": "P", "webhook_secret": secret}).to_string(),
        )
        .await;
        assert_status(&response, 400);
        assert_eq!(
            serde_json::from_str::<Value>(body(&response)).unwrap()["field"],
            field
        );
    }
    let response = send(
        addr,
        "POST",
        "/api/projects",
        BEARER,
        &json!({"name": "P", "webhook_secret": "segredo-do-projeto"}).to_string(),
    )
    .await;
    assert_status(&response, 201);
    let project: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(project["webhook_secret"], crate::integrations::SECRET_MASK);
    let id = project["id"].as_i64().unwrap();
    let stored = || db.get_project(id).unwrap().unwrap().webhook_secret;
    assert_eq!(stored().as_deref(), Some("segredo-do-projeto"));

    let path = format!("/api/projects/{id}");
    for keep in [
        json!({"name": "P"}),
        json!({"name": "P", "webhook_secret": null}),
        json!({"name": "P", "webhook_secret": crate::integrations::SECRET_MASK}),
    ] {
        let response = send(addr, "PUT", &path, BEARER, &keep.to_string()).await;
        assert_status(&response, 200);
        assert_eq!(stored().as_deref(), Some("segredo-do-projeto"));
    }
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &json!({"name": "P", "webhook_secret": "outro-segredo-123456"}).to_string(),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(stored().as_deref(), Some("outro-segredo-123456"));
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &json!({"name": "P", "webhook_secret": ""}).to_string(),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["webhook_secret"],
        Value::Null
    );
    assert_eq!(stored(), None);

    // A chave da URL e gerada pelo servidor, nao muda ao salvar e so vai para administradores.
    let key = project["webhook_key"].as_str().unwrap();
    assert_eq!(key.len(), 32);
    let member = db
        .create_user(
            &UserInput {
                username: "hook-member".into(),
                name: "Membro".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("hook-member"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let response = send(
        addr,
        "PUT",
        &path,
        BEARER,
        &json!({"name": "P", "members": [member.id], "webhook_key": "0".repeat(32)}).to_string(),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["webhook_key"],
        key
    );
    let cookie = "Cookie: deployer_session=hook-member\r\n";
    let response = send(addr, "GET", &path, cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()["webhook_key"],
        Value::Null
    );
    let response = send(addr, "GET", "/api/projects", cookie, "").await;
    assert_status(&response, 200);
    assert_eq!(
        serde_json::from_str::<Value>(body(&response)).unwrap()[0]["webhook_key"],
        Value::Null
    );
    server.abort();
}

#[tokio::test]
async fn http_pipeline_targets_list_and_forget() {
    use crate::runs::targets::{FileSig, Manifest, TargetRecord};
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(
            &UserInput {
                username: "targets-member".into(),
                name: "Member".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("membro"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let visible = new_project(&db, "Visível", None, vec![member.id]);
    let hidden = new_project(&db, "Oculto", None, vec![]);
    let pipeline = db
        .create_pipeline(&pipeline_input(visible.id, TriggerMode::Manual))
        .unwrap();
    let hidden_pipeline = db
        .create_pipeline(&pipeline_input(hidden.id, TriggerMode::Manual))
        .unwrap();
    let run = db
        .create_run(&pipeline, "manual", None, None, None)
        .unwrap();
    let manifest = Manifest::from([(
        "index.php".to_owned(),
        FileSig {
            size: 1,
            mtime: 1,
            hash: "ab".into(),
        },
    )]);
    db.save_target(&TargetRecord {
        pipeline_id: pipeline.id,
        key: "sftp|1|/repo|/site",
        kind: "sftp",
        action_name: "Envio",
        target: "Servidor:/site",
        commit_sha: Some("abcdef1234"),
        run_id: run.id,
        manifest: &manifest,
    })
    .unwrap();
    let target_id = db.list_targets(pipeline.id).unwrap()[0].id;
    let (addr, server) = serve(db, Some("segredo")).await;
    let cookie = "Cookie: deployer_session=membro\r\n";

    let path = format!("/api/pipelines/{}/targets", pipeline.id);
    let response = send(addr, "GET", &path, cookie, "").await;
    assert_status(&response, 200);
    let listed: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(listed[0]["target"], "Servidor:/site");
    assert_eq!(listed[0]["files"], 1);
    assert_eq!(listed[0]["run_number"], 1);
    assert!(listed[0].get("manifest").is_none());
    let hidden_path = format!("/api/pipelines/{}/targets", hidden_pipeline.id);
    assert_status(&send(addr, "GET", &hidden_path, cookie, "").await, 404);

    let forget = format!("/api/pipelines/{}/targets/{target_id}", pipeline.id);
    assert_status(&send(addr, "DELETE", &forget, cookie, "").await, 403);
    let other = format!("/api/pipelines/{}/targets/{target_id}", hidden_pipeline.id);
    assert_status(&send(addr, "DELETE", &other, BEARER, "").await, 404);
    assert_status(&send(addr, "DELETE", &forget, BEARER, "").await, 204);
    assert_status(&send(addr, "DELETE", &forget, BEARER, "").await, 404);
    let response = send(addr, "GET", &path, BEARER, "").await;
    assert_eq!(body(&response), "[]");
    server.abort();
}

#[tokio::test]
async fn http_runs_expoem_passo_com_erro_ignorado() {
    use crate::infra::db::test_support::action;
    use crate::runs::Status;

    let db = memory_db();
    let project = new_project(&db, "Loja", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.actions = vec![action("Testes"), action("Publicar")];
    let pipeline = db.create_pipeline(&input).unwrap();
    let run = db
        .create_run(&pipeline, "manual", None, None, None)
        .unwrap();
    db.set_step_suppressed(run.id, 0).unwrap();
    db.set_step_status(run.id, 0, Status::Failed, Some(3))
        .unwrap();
    db.set_step_status(run.id, 1, Status::Success, Some(0))
        .unwrap();
    db.set_run_status(run.id, Status::Success).unwrap();

    let (addr, server) = serve(db, Some("segredo")).await;
    for (path, list) in [
        ("/api/runs".to_owned(), true),
        ("/api/runs/latest".to_owned(), true),
        (format!("/api/runs/{}", run.id), false),
    ] {
        let response = send(addr, "GET", &path, BEARER, "").await;
        assert_status(&response, 200);
        let document: serde_json::Value = serde_json::from_str(body(&response)).unwrap();
        let item = if list { &document[0] } else { &document };
        assert_eq!(item["id"], run.id, "{path}");
        assert_eq!(item["status"], "success", "{path}");
        assert_eq!(item["steps"][0]["status"], "failed", "{path}");
        assert_eq!(item["steps"][0]["suppressed"], true, "{path}");
        assert_eq!(item["steps"][1]["suppressed"], false, "{path}");
    }
    server.abort();
}

#[tokio::test]
async fn http_runs_latest_and_member_global_limit() {
    use crate::infra::db::test_support::{action, user_input};
    use crate::users::password::token_hash;

    let db = memory_db();
    let member = db
        .create_user(&user_input("runs-member", "Member"), "hash")
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("membro"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let visible = new_project(&db, "Visible", None, vec![member.id]);
    let hidden = new_project(&db, "Hidden", None, vec![]);
    let mut input = pipeline_input(visible.id, TriggerMode::Manual);
    input.actions = vec![action("build"), action("deploy")];
    let first = db.create_pipeline(&input).unwrap();
    input.name = "Another".into();
    input.actions = vec![action("test")];
    let second = db.create_pipeline(&input).unwrap();
    let hidden = db
        .create_pipeline(&pipeline_input(hidden.id, TriggerMode::Manual))
        .unwrap();

    let first_old = db.create_run(&first, "manual", None, None, None).unwrap();
    let second_latest = db.create_run(&second, "manual", None, None, None).unwrap();
    let first_latest = db.create_run(&first, "manual", None, None, None).unwrap();
    let hidden_latest = db.create_run(&hidden, "manual", None, None, None).unwrap();
    let (addr, server) = serve(db, Some("segredo")).await;
    let cookie = "Cookie: deployer_session=membro\r\n";

    for (path, headers, expected) in [
        (
            "/api/runs/latest",
            BEARER,
            vec![&hidden_latest, &first_latest, &second_latest],
        ),
        (
            "/api/runs/latest",
            cookie,
            vec![&first_latest, &second_latest],
        ),
        (
            "/api/runs?limit=2",
            cookie,
            vec![&first_latest, &second_latest],
        ),
        (
            "/api/runs?limit=3",
            cookie,
            vec![&first_latest, &second_latest, &first_old],
        ),
    ] {
        let response = send(addr, "GET", path, headers, "").await;
        assert_status(&response, 200);
        let runs: Vec<Run> = serde_json::from_str(body(&response)).unwrap();
        assert_eq!(runs.iter().collect::<Vec<_>>(), expected);
    }
    server.abort();
}

#[tokio::test]
async fn http_delete_project_with_integration_conflicts() {
    use crate::integrations::{IntegrationInput, IntegrationKind};

    let db = memory_db();
    let project = new_project(&db, "Project", None, vec![]);
    db.create_integration(&IntegrationInput {
        project_id: Some(project.id),
        kind: IntegrationKind::Ssh,
        name: "Servidor".into(),
        settings: Default::default(),
        secrets: [("password".into(), "senha-ssh".into())].into(),
    })
    .unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let path = format!("/api/projects/{}", project.id);
    let response = send(addr, "DELETE", &path, BEARER, "").await;
    assert_status(&response, 409);
    assert!(body(&response).contains("Remova as integrações do projeto antes de excluí-lo"));
    assert!(db.get_project(project.id).unwrap().is_some());
    server.abort();
}

#[test]
fn create_session_removes_expired_sessions() {
    use crate::infra::db::test_support::user_input;

    let db = memory_db();
    let member = db
        .create_user(&user_input("sessions-member", "Member"), "hash")
        .unwrap();
    db.create_session(member.id, "valid", "2999-01-01T00:00:00+00:00")
        .unwrap();
    db.create_session(member.id, "expired", "2000-01-01T00:00:00+00:00")
        .unwrap();
    assert!(db.session_user("expired").unwrap().is_none());
    db.create_session(member.id, "new", "2999-01-01T00:00:00+00:00")
        .unwrap();

    let conn = db.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT token_hash FROM sessions ORDER BY token_hash")
        .unwrap();
    let hashes = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(hashes, ["new", "valid"]);
}

#[tokio::test]
async fn http_pipeline_timeout_is_saved_exported_and_imported() {
    use serde_json::Value;

    let db = memory_db();
    let project = new_project(&db, "Loja", None, vec![]);
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let mut payload =
        serde_json::to_value(pipeline_input(project.id, TriggerMode::Manual)).unwrap();
    payload["timeout_secs"] = json!(900);
    let response = send(addr, "POST", "/api/pipelines", BEARER, &payload.to_string()).await;
    assert_status(&response, 201);
    let created: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(created["timeout_secs"], 900);
    let id = created["id"].as_i64().unwrap();
    let path = format!("/api/pipelines/{id}");

    // PUT sem o campo mantem o valor gravado.
    payload.as_object_mut().unwrap().remove("timeout_secs");
    payload["name"] = json!("Deploy Loja");
    let response = send(addr, "PUT", &path, BEARER, &payload.to_string()).await;
    assert_status(&response, 200);
    let updated: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(updated["name"], "Deploy Loja");
    assert_eq!(updated["timeout_secs"], 900);
    assert_eq!(
        db.get_pipeline(id, false).unwrap().unwrap().timeout_secs,
        Some(900)
    );

    // Export leva o campo e o import cria com ele.
    let export = send(addr, "GET", &format!("{path}/export"), BEARER, "").await;
    assert_status(&export, 200);
    let document: Value = serde_json::from_str(body(&export)).unwrap();
    assert_eq!(document["pipeline"]["timeout_secs"], 900);
    let request = json!({"project_id": project.id, "name": "Cópia", "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &request.to_string(),
    )
    .await;
    assert_status(&response, 201);
    let imported: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(imported["pipeline"]["timeout_secs"], 900);
    let imported_id = imported["pipeline"]["id"].as_i64().unwrap();
    assert_eq!(
        db.get_pipeline(imported_id, false)
            .unwrap()
            .unwrap()
            .timeout_secs,
        Some(900)
    );

    // Zero remove o limite.
    payload["timeout_secs"] = json!(0);
    let response = send(addr, "PUT", &path, BEARER, &payload.to_string()).await;
    assert_status(&response, 200);
    let cleared: Value = serde_json::from_str(body(&response)).unwrap();
    assert!(cleared["timeout_secs"].is_null(), "{cleared}");
    assert_eq!(
        db.get_pipeline(id, false).unwrap().unwrap().timeout_secs,
        None
    );

    // Sem limite, o export manda null e o import cria sem limite.
    let export = send(addr, "GET", &format!("{path}/export"), BEARER, "").await;
    let document: Value = serde_json::from_str(body(&export)).unwrap();
    assert!(document["pipeline"]["timeout_secs"].is_null());
    let request = json!({"project_id": project.id, "document": document});
    let response = send(
        addr,
        "POST",
        "/api/pipelines/import",
        BEARER,
        &request.to_string(),
    )
    .await;
    assert_status(&response, 201);
    let imported: Value = serde_json::from_str(body(&response)).unwrap();
    assert!(imported["pipeline"]["timeout_secs"].is_null());

    // Acima de 7 dias: 400 no campo.
    payload["timeout_secs"] = json!(604801);
    let response = send(addr, "PUT", &path, BEARER, &payload.to_string()).await;
    assert_status(&response, 400);
    let error: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(error["field"], "timeout_secs");
    assert_eq!(
        error["error"],
        "Tempo limite da execução deve ser de 1 a 604800 segundos (7 dias)"
    );

    // Os runs trazem a marca do estouro.
    let pipeline = db.get_pipeline(id, false).unwrap().unwrap();
    let run = db
        .create_run(&pipeline, "manual", None, None, None)
        .unwrap();
    let run_path = format!("/api/runs/{}", run.id);
    let response = send(addr, "GET", &run_path, BEARER, "").await;
    let document: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(document["timed_out"], false);
    db.set_run_timed_out(run.id).unwrap();
    let response = send(addr, "GET", &run_path, BEARER, "").await;
    let document: Value = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(document["timed_out"], true);
    server.abort();
}

#[tokio::test]
async fn http_pipeline_badge_public_svg() {
    use crate::runs::Status;

    let db = memory_db();
    let project = new_project(&db, "Loja", None, vec![]);
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.name = "Loja".into();
    input.actions = vec![crate::pipelines::Action {
        name: "build".into(),
        script: "echo build".into(),
        ..Default::default()
    }];
    let pipeline = db.create_pipeline(&input).unwrap();
    // O Pipeline devolvido pela criacao nao carrega a chave; ela so existe no banco.
    assert!(pipeline.badge_key.is_none());
    let key = db.badge_key(pipeline.id).unwrap().unwrap();
    assert!(crate::infra::is_random_key(&key));
    let (addr, server) = serve(db.clone(), Some("segredo")).await;

    let path = format!("/badges/{key}.svg");
    // Sem cookie nem Bearer.
    let text = |response: &str| body(response).to_owned();
    let response = send(addr, "GET", &path, "", "").await;
    assert_status(&response, 200);
    let lower = response.to_lowercase();
    assert!(lower.contains("content-type: image/svg+xml; charset=utf-8"));
    let cache = lower
        .lines()
        .find(|line| line.starts_with("cache-control:"))
        .unwrap();
    assert!(cache.contains("no-store") && cache.contains("no-cache"));
    assert!(lower.contains("x-content-type-options: nosniff"));
    assert!(lower.contains("content-security-policy: default-src 'none'"));
    // Os cabecalhos globais nao trocam a CSP do badge (segue funcionando como <img> em outro site).
    assert_eq!(lower.matches("content-security-policy:").count(), 1);
    assert!(!lower.contains("frame-ancestors"));
    assert!(lower.contains("x-frame-options: deny"));
    assert!(lower.contains("referrer-policy: same-origin"));
    assert!(!lower.contains("cross-origin-resource-policy"));
    assert!(text(&response).contains("Loja"));
    assert!(text(&response).contains("sem execuções"));

    let make = |branch: &str, status: Status| {
        let run = db
            .create_run_on_branch(&pipeline, branch, "manual", None, None, None)
            .unwrap();
        db.set_run_status(run.id, status).unwrap();
        run
    };
    let message = |response: &str| {
        let svg = body(response);
        [
            "sucesso com aviso",
            "sucesso",
            "falhou",
            "desligado",
            "pausado",
            "sem execuções",
        ]
        .into_iter()
        .find(|message| svg.contains(&format!(": {message}\"")))
        .map(str::to_owned)
        .unwrap_or_else(|| svg.to_owned())
    };
    make("develop", Status::Success);
    assert_eq!(message(&send(addr, "GET", &path, "", "").await), "sucesso");
    let warned = make("develop", Status::Success);
    db.lock()
        .unwrap()
        .execute(
            "UPDATE run_steps SET suppressed = 1 WHERE run_id = ?1",
            [warned.id],
        )
        .unwrap();
    assert_eq!(
        message(&send(addr, "GET", &path, "", "").await),
        "sucesso com aviso"
    );
    make("develop", Status::Failed);
    assert_eq!(message(&send(addr, "GET", &path, "", "").await), "falhou");
    make("develop", Status::Skipped);
    assert_eq!(message(&send(addr, "GET", &path, "", "").await), "falhou");

    make("release/1", Status::Success);
    let response = send(addr, "GET", &format!("{path}?branch=release%2F1"), "", "").await;
    assert_eq!(message(&response), "sucesso");
    let response = send(addr, "GET", &format!("{path}?branch=outro"), "", "").await;
    assert!(body(&response).contains("sem execuções"));
    let response = send(
        addr,
        "GET",
        &format!("{path}?branch={}", "a".repeat(256)),
        "",
        "",
    )
    .await;
    assert_status(&response, 400);
    assert!(body(&response).contains("branch invalido"));

    // Pausado (apos falhas seguidas) e desligado.
    db.lock()
        .unwrap()
        .execute(
            "UPDATE pipelines SET paused_at = '2024-01-01T00:00:00+00:00' WHERE id = ?1",
            [pipeline.id],
        )
        .unwrap();
    assert_eq!(message(&send(addr, "GET", &path, "", "").await), "pausado");
    db.lock()
        .unwrap()
        .execute(
            "UPDATE pipelines SET disabled = 1 WHERE id = ?1",
            [pipeline.id],
        )
        .unwrap();
    assert_eq!(
        message(&send(addr, "GET", &path, "", "").await),
        "desligado"
    );

    for missing in [
        format!("/badges/{}.svg", "0".repeat(32)),
        format!("/badges/{}.svg", key.to_uppercase()),
        format!("/badges/{}.svg", pipeline.id),
        format!("/badges/{key}"),
        format!("/badges/{key}.png"),
    ] {
        let response = send(addr, "GET", &missing, "", "").await;
        assert_status(&response, 404);
        assert!(
            body(&response).contains("badge nao encontrado"),
            "{missing}"
        );
    }
    server.abort();
}

#[tokio::test]
async fn http_pipeline_badge_key_visibility_and_regenerate() {
    use crate::users::UserInput;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(
            &UserInput {
                username: "badge-member".into(),
                name: "Membro".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash",
        )
        .unwrap();
    db.create_session(
        member.id,
        &token_hash("badge-membro"),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    let project = new_project(&db, "Loja", None, vec![member.id]);
    let pipeline = db
        .create_pipeline(&pipeline_input(project.id, TriggerMode::Manual))
        .unwrap();
    let key = db.badge_key(pipeline.id).unwrap().unwrap();
    let (addr, server) = serve(db, Some("segredo")).await;
    let cookie = "Cookie: deployer_session=badge-membro\r\n";
    let json_of = |response: &str| serde_json::from_str::<Value>(body(response)).unwrap();

    let one = format!("/api/pipelines/{}", pipeline.id);
    let list = format!("/api/pipelines?project={}", project.id);
    let response = send(addr, "GET", &one, BEARER, "").await;
    assert_eq!(json_of(&response)["badge_key"], key);
    let response = send(addr, "GET", &list, BEARER, "").await;
    assert_eq!(json_of(&response)[0]["badge_key"], key);
    for (method, path) in [("GET", &one), ("GET", &list)] {
        let response = send(addr, method, path, cookie, "").await;
        assert_status(&response, 200);
        assert!(!body(&response).contains("badge_key"), "{path}");
        assert!(!body(&response).contains(&key), "{path}");
    }
    let response = send(addr, "POST", &format!("{one}/run"), cookie, "{}").await;
    assert!(!response.contains(&key));
    let export = send(addr, "GET", &format!("{one}/export"), BEARER, "").await;
    assert_status(&export, 200);
    assert!(!body(&export).contains("badge_key"));
    assert!(!body(&export).contains(&key));

    let regenerate = format!("{one}/badge-key");
    assert_status(&send(addr, "POST", &regenerate, cookie, "").await, 403);
    let response = send(addr, "POST", &regenerate, BEARER, "").await;
    assert_status(&response, 200);
    let fresh = json_of(&response)["badge_key"].as_str().unwrap().to_owned();
    assert!(crate::infra::is_random_key(&fresh));
    assert_ne!(fresh, key);
    assert_status(
        &send(addr, "GET", &format!("/badges/{key}.svg"), "", "").await,
        404,
    );
    assert_status(
        &send(addr, "GET", &format!("/badges/{fresh}.svg"), "", "").await,
        200,
    );
    assert_status(
        &send(addr, "POST", "/api/pipelines/9999/badge-key", BEARER, "").await,
        404,
    );
    server.abort();
}

#[tokio::test]
async fn http_project_activity_records_authenticated_pushes() {
    use serde_json::Value;

    let db = memory_db();
    let secret = "segredo-do-projeto";
    let with_secret = |name: &str, secret: Option<&str>| {
        db.create_project(&ProjectInput {
            name: name.into(),
            description: String::new(),
            repo: Some("minha-org/loja".into()),
            members: vec![],
            webhook_secret: secret.map(str::to_owned),
        })
        .unwrap()
    };
    let project = with_secret("Loja", Some(secret));
    let no_secret = with_secret("Sem segredo", None);
    let pipeline = |name: &str, trigger: TriggerMode, disabled: bool| {
        let mut input = pipeline_input(project.id, trigger);
        input.name = name.into();
        input.disabled = Some(disabled);
        db.create_pipeline(&input).unwrap()
    };
    let on = pipeline("Deploy DEV", TriggerMode::OnPush, false);
    let off = pipeline("Deploy desligado", TriggerMode::OnPush, true);
    let paused = pipeline("Deploy pausado", TriggerMode::OnPush, false);
    let manual = pipeline("Deploy manual", TriggerMode::Manual, false);
    db.lock()
        .unwrap()
        .execute(
            "UPDATE pipelines SET paused_at = '2026-12-10T10:00:00-03:00' WHERE id = ?1",
            [paused.id],
        )
        .unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;

    let hook = |project: &Project| format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    let payload = |repo: &str, git_ref: &str, after: &str| {
        PUSH.replace("Equipe/Deploy", repo)
            .replace("refs/heads/develop", git_ref)
            .replace("1234567890abcdef", after)
    };
    let deliver = async |path: &str, secret: &str, event: &str, body: &str| {
        let headers = format!(
            "X-Gitea-Event: {event}\r\nX-Gitea-Signature: {}\r\n",
            sign(secret, body.as_bytes())
        );
        send(addr, "POST", path, &headers, body).await
    };
    let stored = || {
        db.lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM activity", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    let activity = async |query: &str| {
        let path = format!("/api/projects/{}/activity{query}", project.id);
        let response = send(addr, "GET", &path, BEARER, "").await;
        assert_status(&response, 200);
        serde_json::from_str::<Value>(body(&response)).unwrap()
    };
    let latest_push = async || activity("?kind=push").await["items"][0].clone();
    let develop = payload("minha-org/loja", "refs/heads/develop", "1234567890abcdef");

    // Nada que falhe antes de ler um push valido fica registrado.
    let response = deliver(
        "/hooks/0123456789abcdef0123456789abcdef",
        secret,
        "push",
        &develop,
    )
    .await;
    assert_status(&response, 404);
    assert_status(
        &deliver(&hook(&no_secret), secret, "push", &develop).await,
        403,
    );
    assert_status(
        &deliver(&hook(&project), "errado", "push", &develop).await,
        401,
    );
    let response = deliver(&hook(&project), secret, "ping", &develop).await;
    assert_status(&response, 200);
    assert_eq!(body(&response), r#"{"ignored":true,"runs":[]}"#);
    assert_status(&deliver(&hook(&project), secret, "push", "{").await, 400);
    assert_status(
        &deliver(
            &hook(&project),
            secret,
            "push",
            r#"{"ref":"refs/heads/develop"}"#,
        )
        .await,
        400,
    );
    assert_eq!(stored(), 0);
    assert!(activity("").await["items"].as_array().unwrap().is_empty());

    // Push de develop: dispara o ligado e registra os desligados/pausados, sem o Manual.
    let response = deliver(&hook(&project), secret, "push", &develop).await;
    assert_status(&response, 200);
    let runs: Vec<Run> = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].pipeline_id, on.id);
    let page = activity("").await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(page["next_before"], Value::Null);
    let push = &items[0];
    assert_eq!(push["kind"], "push");
    assert_eq!(push["outcome"], "triggered");
    assert_eq!(push["push"]["repository"], "minha-org/loja");
    assert_eq!(push["push"]["ref_type"], "branch");
    assert_eq!(push["push"]["ref_name"], "develop");
    assert_eq!(push["push"]["commit"], "12345678");
    assert_eq!(push["push"]["commit_message"], "Primeira linha");
    assert_eq!(push["push"]["triggered_by"], "dev");
    assert_eq!(push["push"]["reason"], Value::Null);
    let pipelines = push["push"]["pipelines"].as_array().unwrap();
    assert_eq!(pipelines.len(), 3);
    let item = |id: Id| {
        pipelines
            .iter()
            .find(|item| item["pipeline_id"] == id)
            .unwrap_or_else(|| panic!("pipeline {id} fora do push: {pipelines:?}"))
    };
    assert_eq!(item(on.id)["run_id"], runs[0].id);
    assert_eq!(item(on.id)["run_number"], runs[0].number);
    assert_eq!(item(on.id)["name"], "Deploy DEV");
    assert_eq!(item(on.id)["skipped"], Value::Null);
    assert_eq!(item(off.id)["skipped"], "disabled");
    assert_eq!(item(off.id)["run_id"], Value::Null);
    assert_eq!(item(paused.id)["skipped"], "paused");
    assert!(
        pipelines
            .iter()
            .all(|item| item["pipeline_id"] != manual.id)
    );
    let run = &items[1];
    assert_eq!(run["kind"], "run");
    assert_eq!(run["run"]["run_id"], runs[0].id);
    assert_eq!(run["run"]["pipeline_name"], "Deploy DEV");
    assert_eq!(run["run"]["trigger"], "push");
    assert_eq!(run["run"]["branch"], "develop");
    assert_eq!(run["run"]["suppressed"], false);

    // Pushes que nao disparam nada: o motivo fica registrado e a resposta e a de sempre.
    for (git_ref, after, reason) in [
        ("refs/tags/v1", "1234567890abcdef", "tag"),
        (
            "refs/heads/develop",
            "0000000000000000000000000000000000000000",
            "branch_deleted",
        ),
        ("refs/heads/main", "1234567890abcdef", "no_pipeline"),
    ] {
        let body_text = payload("minha-org/loja", git_ref, after);
        let response = deliver(&hook(&project), secret, "push", &body_text).await;
        assert_status(&response, 200);
        assert_eq!(body(&response), "[]");
        let push = latest_push().await;
        assert_eq!(push["push"]["reason"], reason, "{git_ref}");
        assert_eq!(push["outcome"], "ignored");
        assert!(push["push"]["pipelines"].as_array().unwrap().is_empty());
    }
    assert_eq!(latest_push().await["push"]["ref_name"], "main");
    let response = deliver(
        &hook(&project),
        secret,
        "push",
        &payload("minha-org/outra", "refs/heads/develop", "1234567890abcdef"),
    )
    .await;
    assert_status(&response, 400);
    let push = latest_push().await;
    assert_eq!(push["push"]["reason"], "other_repo");
    assert_eq!(push["push"]["repository"], "minha-org/outra");
    assert_eq!(db.list_runs(Some(on.id), 10).unwrap().len(), 1);

    // Com o unico ligado desligado, o push de develop registra all_off.
    db.lock()
        .unwrap()
        .execute("UPDATE pipelines SET disabled = 1 WHERE id = ?1", [on.id])
        .unwrap();
    let response = deliver(&hook(&project), secret, "push", &develop).await;
    assert_status(&response, 200);
    assert_eq!(body(&response), "[]");
    let push = latest_push().await;
    assert_eq!(push["push"]["reason"], "all_off");
    assert_eq!(push["outcome"], "ignored");
    let pipelines = push["push"]["pipelines"].as_array().unwrap();
    assert_eq!(pipelines.len(), 3);
    assert!(pipelines.iter().all(|item| item["run_id"].is_null()));
    assert_eq!(
        activity("?kind=push").await["items"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(stored(), 7);
    server.abort();
}

#[tokio::test]
async fn http_project_activity_visibility_and_pagination() {
    use crate::infra::db::test_support::user_input;
    use crate::users::password::token_hash;
    use serde_json::Value;

    let db = memory_db();
    let member = db
        .create_user(&user_input("membro", "Membro"), "hash")
        .unwrap();
    let outsider = db
        .create_user(&user_input("visitante", "Visitante"), "hash")
        .unwrap();
    for (user, token) in [(member.id, "membro"), (outsider.id, "visitante")] {
        db.create_session(user, &token_hash(token), "2999-01-01T00:00:00+00:00")
            .unwrap();
    }
    let secret = "segredo-de-teste";
    let project = db
        .create_project(&ProjectInput {
            name: "Loja".into(),
            description: String::new(),
            repo: None,
            members: vec![member.id],
            webhook_secret: Some(secret.into()),
        })
        .unwrap();
    let mut input = pipeline_input(project.id, TriggerMode::Manual);
    input.name = "A".into();
    let a = db.create_pipeline(&input).unwrap();
    let mut input = pipeline_input(project.id, TriggerMode::OnPush);
    input.name = "B".into();
    input.branch = "main".into();
    let b = db.create_pipeline(&input).unwrap();
    let (addr, server) = serve(db.clone(), Some("segredo")).await;
    let response = send(
        addr,
        "PUT",
        &format!("/api/pipelines/{}/permissions", b.id),
        BEARER,
        &json!({"member_access": "run", "overrides": [{"user_id": member.id, "level": "none"}]})
            .to_string(),
    )
    .await;
    assert_status(&response, 200);

    let run_a = db.create_run(&a, "manual", None, None, None).unwrap();
    let run_b = db.create_run(&b, "manual", None, None, None).unwrap();
    let hook = format!("/hooks/{}", project.webhook_key.as_deref().unwrap());
    let deliver = async |git_ref: &str| {
        let payload = PUSH.replace("refs/heads/develop", git_ref);
        let headers = format!(
            "X-Gitea-Event: push\r\nX-Gitea-Signature: {}\r\n",
            sign(secret, payload.as_bytes())
        );
        send(addr, "POST", &hook, &headers, &payload).await
    };
    let response = deliver("refs/heads/main").await;
    assert_status(&response, 200);
    let pushed: Vec<Run> = serde_json::from_str(body(&response)).unwrap();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].pipeline_id, b.id);
    assert_status(&deliver("refs/tags/v1").await, 200);

    let member_cookie = "Cookie: deployer_session=membro\r\n";
    let outsider_cookie = "Cookie: deployer_session=visitante\r\n";
    let path = format!("/api/projects/{}/activity", project.id);
    let get = async |auth: &str, query: &str| {
        let response = send(addr, "GET", &format!("{path}{query}"), auth, "").await;
        assert_status(&response, 200);
        serde_json::from_str::<Value>(body(&response)).unwrap()
    };
    // (kind, run_id ou ref_name) de cada item, para comparar listas.
    let summary = |page: &Value| -> Vec<(String, String)> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                let kind = item["kind"].as_str().unwrap().to_owned();
                let key = if kind == "run" {
                    item["run"]["run_id"].to_string()
                } else {
                    item["push"]["ref_name"].as_str().unwrap().to_owned()
                };
                (kind, key)
            })
            .collect()
    };
    let run = |id: Id| ("run".to_owned(), id.to_string());
    let push = |name: &str| ("push".to_owned(), name.to_owned());

    // Membro: runs de A e o push de tag; nada de B nem o push que so disparou B.
    let member_page = get(member_cookie, "").await;
    assert_eq!(summary(&member_page), vec![push("v1"), run(run_a.id)]);
    // Admin: tudo.
    let admin_page = get(BEARER, "").await;
    let everything = vec![
        push("v1"),
        push("main"),
        run(pushed[0].id),
        run(run_b.id),
        run(run_a.id),
    ];
    assert_eq!(summary(&admin_page), everything);
    assert_eq!(admin_page["items"][1]["outcome"], "triggered");
    assert_eq!(admin_page["items"][1]["push"]["pipelines"][0]["name"], "B");
    assert_eq!(admin_page["items"][0]["outcome"], "ignored");

    // Fora do projeto: 404; filtro por tipo e valor invalido.
    let response = send(addr, "GET", &path, outsider_cookie, "").await;
    assert_status(&response, 404);
    assert_eq!(body(&response), r#"{"error":"projeto nao encontrado"}"#);
    assert_status(
        &send(addr, "GET", "/api/projects/9999/activity", BEARER, "").await,
        404,
    );
    assert_eq!(
        summary(&get(BEARER, "?kind=push").await),
        vec![push("v1"), push("main")]
    );
    assert_eq!(
        summary(&get(member_cookie, "?kind=run").await),
        vec![run(run_a.id)]
    );
    assert_status(
        &send(addr, "GET", &format!("{path}?kind=outro"), BEARER, "").await,
        400,
    );

    // Paginacao: segue next_before ate null sem repetir (admin e membro).
    for (auth, limit, expected) in [
        (BEARER, 2, everything.clone()),
        (member_cookie, 1, vec![push("v1"), run(run_a.id)]),
    ] {
        let mut seen = Vec::new();
        let mut before: Option<i64> = None;
        for _ in 0..10 {
            let query = match before {
                Some(id) => format!("?limit={limit}&before={id}"),
                None => format!("?limit={limit}"),
            };
            let page = get(auth, &query).await;
            let items = summary(&page);
            assert!(items.len() <= limit);
            seen.extend(items);
            before = page["next_before"].as_i64();
            if before.is_none() {
                break;
            }
        }
        assert_eq!(before, None);
        assert_eq!(seen, expected);
    }
    let first = get(BEARER, "?limit=2").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["next_before"], first["items"][1]["id"]);
    assert_eq!(
        get(BEARER, "?limit=0").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // `limit` vai no maximo ate 200.
    let tag = crate::activity::PushActivity {
        repository: None,
        ref_type: "tag".into(),
        ref_name: "v0".into(),
        commit: None,
        commit_message: None,
        triggered_by: None,
        reason: Some(crate::activity::PushReason::Tag),
        pipelines: vec![],
    };
    for _ in 0..250 {
        db.record_push(project.id, &tag).unwrap();
    }
    let page = get(BEARER, "?limit=1000").await;
    assert_eq!(page["items"].as_array().unwrap().len(), 200);
    assert!(page["next_before"].is_i64());
    server.abort();
}
