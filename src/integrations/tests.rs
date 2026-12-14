//! Testes da API de integracoes (router completo, banco em memoria, cliente HTTP real).

use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::infra::http::{AppState, router};
use crate::integrations::{IntegrationInput, IntegrationKind, SECRET_MASK};
use crate::pipelines::{Action, ActionKind, PipelineInput, TriggerMode};
use crate::projects::ProjectInput;
use crate::runs::runner::Runner;
use crate::users::password::{new_session_token, token_hash};
use crate::users::{Role, UserInput};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const TOKEN: &str = "token-falso-de-teste";

struct Api {
    db: Db,
    base: String,
    http: reqwest::Client,
    member_cookie: String,
    member_id: Id,
}

async fn start() -> Api {
    let db = Db::open(std::path::Path::new(":memory:")).unwrap();
    let events = Events::new();
    let app = router(AppState {
        runner: Runner::new(db.clone(), events.clone()),
        db: db.clone(),
        events,
        token: Some(TOKEN.into()),
        data_dir: Default::default(),
        setup_code: None,
        running: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Usuario comum com sessao propria, para provar o 403.
    let member = db
        .create_user(
            &UserInput {
                username: "membro".into(),
                name: "Membro".into(),
                role: Role::Member,
                active: true,
                password: None,
            },
            "hash-falso",
        )
        .unwrap();
    let session = new_session_token().unwrap();
    db.create_session(
        member.id,
        &token_hash(&session),
        "2999-01-01T00:00:00+00:00",
    )
    .unwrap();
    Api {
        db,
        base: format!("http://{addr}/api"),
        http: reqwest::Client::new(),
        member_cookie: format!("deployer_session={session}"),
        member_id: member.id,
    }
}

impl Api {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(TOKEN);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn as_member(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Cookie", &self.member_cookie);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

fn ssh_body(name: &str) -> Value {
    json!({
        "kind": "ssh",
        "name": name,
        "settings": {"host": " srv01 ", "username": "deploy", "port": "22"},
        "secrets": {"password": "senha-falsa"},
    })
}

fn discord_body(name: &str, url: &str) -> Value {
    json!({"kind": "discord", "name": name, "secrets": {"url": url}})
}

#[tokio::test]
async fn crud_masks_secrets_and_keeps_or_clears_them() {
    let api = start().await;
    let (status, created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(ssh_body("  Producao  ")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["name"], "Producao");
    assert_eq!(created["settings"]["host"], "srv01");
    assert_eq!(created["secrets"]["password"], SECRET_MASK);
    let id = created["id"].as_i64().unwrap();

    let (_, got) = api
        .call(Method::GET, &format!("/integrations/{id}"), None)
        .await;
    assert_eq!(got["secrets"]["password"], SECRET_MASK);
    let (_, list) = api.call(Method::GET, "/integrations", None).await;
    assert_eq!(list[0]["secrets"]["password"], SECRET_MASK);
    assert!(!list.to_string().contains("senha-falsa"));

    // PUT com mascara (e chave ausente) mantem o valor real.
    let mut body = ssh_body("Producao 2");
    body["secrets"] = json!({"password": SECRET_MASK});
    let (status, updated) = api
        .call(Method::PUT, &format!("/integrations/{id}"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["name"], "Producao 2");
    assert_eq!(
        api.db
            .get_integration(id)
            .unwrap()
            .unwrap()
            .secret("password"),
        "senha-falsa"
    );

    // PUT com "" apaga; sem outro segredo o SSH deixa de ser valido, entao troca por chave.
    let mut body = ssh_body("Producao 2");
    body["secrets"] = json!({"password": "", "private_key": "chave-falsa"});
    let (status, _) = api
        .call(Method::PUT, &format!("/integrations/{id}"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK);
    let stored = api.db.get_integration(id).unwrap().unwrap();
    assert_eq!(stored.secret("password"), "");
    assert_eq!(stored.secret("private_key"), "chave-falsa");

    // Apagar o unico segredo exigido e recusado.
    let mut body = ssh_body("Producao 2");
    body["secrets"] = json!({"private_key": ""});
    let (status, _) = api
        .call(Method::PUT, &format!("/integrations/{id}"), Some(body))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = api
        .call(Method::DELETE, &format!("/integrations/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api
        .call(Method::GET, &format!("/integrations/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call(
            Method::PUT,
            &format!("/integrations/{id}"),
            Some(ssh_body("x")),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn list_filters_by_project() {
    let api = start().await;
    let project = |name: &str| {
        api.db
            .create_project(&ProjectInput {
                name: name.into(),
                description: String::new(),
                repo: None,
                members: vec![],
                webhook_secret: None,
            })
            .unwrap()
    };
    let (a, b) = (project("A"), project("B"));
    let url = "https://discord.example/hook/falso";
    api.call(
        Method::POST,
        "/integrations",
        Some(discord_body("global", url)),
    )
    .await;
    let mut body = discord_body("da A", url);
    body["project_id"] = json!(a.id);
    api.call(Method::POST, "/integrations", Some(body)).await;
    let mut body = discord_body("da B", url);
    body["project_id"] = json!(b.id);
    api.call(Method::POST, "/integrations", Some(body)).await;

    let (_, all) = api.call(Method::GET, "/integrations", None).await;
    assert_eq!(all.as_array().unwrap().len(), 3);
    let (_, only_a) = api
        .call(
            Method::GET,
            &format!("/integrations?project_id={}", a.id),
            None,
        )
        .await;
    let names: Vec<&str> = only_a
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["global", "da A"]);
}

#[tokio::test]
async fn member_gets_403_in_scope_but_404_out_of_scope() {
    let api = start().await;
    let url = "https://discord.example/hook/falso";
    let project = |name: &str, members: Vec<Id>| {
        api.db
            .create_project(&ProjectInput {
                name: name.into(),
                description: String::new(),
                repo: None,
                members,
                webhook_secret: None,
            })
            .unwrap()
    };
    let own = project("Com membro", vec![api.member_id]);
    let other = project("Sem membro", vec![]);
    let create = |name: &str, project_id: Option<Id>| {
        let mut body = discord_body(name, url);
        if let Some(project_id) = project_id {
            body["project_id"] = json!(project_id);
        }
        body
    };
    let (_, own_created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(create("do projeto", Some(own.id))),
        )
        .await;
    let own_id = own_created["id"].as_i64().unwrap();
    let (_, other_created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(create("de outro projeto", Some(other.id))),
        )
        .await;
    let other_id = other_created["id"].as_i64().unwrap();
    let (_, global_created) = api
        .call(Method::POST, "/integrations", Some(create("global", None)))
        .await;
    let global_id = global_created["id"].as_i64().unwrap();

    // Fora do alcance do membro (outro projeto ou global): 404, como se nao existisse.
    let outside_item = format!("/integrations/{other_id}");
    let outside_test = format!("/integrations/{other_id}/test");
    let global_item = format!("/integrations/{global_id}");
    let global_test = format!("/integrations/{global_id}/test");
    for (method, path, body) in [
        (Method::GET, outside_item.as_str(), None),
        (Method::PUT, outside_item.as_str(), Some(create("x", None))),
        (Method::DELETE, outside_item.as_str(), None),
        (Method::POST, outside_test.as_str(), None),
        (Method::GET, global_item.as_str(), None),
        (Method::POST, global_test.as_str(), None),
    ] {
        let (status, error) = api.as_member(method.clone(), path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(
            error["error"], "Integração não encontrada",
            "{method} {path}"
        );
    }

    // Rascunho apontando para integracao fora do alcance: 404 "Integração não encontrada".
    let (status, error) = api
        .as_member(
            Method::POST,
            "/integrations/test",
            Some(json!({"id": other_id, "kind": "discord", "name": "x", "secrets": {"url": url}})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"], "Integração não encontrada");

    // Rascunho com projeto fora do alcance: 404 do projeto.
    let (status, error) = api
        .as_member(
            Method::POST,
            "/integrations/test",
            Some(create("x", Some(other.id))),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"], "projeto nao encontrado");

    // Dentro do alcance, o membro continua sem permissao para ler/mudar/testar (403).
    let item = format!("/integrations/{own_id}");
    let test_saved = format!("/integrations/{own_id}/test");
    let draft = json!({"id": own_id, "kind": "discord", "name": "x", "secrets": {"url": url}});
    for (method, path, body) in [
        (Method::GET, "/integrations".to_owned(), None),
        (
            Method::POST,
            "/integrations".to_owned(),
            Some(create("nova", Some(own.id))),
        ),
        (
            Method::GET,
            format!("/integrations?project_id={}", own.id),
            None,
        ),
        (Method::GET, item.clone(), None),
        (Method::PUT, item.clone(), Some(create("x", Some(own.id)))),
        (Method::DELETE, item.clone(), None),
        (Method::POST, test_saved, None),
        (
            Method::POST,
            "/integrations/test".to_owned(),
            Some(draft.clone()),
        ),
    ] {
        assert_eq!(
            api.as_member(method.clone(), &path, body).await.0,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    // Filtro por projeto que o membro nao ve: 404.
    let (status, _) = api
        .as_member(
            Method::GET,
            &format!("/integrations?project_id={}", other.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Sem credencial nenhuma: 401.
    let response = api
        .http
        .get(format!("{}/integrations", api.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn validation_errors_are_400() {
    let api = start().await;
    let long_name = "n".repeat(81);
    let cases = [
        // nome
        ssh_body("   "),
        ssh_body(&long_name),
        // projeto inexistente
        json!({"kind": "discord", "name": "d", "project_id": 999,
               "secrets": {"url": "https://x.example/h"}}),
        // ssh: sem host, sem usuario, sem senha/chave, porta invalida
        json!({"kind": "ssh", "name": "s", "settings": {"username": "u"}, "secrets": {"password": "p"}}),
        json!({"kind": "ssh", "name": "s", "settings": {"host": "h"}, "secrets": {"password": "p"}}),
        json!({"kind": "ssh", "name": "s", "settings": {"host": "h", "username": "u"}}),
        json!({"kind": "ssh", "name": "s", "settings": {"host": "h", "username": "u", "port": "0"},
               "secrets": {"password": "p"}}),
        json!({"kind": "ssh", "name": "s", "settings": {"host": "h", "username": "u", "port": "70000"},
               "secrets": {"password": "p"}}),
        json!({"kind": "ssh", "name": "s", "settings": {"host": "h", "username": "u", "port": "abc"},
               "secrets": {"password": "p"}}),
        // smtp
        json!({"kind": "smtp", "name": "m", "settings": {"from": "a@b.c"}}),
        json!({"kind": "smtp", "name": "m", "settings": {"host": "h"}}),
        // canais por URL
        json!({"kind": "teams", "name": "t"}),
        discord_body("d", "ftp://x.example"),
        discord_body("d", "nao-e-url"),
        json!({"kind": "slack", "name": "s", "secrets": {"url": "https://"}}),
        // telegram
        json!({"kind": "telegram", "name": "t", "settings": {"chat_id": "1"}}),
        json!({"kind": "telegram", "name": "t", "secrets": {"token": "tk"}}),
        // webhook
        json!({"kind": "webhook", "name": "w"}),
        json!({"kind": "webhook", "name": "w", "settings": {"base_url": "localhost:80"}}),
    ];
    for body in cases {
        let (status, error) = api
            .call(Method::POST, "/integrations", Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            error["error"].as_str().is_some_and(|m| !m.is_empty()),
            "{body}"
        );
    }
    assert!(api.db.list_integrations().unwrap().is_empty());

    // Tipos validos minimos passam.
    for body in [
        json!({"kind": "smtp", "name": "m", "settings": {"host": "h", "from": "a@b.c"}}),
        json!({"kind": "teams", "name": "t", "secrets": {"url": "HTTPS://x.example/h"}}),
        json!({"kind": "telegram", "name": "t", "settings": {"chat_id": "1"}, "secrets": {"token": "tk"}}),
        json!({"kind": "webhook", "name": "w", "settings": {"base_url": "http://localhost:80"}}),
        json!({"kind": "ssh", "name": "k", "settings": {"host": "h", "username": "u"},
               "secrets": {"private_key": "chave-falsa"}}),
    ] {
        let (status, _) = api
            .call(Method::POST, "/integrations", Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    // Corpo invalido / tipo desconhecido.
    let (status, _) = api
        .call(
            Method::POST,
            "/integrations",
            Some(json!({"kind": "ftp", "name": "x"})),
        )
        .await;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn validation_error_points_the_field() {
    let api = start().await;
    let cases = [
        (
            json!({"kind": "webhook", "name": "w", "settings": {"base_url": "https://["}}),
            "base_url",
            "URL base do webhook inválida (use http:// ou https:// com host)",
        ),
        (
            json!({"kind": "smtp", "name": "m",
                   "settings": {"host": "h", "from": "nao e email"}}),
            "from",
            "Remetente (From) inválido: nao e email",
        ),
        (
            json!({"kind": "ssh", "name": "s",
                   "settings": {"host": "srv 01", "username": "u"},
                   "secrets": {"password": "p"}}),
            "host",
            "O host do servidor SSH não pode ter espaços",
        ),
        (
            json!({"kind": "ssh", "name": "s",
                   "settings": {"host": "h", "username": "u", "port": "0"},
                   "secrets": {"password": "p"}}),
            "port",
            "A porta precisa ser um número entre 1 e 65535",
        ),
    ];
    for (body, field, message) in cases {
        let (status, error) = api
            .call(Method::POST, "/integrations", Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(error["field"], field, "{body}");
        assert_eq!(error["error"], message, "{body}");
    }

    // O update aponta o mesmo campo.
    let (_, created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(discord_body("canal", "https://discord.example/h")),
        )
        .await;
    let id = created["id"].as_i64().unwrap();
    let (status, error) = api
        .call(
            Method::PUT,
            &format!("/integrations/{id}"),
            Some(discord_body("canal", "nao-e-url")),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["field"], "url");
    assert_eq!(
        error["error"],
        "URL do webhook inválida (use http:// ou https:// com host)"
    );

    // A rota de teste de conexao (rascunho) usa a mesma validacao.
    let (status, error) = api
        .call(
            Method::POST,
            "/integrations/test",
            Some(json!({"kind": "telegram", "name": "t",
                        "settings": {"chat_id": "1", "api_url": "ftp://x"},
                        "secrets": {"token": "tk"}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["field"], "api_url");
    assert_eq!(
        error["error"],
        "URL da API do Telegram inválida (use http:// ou https:// com host)"
    );
}

#[tokio::test]
async fn delete_is_refused_while_a_pipeline_action_uses_it() {
    let api = start().await;
    let project = api
        .db
        .create_project(&ProjectInput {
            name: "P".into(),
            description: String::new(),
            repo: None,
            members: vec![],
            webhook_secret: None,
        })
        .unwrap();
    let (_, created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(discord_body("canal", "https://discord.example/hook/falso")),
        )
        .await;
    let id = created["id"].as_i64().unwrap();
    // Usada so no grupo "Ao cancelar": ainda assim conta.
    let action: Action = serde_json::from_value(json!({
        "name": "avisa", "kind": "discord", "integration_id": id
    }))
    .unwrap();
    assert_eq!(action.kind, ActionKind::Discord);
    api.db
        .create_pipeline(&PipelineInput {
            project_id: project.id,
            name: "Deploy producao".into(),
            branch: "main".into(),
            trigger: TriggerMode::Manual,
            workdir: ".".into(),
            env: vec![],
            actions: vec![],
            on_failure: vec![],
            on_success: vec![],
            on_recovery: vec![],
            on_cancel: vec![action],
            ..Default::default()
        })
        .unwrap();

    let path = format!("/integrations/{id}");
    let (status, error) = api.call(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(error["error"].as_str().unwrap().contains("Deploy producao"));
    assert!(api.db.get_integration(id).unwrap().is_some());

    // Livre depois que o pipeline some.
    let pipeline = api.db.list_pipelines(true).unwrap().remove(0);
    api.db.delete_pipeline(pipeline.id).unwrap();
    let (status, _) = api.call(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn draft_test_completes_stored_secrets_and_saves_nothing() {
    let api = start().await;
    let url = "https://discord.example/hook/falso";
    let (_, created) = api
        .call(
            Method::POST,
            "/integrations",
            Some(discord_body("canal", url)),
        )
        .await;
    let id = created["id"].as_i64().unwrap();

    // Sem id, a mascara nao vale como URL: validacao recusa apontando o campo.
    let (status, error) = api
        .call(
            Method::POST,
            "/integrations/test",
            Some(discord_body("canal", SECRET_MASK)),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["field"], "url");

    // Com id, o segredo mascarado (ou ausente) e completado com o guardado e o teste roda.
    for body in [
        json!({"id": id, "kind": "discord", "name": "canal", "secrets": {"url": SECRET_MASK}}),
        json!({"id": id, "kind": "discord", "name": "canal"}),
    ] {
        let (status, result) = api
            .call(Method::POST, "/integrations/test", Some(body))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(result["ok"].is_boolean());
        assert!(result["message"].is_string());
        // O segredo real nunca volta na resposta.
        assert!(!result.to_string().contains("hook/falso"));
    }

    // Id inexistente: 404. Nada foi gravado/alterado.
    let (status, _) = api
        .call(
            Method::POST,
            "/integrations/test",
            Some(json!({"id": 999, "kind": "discord", "name": "x", "secrets": {"url": url}})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let list = api.db.list_integrations().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].secret("url"), url);

    // Teste da integracao salva: sempre 200 com TestResult (Err interno vira ok=false).
    let (status, result) = api
        .call(Method::POST, &format!("/integrations/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(result["ok"].is_boolean());
    let (status, _) = api.call(Method::POST, "/integrations/999/test", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn edicao_que_muda_o_destino_exige_digitar_o_segredo_de_novo() {
    let api = start().await;
    let (_, created) = api
        .call(Method::POST, "/integrations", Some(ssh_body("Producao")))
        .await;
    let id = created["id"].as_i64().unwrap();
    let path = format!("/integrations/{id}");
    let with = |settings: Value, secrets: Value| json!({"kind": "ssh", "name": "Producao", "settings": settings, "secrets": secrets});
    let masked = json!({"password": SECRET_MASK});

    // Mesmo destino (caixa do host e porta padrao vazia nao contam): a mascara mantem a senha.
    let same = with(
        json!({"host": "SRV01", "username": "deploy", "port": ""}),
        masked.clone(),
    );
    let (status, _) = api.call(Method::PUT, &path, Some(same)).await;
    assert_eq!(status, StatusCode::OK);

    // Host, porta ou usuario novos com a senha mascarada (ou ausente): 400 no campo da senha,
    // no PUT e no teste de rascunho com id, e nada muda no banco.
    for settings in [
        json!({"host": "atacante.example", "username": "deploy"}),
        json!({"host": "srv01", "username": "deploy", "port": "2222"}),
        json!({"host": "srv01", "username": "root"}),
    ] {
        for secrets in [masked.clone(), json!({})] {
            let body = with(settings.clone(), secrets);
            let (status, error) = api.call(Method::PUT, &path, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(error["field"], "password", "{body}");
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("digite a senha de novo"),
                "{error}"
            );
            let mut draft = body.clone();
            draft["id"] = json!(id);
            let (status, error) = api
                .call(Method::POST, "/integrations/test", Some(draft))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(error["field"], "password", "{body}");
        }
    }
    let stored = api.db.get_integration(id).unwrap().unwrap();
    assert_eq!(stored.setting("host"), "SRV01");
    assert_eq!(stored.setting("username"), "deploy");
    assert_eq!(stored.secret("password"), "senha-falsa");

    // Trocar o tipo reaproveitando o segredo guardado: 400 no campo do tipo.
    let mut ftp = json!({"kind": "ftp", "name": "Producao",
                         "settings": {"host": "SRV01", "username": "deploy"},
                         "secrets": masked.clone()});
    let (status, error) = api.call(Method::PUT, &path, Some(ftp.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["field"], "kind");
    assert_eq!(
        api.db.get_integration(id).unwrap().unwrap().kind,
        IntegrationKind::Ssh
    );

    // Com o segredo digitado de novo, a troca de destino e de tipo passa.
    let novo = with(
        json!({"host": "novo.example", "username": "deploy"}),
        json!({"password": "senha-nova"}),
    );
    let (status, _) = api.call(Method::PUT, &path, Some(novo)).await;
    assert_eq!(status, StatusCode::OK);
    ftp["secrets"] = json!({"password": "senha-ftp"});
    let (status, updated) = api.call(Method::PUT, &path, Some(ftp)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["kind"], "ftp");
    assert_eq!(
        api.db
            .get_integration(id)
            .unwrap()
            .unwrap()
            .secret("password"),
        "senha-ftp"
    );

    // Webhook: mesma origem com outro caminho mantem o cabecalho; outra origem exige digitar.
    let webhook = |base: &str| {
        json!({"kind": "webhook", "name": "w", "settings": {"base_url": base},
               "secrets": {"auth_header": SECRET_MASK}})
    };
    let mut body = webhook("https://api.example/v1");
    body["secrets"]["auth_header"] = json!("Bearer falso");
    let (_, created) = api.call(Method::POST, "/integrations", Some(body)).await;
    let path = format!("/integrations/{}", created["id"].as_i64().unwrap());
    let (status, _) = api
        .call(
            Method::PUT,
            &path,
            Some(webhook("https://API.example:443/v2")),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, error) = api
        .call(
            Method::PUT,
            &path,
            Some(webhook("https://outro.example/v2")),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["field"], "auth_header");
}

#[tokio::test]
async fn put_com_host_key_vazia_mantem_a_chave_e_so_esquece_com_pedido_explicito() {
    let api = start().await;
    let mut body = ssh_body("Producao");
    body["settings"]["host_key"] = json!("SHA256:guardada");
    let (_, created) = api.call(Method::POST, "/integrations", Some(body)).await;
    let id = created["id"].as_i64().unwrap();
    let path = format!("/integrations/{id}");
    let host_key = || {
        api.db
            .get_integration(id)
            .unwrap()
            .unwrap()
            .setting("host_key")
            .to_owned()
    };

    // Vazia, so espacos ou ausente: a chave guardada fica.
    for host_key_sent in [Some(""), Some("  "), None] {
        let mut body = ssh_body("Producao");
        body["secrets"] = json!({"password": SECRET_MASK});
        if let Some(sent) = host_key_sent {
            body["settings"]["host_key"] = json!(sent);
        }
        let (status, updated) = api.call(Method::PUT, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["settings"]["host_key"], "SHA256:guardada");
        assert_eq!(host_key(), "SHA256:guardada");
    }

    // Outra chave informada substitui.
    let mut body = ssh_body("Producao");
    body["settings"]["host_key"] = json!("SHA256:nova");
    api.call(Method::PUT, &path, Some(body)).await;
    assert_eq!(host_key(), "SHA256:nova");

    // So o pedido explicito ("Esquecer chave") apaga.
    let mut body = ssh_body("Producao");
    body["settings"]["host_key"] = json!("");
    body["forget_host_key"] = json!(true);
    let (status, _) = api.call(Method::PUT, &path, Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(host_key(), "");
}

fn validation_input(
    kind: IntegrationKind,
    settings: &[(&str, &str)],
    secrets: &[(&str, &str)],
) -> IntegrationInput {
    let map = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<String, String>>()
    };
    IntegrationInput {
        project_id: None,
        kind,
        name: "Integração".into(),
        settings: map(settings),
        secrets: map(secrets),
    }
}

fn named(mut input: IntegrationInput, name: &str) -> IntegrationInput {
    input.name = name.to_owned();
    input
}

fn validation_error(input: &IntegrationInput) -> (String, String) {
    let error = crate::integrations::validate_input(input, &BTreeMap::new())
        .expect_err("a entrada deveria ser recusada");
    (error.field, error.message)
}

fn ssh_input() -> IntegrationInput {
    validation_input(
        IntegrationKind::Ssh,
        &[("host", "srv01"), ("username", "deploy"), ("port", "22")],
        &[("password", "senha-falsa")],
    )
}

fn smtp_input() -> IntegrationInput {
    validation_input(
        IntegrationKind::Smtp,
        &[("host", "smtp.exemplo"), ("from", "a@b.c")],
        &[],
    )
}

fn ftp_input() -> IntegrationInput {
    validation_input(
        IntegrationKind::Ftp,
        &[("host", "ftp.exemplo.com"), ("username", "deploy")],
        &[("password", "senha-falsa")],
    )
}

#[tokio::test]
async fn ftp_integration_masks_password_and_tests_without_server() {
    let api = start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let password = "senha-falsa-ftp-api";
    let mut body = json!({
        "kind": "ftp",
        "name": "Servidor FTP",
        "settings": {"host": "127.0.0.1", "username": "deploy", "port": port.to_string()},
        "secrets": {"password": password},
    });
    let (status, created) = api
        .call(Method::POST, "/integrations", Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["secrets"]["password"], SECRET_MASK);
    let id = created["id"].as_i64().unwrap();
    let path = format!("/integrations/{id}");
    let (status, got) = api.call(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["kind"], "ftp");
    assert_eq!(got["secrets"]["password"], SECRET_MASK);

    body["secrets"]["password"] = json!(SECRET_MASK);
    let (status, _) = api.call(Method::PUT, &path, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);
    body["id"] = json!(id);
    for (path, body) in [
        (format!("{path}/test"), None),
        ("/integrations/test".to_owned(), Some(body)),
    ] {
        let (status, result) = api.call(Method::POST, &path, body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["ok"], false);
        assert!(
            result["message"]
                .as_str()
                .unwrap()
                .contains("Falha ao conectar")
        );
        assert!(!result.to_string().contains(password));
    }
}

#[test]
fn validate_input_reports_the_field_and_message_of_each_rule() {
    let cases: Vec<(IntegrationInput, &str, String)> = vec![
        // nome
        (
            named(ssh_input(), "   "),
            "name",
            "Informe o nome da integração".into(),
        ),
        (
            named(ssh_input(), &"n".repeat(81)),
            "name",
            "O nome da integração pode ter até 80 caracteres".into(),
        ),
        // URL do webhook (teams/discord/slack)
        (
            validation_input(IntegrationKind::Discord, &[], &[("url", "https://[")]),
            "url",
            "URL do webhook inválida (use http:// ou https:// com host)".into(),
        ),
        (
            validation_input(IntegrationKind::Discord, &[], &[("url", "https://")]),
            "url",
            "URL do webhook inválida (use http:// ou https:// com host)".into(),
        ),
        (
            validation_input(IntegrationKind::Slack, &[], &[("url", "ftp://x.example")]),
            "url",
            "URL do webhook inválida (use http:// ou https:// com host)".into(),
        ),
        (
            validation_input(IntegrationKind::Teams, &[], &[("url", "   ")]),
            "url",
            "Informe a URL do webhook".into(),
        ),
        // URL base do webhook generico
        (
            validation_input(
                IntegrationKind::Webhook,
                &[("base_url", "localhost:80")],
                &[],
            ),
            "base_url",
            "URL base do webhook inválida (use http:// ou https:// com host)".into(),
        ),
        (
            validation_input(IntegrationKind::Webhook, &[("base_url", "")], &[]),
            "base_url",
            "Informe a URL base do webhook".into(),
        ),
        // cabecalhos do webhook generico
        (
            validation_input(
                IntegrationKind::Webhook,
                &[
                    ("base_url", "https://x.example"),
                    ("headers", "X-A: 1\nsem dois pontos"),
                ],
                &[],
            ),
            "headers",
            "Cabeçalho inválido (use \"Nome: valor\"): sem dois pontos".into(),
        ),
        (
            validation_input(
                IntegrationKind::Webhook,
                &[
                    ("base_url", "https://x.example"),
                    ("headers", "Nome inválido!: x"),
                ],
                &[],
            ),
            "headers",
            "Nome de cabeçalho inválido: Nome inválido!".into(),
        ),
        (
            validation_input(
                IntegrationKind::Webhook,
                &[
                    ("base_url", "https://x.example"),
                    ("headers", "X-A: valor\rcom controle"),
                ],
                &[],
            ),
            "headers",
            "Valor inválido no cabeçalho X-A".into(),
        ),
        // URL opcional da API do Telegram
        (
            validation_input(
                IntegrationKind::Telegram,
                &[("chat_id", "1"), ("api_url", "ftp://x.example")],
                &[("token", "tk")],
            ),
            "api_url",
            "URL da API do Telegram inválida (use http:// ou https:// com host)".into(),
        ),
        // smtp: from e tls
        (
            validation_input(IntegrationKind::Smtp, &[("host", "h")], &[]),
            "from",
            "Informe o remetente (From) do e-mail".into(),
        ),
        (
            validation_input(
                IntegrationKind::Smtp,
                &[("host", "h"), ("from", "nao e email")],
                &[],
            ),
            "from",
            "Remetente (From) inválido: nao e email".into(),
        ),
        (
            validation_input(
                IntegrationKind::Smtp,
                &[("host", "h"), ("from", "a@b.c"), ("tls", "ssl")],
                &[],
            ),
            "tls",
            "Modo TLS inválido (use starttls, tls ou none)".into(),
        ),
        // porta (smtp e ssh)
        (
            validation_input(
                IntegrationKind::Smtp,
                &[("host", "h"), ("from", "a@b.c"), ("port", "0")],
                &[],
            ),
            "port",
            "A porta precisa ser um número entre 1 e 65535".into(),
        ),
        (
            validation_input(
                IntegrationKind::Ssh,
                &[("host", "h"), ("username", "u"), ("port", "70000")],
                &[("password", "p")],
            ),
            "port",
            "A porta precisa ser um número entre 1 e 65535".into(),
        ),
        // ssh: host com espacos, campos obrigatorios
        (
            validation_input(
                IntegrationKind::Ssh,
                &[("host", "srv 01"), ("username", "u")],
                &[("password", "p")],
            ),
            "host",
            "O host do servidor SSH não pode ter espaços".into(),
        ),
        (
            validation_input(
                IntegrationKind::Ssh,
                &[("host", "   "), ("username", "u")],
                &[("password", "p")],
            ),
            "host",
            "Informe o host do servidor SSH".into(),
        ),
        (
            validation_input(IntegrationKind::Ssh, &[("host", "h")], &[("password", "p")]),
            "username",
            "Informe o usuário do servidor SSH".into(),
        ),
        (
            validation_input(
                IntegrationKind::Ssh,
                &[("host", "h"), ("username", "u")],
                &[],
            ),
            "password",
            "Informe a senha ou a chave privada do servidor SSH".into(),
        ),
        // smtp: host obrigatorio
        (
            validation_input(IntegrationKind::Smtp, &[("from", "a@b.c")], &[]),
            "host",
            "Informe o host do servidor SMTP".into(),
        ),
        // telegram: token e chat_id obrigatorios
        (
            validation_input(IntegrationKind::Telegram, &[("chat_id", "1")], &[]),
            "token",
            "Informe o token do bot do Telegram".into(),
        ),
        (
            validation_input(IntegrationKind::Telegram, &[], &[("token", "tk")]),
            "chat_id",
            "Informe o chat_id do Telegram".into(),
        ),
    ];
    for (input, field, message) in cases {
        let (got_field, got_message) = validation_error(&input);
        assert_eq!(got_field, field, "{message}");
        assert_eq!(got_message, message);
    }

    for (field, value, message) in [
        ("host", "", "Informe o host do servidor FTP"),
        (
            "host",
            "ftp exemplo.com",
            "O host do servidor FTP não pode ter espaços",
        ),
        ("username", "", "Informe o usuário do servidor FTP"),
        (
            "username",
            "deploy\n",
            "O usuário do servidor FTP não pode ter quebras de linha",
        ),
        ("password", "", "Informe a senha do servidor FTP"),
        (
            "password",
            "senha\0",
            "A senha do servidor FTP não pode ter quebras de linha",
        ),
        (
            "tls",
            "ssl",
            "Segurança inválida (use explicit, implicit ou none)",
        ),
        (
            "verify_cert",
            "sim",
            "Verificar certificado deve ser true ou false",
        ),
        (
            "mode",
            "outro",
            "Modo de conexão inválido (use passive ou active)",
        ),
        (
            "timeout_secs",
            "601",
            "O tempo limite precisa ser um número de 1 a 600 segundos",
        ),
    ] {
        let mut input = ftp_input();
        let fields = if field == "password" {
            &mut input.secrets
        } else {
            &mut input.settings
        };
        fields.insert(field.into(), value.into());
        assert_eq!(validation_error(&input), (field.into(), message.into()));
    }
}

#[test]
fn validate_input_accepts_usable_values() {
    let valid = [
        ftp_input(),
        validation_input(
            IntegrationKind::Ftp,
            &[
                ("host", "[::1]"),
                ("username", "deploy"),
                ("tls", "implicit"),
                ("port", "990"),
                ("verify_cert", "false"),
                ("mode", "active"),
                ("timeout_secs", "60"),
            ],
            &[("password", "senha-falsa")],
        ),
        ssh_input(),
        validation_input(
            IntegrationKind::Ssh,
            &[("host", "h"), ("username", "u")],
            &[("private_key", "chave-falsa")],
        ),
        // tls vazio usa o padrao do conector (starttls)
        smtp_input(),
        validation_input(
            IntegrationKind::Smtp,
            &[
                ("host", "h"),
                ("from", "Deployer <d@x.com>"),
                ("tls", "starttls"),
            ],
            &[("password", "p")],
        ),
        validation_input(
            IntegrationKind::Smtp,
            &[
                ("host", "h"),
                ("from", "a@b.c"),
                ("tls", "tls"),
                ("port", "465"),
            ],
            &[],
        ),
        validation_input(
            IntegrationKind::Smtp,
            &[("host", "h"), ("from", "a@b.c"), ("tls", "none")],
            &[],
        ),
        validation_input(
            IntegrationKind::Teams,
            &[],
            &[("url", "HTTPS://x.example/h")],
        ),
        validation_input(
            IntegrationKind::Discord,
            &[],
            &[("url", "https://discord.example/h")],
        ),
        validation_input(
            IntegrationKind::Slack,
            &[],
            &[("url", "http://127.0.0.1:8080/h")],
        ),
        // api_url e opcional
        validation_input(
            IntegrationKind::Telegram,
            &[("chat_id", "1"), ("api_url", "")],
            &[("token", "tk")],
        ),
        validation_input(
            IntegrationKind::Telegram,
            &[("chat_id", "1"), ("api_url", "https://api.telegram.org")],
            &[("token", "tk")],
        ),
        validation_input(
            IntegrationKind::Webhook,
            &[("base_url", "http://localhost:80")],
            &[],
        ),
        validation_input(
            IntegrationKind::Webhook,
            &[
                ("base_url", "https://x.example"),
                ("headers", "X-A: 1\n\nX-B: dois:2"),
            ],
            &[],
        ),
        named(ssh_input(), &"n".repeat(80)),
    ];
    for input in valid {
        crate::integrations::validate_input(&input, &BTreeMap::new())
            .unwrap_or_else(|error| panic!("recusou {} com {:?}", error.field, error.message));
    }
}

#[test]
fn validate_input_trims_settings_and_merges_secrets() {
    let input = IntegrationInput {
        project_id: None,
        kind: IntegrationKind::Ssh,
        name: " a ".into(),
        settings: BTreeMap::from([
            ("host".to_owned(), "  h ".to_owned()),
            ("username".to_owned(), "u".to_owned()),
        ]),
        secrets: BTreeMap::from([("password".to_owned(), SECRET_MASK.to_owned())]),
    };
    let stored = BTreeMap::from([("password".to_owned(), "real-falso".to_owned())]);
    let (normalized, secrets) = crate::integrations::validate_input(&input, &stored).unwrap();
    assert_eq!(normalized.name, "a");
    assert_eq!(normalized.settings["host"], "h");
    assert_eq!(secrets["password"], "real-falso");
    assert!(crate::integrations::validate_input(&input, &BTreeMap::new()).is_err());
}

#[test]
fn check_kept_secrets_compara_o_destino_com_os_padroes_e_a_criptografia() {
    use crate::integrations::{Integration, check_kept_secrets};
    let saved = |input: IntegrationInput| Integration {
        id: 1,
        project_id: None,
        kind: input.kind,
        name: input.name,
        settings: input.settings,
        secrets: input.secrets,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let masked = &[("password", SECRET_MASK)];
    let field = |current: &Integration, input: &IntegrationInput| {
        check_kept_secrets(current, input)
            .err()
            .map(|error| error.field)
    };

    // FTP: porta vazia = 21 (990 com TLS implicito); trocar para implicito com a porta padrao
    // muda a porta efetiva.
    let ftp = saved(validation_input(
        IntegrationKind::Ftp,
        &[
            ("host", "ftp.exemplo.com"),
            ("username", "deploy"),
            ("tls", "explicit"),
        ],
        &[("password", "real-falso")],
    ));
    let edit = |settings: &[(&str, &str)], secrets: &[(&str, &str)]| {
        validation_input(IntegrationKind::Ftp, settings, secrets)
    };
    let base = [("host", "ftp.exemplo.com"), ("username", "deploy")];
    let same: Option<&str> = None;
    let cases = [
        (vec![("port", "21"), ("tls", "explicit")], same),
        (vec![("tls", "implicit")], Some("password")),
        (vec![("tls", "implicit"), ("port", "21")], same),
        (vec![("tls", "none")], Some("password")),
        (vec![("verify_cert", "false")], Some("password")),
        (vec![("verify_cert", "true"), ("mode", "active")], same),
    ];
    for (extra, expected) in cases {
        let settings: Vec<(&str, &str)> = base.iter().copied().chain(extra.clone()).collect();
        assert_eq!(
            field(&ftp, &edit(&settings, masked)).as_deref(),
            expected,
            "{extra:?}"
        );
        // Segredo digitado de novo (ou apagado de proposito) sempre passa.
        assert_eq!(field(&ftp, &edit(&settings, &[("password", "nova")])), None);
    }

    // FTP ja sem TLS: religar nao e enfraquecer; desligar a verificacao sem TLS nao muda nada.
    let plain = saved(validation_input(
        IntegrationKind::Ftp,
        &[("host", "h"), ("username", "u"), ("tls", "none")],
        &[("password", "real-falso")],
    ));
    for extra in [("tls", "none"), ("verify_cert", "false")] {
        let input = edit(
            &[("host", "h"), ("username", "u"), ("tls", "none"), extra],
            masked,
        );
        assert_eq!(field(&plain, &input), None, "{extra:?}");
    }

    // SMTP: porta vazia = 587 (465 com tls); tirar a criptografia com a senha guardada recusa.
    let smtp = saved(validation_input(
        IntegrationKind::Smtp,
        &[
            ("host", "smtp.exemplo"),
            ("from", "a@b.c"),
            ("tls", "tls"),
            ("port", "465"),
        ],
        &[("password", "real-falso")],
    ));
    let smtp_edit = |settings: &[(&str, &str)]| {
        validation_input(
            IntegrationKind::Smtp,
            &[
                [("host", "smtp.exemplo"), ("from", "outro@b.c")].as_slice(),
                settings,
            ]
            .concat(),
            masked,
        )
    };
    assert_eq!(field(&smtp, &smtp_edit(&[("tls", "tls")])), None);
    assert_eq!(
        field(&smtp, &smtp_edit(&[("tls", "none"), ("port", "465")])).as_deref(),
        Some("password")
    );
    assert_eq!(
        field(&smtp, &smtp_edit(&[("tls", "starttls")])).as_deref(),
        Some("password")
    );

    // Telegram: api_url vazia = api.telegram.org; outra origem leva o token junto.
    let telegram = saved(validation_input(
        IntegrationKind::Telegram,
        &[("chat_id", "1")],
        &[("token", "real-falso")],
    ));
    let telegram_edit = |api_url: &str| {
        validation_input(
            IntegrationKind::Telegram,
            &[("chat_id", "2"), ("api_url", api_url)],
            &[("token", SECRET_MASK)],
        )
    };
    assert_eq!(
        field(&telegram, &telegram_edit("https://api.telegram.org/")),
        None
    );
    assert_eq!(
        field(&telegram, &telegram_edit("https://proxy.example")).as_deref(),
        Some("token")
    );

    // SSH com chave: a primeira chave reaproveitada e a apontada; senha vazia nao conta.
    let ssh = saved(validation_input(
        IntegrationKind::Ssh,
        &[("host", "srv01"), ("username", "deploy")],
        &[
            ("private_key", "chave-falsa"),
            ("passphrase", "frase-falsa"),
        ],
    ));
    let moved = validation_input(
        IntegrationKind::Ssh,
        &[("host", "srv02"), ("username", "deploy")],
        &[("password", ""), ("private_key", SECRET_MASK)],
    );
    assert_eq!(field(&ssh, &moved).as_deref(), Some("private_key"));
    let moved = validation_input(
        IntegrationKind::Ssh,
        &[("host", "srv02"), ("username", "deploy")],
        &[("private_key", "outra-chave")],
    );
    assert_eq!(field(&ssh, &moved).as_deref(), Some("passphrase"));

    // Canais por URL: a URL e o proprio segredo; nao ha destino separado para comparar.
    let discord = saved(validation_input(
        IntegrationKind::Discord,
        &[],
        &[("url", "https://discord.example/h")],
    ));
    let renamed = named(
        validation_input(IntegrationKind::Discord, &[], &[("url", SECRET_MASK)]),
        "outro",
    );
    assert_eq!(field(&discord, &renamed), None);
    let slack = validation_input(IntegrationKind::Slack, &[], &[("url", SECRET_MASK)]);
    assert_eq!(field(&discord, &slack).as_deref(), Some("kind"));
}
