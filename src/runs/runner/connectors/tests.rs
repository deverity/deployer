//! Testes dos conectores de canal: webhook, Discord, Slack, e-mail e teste das integracoes.
//! Servidores HTTP e SMTP falsos em 127.0.0.1 gravam o que recebem.

use super::*;
use crate::infra::db::Db;
use crate::infra::events::Events;
use crate::pipelines::{PipelineInput, TriggerMode};
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

// ---------- servidor HTTP falso ----------

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HeaderMap,
    body: String,
}

type Requests = Arc<Mutex<Vec<Seen>>>;

async fn http_server(status: u16, reply: &'static str) -> (String, Requests) {
    let requests = Requests::default();
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let received = received.clone();
            async move {
                received.lock().unwrap().push(Seen {
                    method: method.to_string(),
                    path: uri.to_string(),
                    headers,
                    body: String::from_utf8_lossy(&body).into_owned(),
                });
                (StatusCode::from_u16(status).unwrap(), reply)
            }
        },
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, requests)
}

// ---------- harness ----------

struct Harness {
    runner: Runner,
    pipeline: Pipeline,
    run_id: Id,
    next_step: std::sync::atomic::AtomicUsize,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.sqlite")).unwrap();
        let pipeline = db
            .create_pipeline(&PipelineInput {
                project_id: 1,
                name: "Site".into(),
                branch: "main".into(),
                trigger: TriggerMode::Manual,
                workdir: dir.path().to_str().unwrap().into(),
                env: vec![],
                actions: vec![Action::default()],
                on_failure: vec![],
                on_success: vec![],
                on_recovery: vec![],
                on_cancel: vec![],
                ..Default::default()
            })
            .unwrap();
        let run = db
            .create_run(
                &pipeline,
                "manual",
                Some("ana"),
                Some("abc1234"),
                Some("msg"),
            )
            .unwrap();
        Self {
            runner: Runner::new(db, Events::new()),
            pipeline,
            run_id: run.id,
            next_step: Default::default(),
            _dir: dir,
        }
    }

    /// Roda o conector da acao e devolve (codigo, linhas do log "stream: texto").
    async fn run(
        &self,
        action: Action,
        integration: Option<Integration>,
        extra_env: &[(&str, &str)],
    ) -> (Option<i32>, Vec<String>) {
        let run = self.runner.db.get_run(self.run_id).unwrap().unwrap();
        let mut env = self.runner.action_env(&self.pipeline, &run);
        env.extend(
            extra_env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        let mut secrets: Vec<&str> = integration
            .iter()
            .flat_map(|i| i.secrets.values().map(String::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        // um passo novo por chamada (o log ignora seq repetido no mesmo passo)
        let step = self
            .next_step
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let log = self.runner.step_log(self.run_id, step, &secrets);
        let signal = Notify::new();
        let ctx = ActionCtx {
            runner: &self.runner,
            run_id: self.run_id,
            pipeline: &self.pipeline,
            action: &action,
            env: &env,
            log: &log,
            signal: &signal,
            integration: integration.as_ref(),
        };
        let code = self.runner.run_connector(&ctx).await.unwrap();
        let lines = self
            .runner
            .db
            .get_logs(self.run_id, step, 0)
            .unwrap()
            .into_iter()
            .map(|l| format!("{}: {}", l.stream, l.text))
            .collect();
        (code, lines)
    }
}

fn integration(
    kind: IntegrationKind,
    settings: &[(&str, &str)],
    secrets: &[(&str, &str)],
) -> Integration {
    let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    Integration {
        id: 1,
        project_id: None,
        kind,
        name: "Canal de teste".into(),
        settings: map(settings),
        secrets: map(secrets),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn json_body(seen: &Seen) -> serde_json::Value {
    serde_json::from_str(&seen.body).unwrap()
}

fn header<'a>(seen: &'a Seen, name: &str) -> &'a str {
    seen.headers
        .get(name)
        .map(|v| v.to_str().unwrap())
        .unwrap_or("")
}

// ---------- webhook ----------

#[tokio::test]
async fn webhook_post_with_body_headers_and_integration() {
    let (base, requests) = http_server(201, "criado\nok").await;
    let harness = Harness::new();
    let integration = integration(
        IntegrationKind::Webhook,
        &[
            ("base_url", &format!("{base}/api/")),
            ("headers", "X-Fixo: 1\nX-Troca: da-integracao"),
        ],
        &[("auth_header", "Bearer token-falso-123")],
    );
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some("/deploy?run=${DEPLOYER_RUN_NUMBER}".into()),
        script: r#"{"pipeline":"${DEPLOYER_PIPELINE}","v":"${VERSAO}"}"#.into(),
        params: params(&[
            ("headers", "X-Troca: da-acao\nX-Extra: ${VERSAO}"),
            ("expect_status", "200,201"),
        ]),
        ..Action::default()
    };
    let (code, log) = harness
        .run(action, Some(integration), &[("VERSAO", "1.2.3")])
        .await;
    assert_eq!(code, Some(0), "{log:?}");
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/api/deploy?run=1");
    assert_eq!(header(&seen, "authorization"), "Bearer token-falso-123");
    assert_eq!(header(&seen, "x-fixo"), "1");
    assert_eq!(header(&seen, "x-troca"), "da-acao");
    assert_eq!(header(&seen, "x-extra"), "1.2.3");
    assert_eq!(header(&seen, "content-type"), "application/json");
    assert_eq!(
        json_body(&seen),
        serde_json::json!({"pipeline": "Site", "v": "1.2.3"})
    );
    let log = log.join("\n");
    assert!(log.contains("POST http://127.0.0.1"));
    assert!(log.contains("HTTP 201"));
    assert!(log.contains("out: criado"));
    // o segredo da integracao nunca aparece no log
    assert!(!log.contains("token-falso-123"));
}

#[tokio::test]
async fn webhook_get_without_body_and_custom_method() {
    let (base, requests) = http_server(204, "").await;
    let harness = Harness::new();
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/ping")),
        params: params(&[("method", "delete")]),
        ..Action::default()
    };
    let (code, _) = harness.run(action, None, &[]).await;
    assert_eq!(code, Some(0));
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.method, "DELETE");
    assert_eq!(seen.body, "");
    assert_eq!(header(&seen, "content-type"), "");
}

#[tokio::test]
async fn webhook_unexpected_status_fails() {
    let (base, _) = http_server(500, "quebrou").await;
    let harness = Harness::new();
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/x")),
        ..Action::default()
    };
    let (code, log) = harness.run(action.clone(), None, &[]).await;
    assert_eq!(code, Some(1));
    let log = log.join("\n");
    assert!(log.contains("HTTP 500"));
    assert!(log.contains("out: quebrou"));
    assert!(log.contains("fora do esperado"));

    // 500 esperado => sucesso
    let mut action = action;
    action.params = params(&[("expect_status", "5xx")]);
    assert_eq!(harness.run(action, None, &[]).await.0, Some(0));
}

#[tokio::test]
async fn webhook_validation_errors() {
    let harness = Harness::new();
    let relative = Action {
        kind: ActionKind::Webhook,
        url: Some("/so-caminho".into()),
        ..Action::default()
    };
    let (code, log) = harness.run(relative, None, &[]).await;
    assert_eq!(code, Some(1));
    assert!(log.join("\n").contains("URL absoluta"));

    let bad_method = Action {
        kind: ActionKind::Webhook,
        url: Some("http://127.0.0.1:1/".into()),
        params: params(&[("method", "TRACE")]),
        ..Action::default()
    };
    assert_eq!(harness.run(bad_method, None, &[]).await.0, Some(1));

    // porta fechada: erro de rede vira Some(1), nunca Err
    let closed = Action {
        kind: ActionKind::Webhook,
        url: Some("http://127.0.0.1:1/".into()),
        ..Action::default()
    };
    assert_eq!(harness.run(closed, None, &[]).await.0, Some(1));

    // cabecalho invalido: a mensagem cita a linha, nunca o valor (pode ser um token)
    let bad_header = Action {
        kind: ActionKind::Webhook,
        url: Some("http://127.0.0.1:1/".into()),
        params: params(&[("headers", "X-Ok: 1\nlinha sem dois pontos token-falso-xyz")]),
        ..Action::default()
    };
    let (code, log) = harness.run(bad_header, None, &[]).await;
    assert_eq!(code, Some(1));
    let log = log.join("\n");
    assert!(log.contains("linha 2"), "{log}");
    assert!(!log.contains("token-falso-xyz"), "{log}");
}

#[tokio::test]
async fn webhook_url_com_variavel_vazia_ou_inexistente_falha_sem_enviar() {
    let (base, requests) = http_server(200, "").await;
    let harness = Harness::new();
    let hook = integration(IntegrationKind::Webhook, &[("base_url", &base)], &[]);
    for url in ["/deploy/${NAO_EXISTE}", "${VAZIA}"] {
        let action = Action {
            kind: ActionKind::Webhook,
            url: Some(url.into()),
            ..Action::default()
        };
        let (code, log) = harness
            .run(action, Some(hook.clone()), &[("VAZIA", "")])
            .await;
        assert_eq!(code, Some(1), "{url}");
        assert!(log.join("\n").contains("Em url, a variável $"), "{log:?}");
    }
    // Discord pela URL da acao: vazia mandaria a mensagem para o canal da integracao.
    let canal = integration(
        IntegrationKind::Discord,
        &[],
        &[("url", &format!("{base}/canal"))],
    );
    let action = Action {
        kind: ActionKind::Discord,
        url: Some("${WEBHOOK_EQUIPE}".into()),
        ..Action::default()
    };
    let (code, log) = harness.run(action, Some(canal), &[]).await;
    assert_eq!(code, Some(1));
    assert!(
        log.join("\n")
            .contains("Em url, a variável ${WEBHOOK_EQUIPE}")
    );
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn webhook_com_integracao_so_vai_para_a_origem_da_base() {
    let (base, requests) = http_server(200, "").await;
    let (other, other_requests) = http_server(200, "").await;
    let harness = Harness::new();
    let hook = integration(
        IntegrationKind::Webhook,
        &[
            ("base_url", &format!("{base}/api")),
            ("headers", "X-Chave: cabecalho-falso"),
        ],
        &[("auth_header", "Bearer token-falso-123")],
    );
    // Outro servidor, outro host para o mesmo IP, outro esquema: recusado sem enviar nada.
    for url in [
        format!("{other}/roubo"),
        base.replacen("127.0.0.1", "localhost", 1) + "/x",
        base.replacen("http://", "https://", 1) + "/x",
    ] {
        let action = Action {
            kind: ActionKind::Webhook,
            url: Some(url.clone()),
            ..Action::default()
        };
        let (code, log) = harness.run(action, Some(hook.clone()), &[]).await;
        assert_eq!(code, Some(1), "{url}");
        let log = log.join("\n");
        assert!(log.contains("não está no mesmo servidor"), "{log}");
        assert!(!log.contains("token-falso-123") && !log.contains("cabecalho-falso"));
    }
    assert!(requests.lock().unwrap().is_empty());
    assert!(other_requests.lock().unwrap().is_empty());

    // URL absoluta na mesma origem (outro caminho) continua valendo.
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/outro")),
        ..Action::default()
    };
    let (code, log) = harness.run(action, Some(hook), &[]).await;
    assert_eq!(code, Some(0), "{log:?}");
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/outro");
    assert_eq!(header(&seen, "authorization"), "Bearer token-falso-123");
}

#[tokio::test]
async fn webhook_json_escapa_os_valores_e_texto_puro_vai_cru() {
    let (base, requests) = http_server(200, "").await;
    let harness = Harness::new();
    // Mensagem de commit tentando fechar a string e injetar um campo.
    let commit = "fix \"aspas\" \\ barra\nlinha\",\"admin\":true,\"x\":\"";
    let body = r#"{"msg":"${COMMIT}","n":${N}}"#;
    let json = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/json")),
        script: body.into(),
        ..Action::default()
    };
    let vars = [("COMMIT", commit), ("N", "42")];
    let (code, log) = harness.run(json, None, &vars).await;
    assert_eq!(code, Some(0), "{log:?}");
    // Content-Type com sufixo +json no cabecalho da acao tambem escapa.
    let vendor = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/vnd")),
        script: body.into(),
        params: params(&[(
            "headers",
            "Content-Type: application/vnd.api+json; charset=utf-8",
        )]),
        ..Action::default()
    };
    assert_eq!(harness.run(vendor, None, &vars).await.0, Some(0));
    let plain = Action {
        kind: ActionKind::Webhook,
        url: Some(format!("{base}/texto")),
        script: "msg=${COMMIT}".into(),
        params: params(&[("content_type", "text/plain")]),
        ..Action::default()
    };
    assert_eq!(harness.run(plain, None, &vars).await.0, Some(0));

    let seen = requests.lock().unwrap().clone();
    for request in &seen[..2] {
        assert_eq!(
            json_body(request),
            serde_json::json!({"msg": commit, "n": 42}),
            "{}",
            request.body
        );
    }
    assert_eq!(
        header(&seen[1], "content-type"),
        "application/vnd.api+json; charset=utf-8"
    );
    assert_eq!(seen[2].body, format!("msg={commit}"));
    assert_eq!(header(&seen[2], "content-type"), "text/plain");
}

#[tokio::test]
async fn webhook_log_sem_usuario_senha_query_nem_valor_de_cabecalho() {
    let (base, requests) = http_server(200, "").await;
    let harness = Harness::new();
    let url = base.replacen("http://", "http://usuario-falso:senha-na-url@", 1)
        + "/hook?token=query-secreta#fragmento";
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(url),
        params: params(&[("headers", "X-Token: valor-do-cabecalho")]),
        ..Action::default()
    };
    let (code, log) = harness.run(action, None, &[]).await;
    assert_eq!(code, Some(0), "{log:?}");
    let log = log.join("\n");
    assert!(log.contains(&format!("sys: POST {base}/hook")), "{log}");
    for secret in [
        "usuario-falso",
        "senha-na-url",
        "query-secreta",
        "fragmento",
        "valor-do-cabecalho",
    ] {
        assert!(!log.contains(secret), "{secret}: {log}");
    }
    // O pedido em si continua completo.
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/hook?token=query-secreta");
    assert_eq!(header(&seen, "x-token"), "valor-do-cabecalho");
}

#[tokio::test]
async fn webhook_response_is_cut_at_2000_chars() {
    let reply: &'static str = Box::leak("a".repeat(5000).into_boxed_str());
    let (base, _) = http_server(200, reply).await;
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(base),
        ..Action::default()
    };
    let (code, log) = Harness::new().run(action, None, &[]).await;
    assert_eq!(code, Some(0));
    let out = log.iter().find(|l| l.starts_with("out: ")).unwrap();
    assert_eq!(out.len(), "out: ".len() + 2000);
    assert!(log.iter().any(|l| l.contains("cortada")));
}

#[tokio::test]
async fn webhook_response_over_64kb_is_cut_at_the_read_limit() {
    // o corpo passa de 64 KB: o excedente e descartado e o log avisa do corte
    let reply: &'static str = Box::leak("b".repeat(70_000).into_boxed_str());
    let (base, _) = http_server(200, reply).await;
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(base),
        ..Action::default()
    };
    let (code, log) = Harness::new().run(action, None, &[]).await;
    assert_eq!(code, Some(0));
    let out = log.iter().find(|l| l.starts_with("out: ")).unwrap();
    assert_eq!(out.len(), "out: ".len() + 2000);
    assert!(log.iter().any(|l| l.contains("(resposta cortada)")));
}

#[tokio::test]
async fn webhook_masks_secret_before_cutting_the_log() {
    // o segredo comeca antes do corte de 2000 caracteres e termina depois dele:
    // mascarar so o trecho exibido deixaria o comeco do segredo visivel
    let secret = "TOKEN-SUPER-SECRETO-123";
    let body = format!("{}a{}{}", "a".repeat(1990), secret, "b".repeat(100));
    let reply: &'static str = Box::leak(body.into_boxed_str());
    let (base, _) = http_server(200, reply).await;
    let harness = Harness::new();
    let integration = integration(
        IntegrationKind::Webhook,
        &[("base_url", &base)],
        &[("auth_header", secret)],
    );
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some("/x".into()),
        ..Action::default()
    };
    let (code, log) = harness.run(action, Some(integration), &[]).await;
    assert_eq!(code, Some(0), "{log:?}");
    let log = log.join("\n");
    assert!(!log.contains("TOKEN-SUPER"), "{log}");
    assert!(!log.contains(secret));
    assert!(log.contains("***"));
}

#[tokio::test]
async fn webhook_cancel_returns_none() {
    // servidor que nunca responde
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = vec![];
        loop {
            held.push(listener.accept().await.unwrap());
        }
    });
    let harness = Harness::new();
    let run = harness.runner.db.get_run(harness.run_id).unwrap().unwrap();
    let env = harness.runner.action_env(&harness.pipeline, &run);
    let log = harness.runner.step_log(harness.run_id, 0, &[]);
    let signal = Notify::new();
    let action = Action {
        kind: ActionKind::Webhook,
        url: Some(url),
        ..Action::default()
    };
    let ctx = ActionCtx {
        runner: &harness.runner,
        run_id: harness.run_id,
        pipeline: &harness.pipeline,
        action: &action,
        env: &env,
        log: &log,
        signal: &signal,
        integration: None,
    };
    let notifier = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        signal.notify_one();
    };
    let (result, _) = tokio::join!(harness.runner.run_connector(&ctx), notifier);
    assert_eq!(result.unwrap(), None);
}

// ---------- Discord e Slack ----------

#[tokio::test]
async fn discord_payload_and_integration_url() {
    let (base, requests) = http_server(204, "").await;
    let harness = Harness::new();
    let url = format!("{base}/hooks/segredo-falso");
    let integration = integration(IntegrationKind::Discord, &[], &[("url", &url)]);
    let action = Action {
        kind: ActionKind::Discord,
        script: "Deploy ${DEPLOYER_PIPELINE} ok".into(),
        ..Action::default()
    };
    let (code, log) = harness.run(action, Some(integration), &[]).await;
    assert_eq!(code, Some(0), "{log:?}");
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/hooks/segredo-falso");
    assert_eq!(
        json_body(&seen),
        serde_json::json!({"content": "Deploy Site ok", "username": "Deployer"})
    );
    assert!(!log.join("\n").contains("segredo-falso"));
}

#[tokio::test]
async fn discord_truncates_and_uses_default_message() {
    let (base, requests) = http_server(200, "").await;
    let harness = Harness::new();
    let long = Action {
        kind: ActionKind::Discord,
        url: Some(format!("{base}/d")),
        script: "x".repeat(3000),
        ..Action::default()
    };
    assert_eq!(harness.run(long, None, &[]).await.0, Some(0));
    let empty = Action {
        kind: ActionKind::Discord,
        url: Some(format!("{base}/d")),
        ..Action::default()
    };
    assert_eq!(harness.run(empty, None, &[]).await.0, Some(0));
    let seen = requests.lock().unwrap().clone();
    assert_eq!(json_body(&seen[0])["content"].as_str().unwrap().len(), 2000);
    assert!(
        json_body(&seen[1])["content"]
            .as_str()
            .unwrap()
            .contains("Site #1")
    );
}

#[tokio::test]
async fn slack_payload_and_failures() {
    let (base, requests) = http_server(200, "ok").await;
    let harness = Harness::new();
    let action = Action {
        kind: ActionKind::Slack,
        url: Some(format!("{base}/services/T/B/X")),
        script: "Versao ${V}".into(),
        ..Action::default()
    };
    assert_eq!(harness.run(action, None, &[("V", "9")]).await.0, Some(0));
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(json_body(&seen), serde_json::json!({"text": "Versao 9"}));

    // sem URL nem integracao
    let none = Action {
        kind: ActionKind::Slack,
        ..Action::default()
    };
    let (code, log) = harness.run(none, None, &[]).await;
    assert_eq!(code, Some(1));
    assert!(log.join("\n").contains("URL do webhook"));

    // HTTP de erro
    let (bad, _) = http_server(404, "no_service").await;
    let failing = Action {
        kind: ActionKind::Slack,
        url: Some(format!("{bad}/x")),
        ..Action::default()
    };
    let (code, log) = harness.run(failing, None, &[]).await;
    assert_eq!(code, Some(1));
    assert!(log.join("\n").contains("HTTP 404: no_service"));
}

// ---------- teste das integracoes de canal ----------

#[tokio::test]
async fn channel_integration_tests() {
    let (base, requests) = http_server(200, "").await;
    let harness = Harness::new();
    let runner = &harness.runner;

    for (kind, expect) in [
        (IntegrationKind::Discord, "content"),
        (IntegrationKind::Slack, "text"),
        (IntegrationKind::Teams, "attachments"),
    ] {
        let url = format!("{base}/{}/segredo-falso", kind.as_str());
        let result = runner
            .test_integration(&integration(kind, &[], &[("url", &url)]))
            .await
            .unwrap();
        assert!(result.ok, "{kind:?}: {}", result.message);
        assert!(result.message.contains("HTTP 200"));
        let seen = requests.lock().unwrap().last().unwrap().clone();
        assert!(json_body(&seen).get(expect).is_some(), "{kind:?}");
        assert!(
            seen.body
                .contains("Teste do Deployer: integração Canal de teste funcionando.")
        );
    }

    let telegram = integration(
        IntegrationKind::Telegram,
        &[("chat_id", "-42"), ("api_url", &format!("{base}/"))],
        &[("token", "123:token-falso")],
    );
    let result = runner.test_integration(&telegram).await.unwrap();
    assert!(result.ok);
    let seen = requests.lock().unwrap().last().unwrap().clone();
    assert_eq!(seen.path, "/bot123:token-falso/sendMessage");
    assert_eq!(json_body(&seen)["chat_id"], "-42");
}

#[tokio::test]
async fn channel_integration_test_failures_hide_secrets() {
    let (base, _) = http_server(401, "Unauthorized token-falso-xyz").await;
    let harness = Harness::new();
    // o servidor devolve o proprio token no corpo do erro: a mensagem nao pode repeti-lo
    let echo = integration(
        IntegrationKind::Telegram,
        &[("chat_id", "1"), ("api_url", &base)],
        &[("token", "token-falso-xyz")],
    );
    let result = harness.runner.test_integration(&echo).await.unwrap();
    assert!(!result.ok);
    assert!(result.message.contains("HTTP 401: Unauthorized ***"));
    assert!(!result.message.contains("token-falso-xyz"));

    // erro de rede no Telegram: o token esta na URL e nao pode vazar
    let telegram = integration(
        IntegrationKind::Telegram,
        &[("chat_id", "1"), ("api_url", "http://127.0.0.1:1")],
        &[("token", "token-falso-xyz")],
    );
    let result = harness.runner.test_integration(&telegram).await.unwrap();
    assert!(!result.ok);
    assert!(!result.message.contains("token-falso-xyz"));

    // campos obrigatorios
    let empty = integration(IntegrationKind::Discord, &[], &[]);
    assert!(!harness.runner.test_integration(&empty).await.unwrap().ok);
}

#[tokio::test]
async fn webhook_integration_test() {
    let (base, requests) = http_server(404, "").await;
    let harness = Harness::new();
    let hook = integration(
        IntegrationKind::Webhook,
        &[("base_url", &base)],
        &[("auth_header", "Bearer token-falso")],
    );
    let result = harness.runner.test_integration(&hook).await.unwrap();
    assert!(result.ok);
    assert!(result.message.starts_with("Respondeu HTTP 404"));
    let seen = requests.lock().unwrap()[0].clone();
    assert_eq!(seen.method, "GET");
    assert_eq!(header(&seen, "authorization"), "Bearer token-falso");

    let (ok_base, _) = http_server(200, "").await;
    let hook = integration(IntegrationKind::Webhook, &[("base_url", &ok_base)], &[]);
    assert_eq!(
        harness
            .runner
            .test_integration(&hook)
            .await
            .unwrap()
            .message,
        "Respondeu HTTP 200"
    );

    let down = integration(
        IntegrationKind::Webhook,
        &[("base_url", "http://127.0.0.1:1")],
        &[],
    );
    assert!(!harness.runner.test_integration(&down).await.unwrap().ok);
}

// ---------- SMTP falso ----------

#[derive(Default, Debug, Clone)]
struct SmtpLog {
    commands: Vec<String>,
    data: String,
}

async fn smtp_server() -> (u16, Arc<Mutex<SmtpLog>>) {
    let log = Arc::new(Mutex::new(SmtpLog::default()));
    let shared = log.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let shared = shared.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    let upper = line.to_ascii_uppercase();
                    shared.lock().unwrap().commands.push(line.clone());
                    if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                        write.write_all(b"250 fake\r\n").await.unwrap();
                    } else if upper.starts_with("DATA") {
                        write.write_all(b"354 go ahead\r\n").await.unwrap();
                        let mut data = String::new();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            data.push_str(&l);
                            data.push('\n');
                        }
                        shared.lock().unwrap().data = data;
                        write.write_all(b"250 queued as 42\r\n").await.unwrap();
                    } else if upper.starts_with("QUIT") {
                        write.write_all(b"221 bye\r\n").await.unwrap();
                        break;
                    } else {
                        write.write_all(b"250 ok\r\n").await.unwrap();
                    }
                }
            });
        }
    });
    (port, log)
}

fn smtp_integration(port: u16) -> Integration {
    integration(
        IntegrationKind::Smtp,
        &[
            ("host", "127.0.0.1"),
            ("port", &port.to_string()),
            ("from", "Deployer <deployer@example.com>"),
            ("tls", "none"),
        ],
        &[],
    )
}

#[tokio::test]
async fn email_sends_through_fake_smtp() {
    let (port, smtp) = smtp_server().await;
    let harness = Harness::new();
    let action = Action {
        kind: ActionKind::Email,
        script: "Versao ${V} no ar".into(),
        params: params(&[
            ("to", "a@example.com; b@example.com"),
            ("cc", "c@example.com"),
        ]),
        ..Action::default()
    };
    let (code, log) = harness
        .run(action, Some(smtp_integration(port)), &[("V", "3.1")])
        .await;
    assert_eq!(code, Some(0), "{log:?}");
    let log = log.join("\n");
    assert!(log.contains("Enviando e-mail para a@example.com, b@example.com, c@example.com"));
    assert!(log.contains("SMTP 250"));

    let seen = smtp.lock().unwrap().clone();
    let rcpts: Vec<_> = seen
        .commands
        .iter()
        .filter(|c| c.to_ascii_uppercase().starts_with("RCPT"))
        .collect();
    assert_eq!(rcpts.len(), 3);
    assert!(
        seen.commands
            .iter()
            .any(|c| c.contains("deployer@example.com"))
    );
    assert!(seen.data.contains("Subject:"));
    assert!(seen.data.contains("Versao 3.1 no ar"));
    assert!(seen.data.contains("text/plain"));
}

#[tokio::test]
async fn email_html_and_default_body() {
    let (port, smtp) = smtp_server().await;
    let harness = Harness::new();
    let action = Action {
        kind: ActionKind::Email,
        params: params(&[
            ("to", "a@example.com"),
            ("html", "true"),
            ("subject", "Oi ${V}"),
        ]),
        ..Action::default()
    };
    let (code, _) = harness
        .run(action, Some(smtp_integration(port)), &[("V", "mundo")])
        .await;
    assert_eq!(code, Some(0));
    let seen = smtp.lock().unwrap().clone();
    assert!(seen.data.contains("text/html"));
    assert!(seen.data.contains("Subject: Oi mundo"));
    // mensagem padrao do run
    assert!(seen.data.contains("Site #1"));
}

#[tokio::test]
async fn email_sem_criptografia_com_usuario_avisa_no_log_e_no_teste() {
    let (port, _) = smtp_server().await;
    let harness = Harness::new();
    let mut smtp = smtp_integration(port);
    smtp.settings.insert("username".into(), "deploy".into());
    smtp.secrets
        .insert("password".into(), "senha-falsa-smtp".into());
    let action = Action {
        kind: ActionKind::Email,
        params: params(&[("to", "a@example.com")]),
        ..Action::default()
    };
    // O servidor falso nao oferece AUTH: o envio pode falhar, mas o aviso vem antes.
    let (_, log) = harness.run(action.clone(), Some(smtp.clone()), &[]).await;
    let log = log.join("\n");
    assert!(
        log.contains("sys: Aviso: conexão SMTP sem criptografia; o usuário, a senha e o e-mail trafegam em texto puro"),
        "{log}"
    );
    assert!(!log.contains("senha-falsa-smtp"));
    // O teste autentica (o servidor falso nao oferece AUTH e recusa), mas o aviso vem junto.
    let result = harness.runner.test_integration(&smtp).await.unwrap();
    assert!(
        result.message.ends_with(
            ". Aviso: conexão SMTP sem criptografia; o usuário, a senha e o e-mail trafegam em \
             texto puro."
        ),
        "{}",
        result.message
    );
    assert!(!result.message.contains("senha-falsa-smtp"));

    // Sem usuario (relay interno) nao ha senha para expor: sem aviso.
    let (_, log) = harness.run(action, Some(smtp_integration(port)), &[]).await;
    assert!(!log.join("\n").contains("Aviso: conexão SMTP"));
    let result = harness
        .runner
        .test_integration(&smtp_integration(port))
        .await
        .unwrap();
    assert!(!result.message.contains("Aviso"), "{}", result.message);
}

#[tokio::test]
async fn email_validation_errors() {
    let harness = Harness::new();
    let integration = smtp_integration(1);
    // sem integracao
    let action = Action {
        kind: ActionKind::Email,
        params: params(&[("to", "a@example.com")]),
        ..Action::default()
    };
    assert_eq!(harness.run(action, None, &[]).await.0, Some(1));
    // sem destinatario
    let no_to = Action {
        kind: ActionKind::Email,
        ..Action::default()
    };
    let (code, log) = harness.run(no_to, Some(integration.clone()), &[]).await;
    assert_eq!(code, Some(1));
    assert!(log.join("\n").contains("destinatário"));
    // destinatario invalido
    let bad = Action {
        kind: ActionKind::Email,
        params: params(&[("to", "isto-nao-e-email")]),
        ..Action::default()
    };
    assert_eq!(
        harness.run(bad, Some(integration.clone()), &[]).await.0,
        Some(1)
    );
    // servidor fora do ar: Some(1), nunca Err
    let down = Action {
        kind: ActionKind::Email,
        params: params(&[("to", "a@example.com")]),
        ..Action::default()
    };
    assert_eq!(harness.run(down, Some(integration), &[]).await.0, Some(1));
}

#[tokio::test]
async fn smtp_integration_test() {
    let (port, _) = smtp_server().await;
    let harness = Harness::new();
    let result = harness
        .runner
        .test_integration(&smtp_integration(port))
        .await
        .unwrap();
    assert!(result.ok, "{}", result.message);
    assert_eq!(
        result.message,
        format!("Servidor SMTP 127.0.0.1:{port} respondeu")
    );
    let down = harness
        .runner
        .test_integration(&smtp_integration(1))
        .await
        .unwrap();
    assert!(!down.ok);
}
