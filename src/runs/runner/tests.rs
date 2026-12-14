//! Testes do runner (processos reais, git e servidor HTTP falso para as notificacoes).

use super::*;
use crate::infra::Id;
use crate::infra::db::Db;
use crate::infra::events::{Event, Events};
use crate::pipelines::{
    Action, ActionKind, Condition, ConditionKind, ConditionMode, EnvKind, EnvVar, Pipeline,
    PipelineInput, StepGroup, TriggerMode,
};
use crate::runs::{LogLine, Run, Status};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Fixture {
    runner: Runner,
    db: Db,
    pipeline: Pipeline,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new(actions: Vec<Action>, env: Vec<EnvVar>) -> Self {
        Self::with_hooks(actions, env, vec![], vec![])
    }

    fn with_hooks(
        actions: Vec<Action>,
        env: Vec<EnvVar>,
        on_failure: Vec<Action>,
        on_success: Vec<Action>,
    ) -> Self {
        Self::with_input(|input| {
            input.actions = actions;
            input.env = env;
            input.on_failure = on_failure;
            input.on_success = on_success;
        })
    }

    /// Pipeline "Teste" na pasta temporaria, sem acoes; `edit` preenche os grupos e variaveis.
    fn with_input(edit: impl FnOnce(&mut PipelineInput)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.sqlite")).unwrap();
        let mut input = PipelineInput {
            project_id: 1,
            name: "Teste".into(),
            branch: "main".into(),
            trigger: TriggerMode::Manual,
            workdir: dir.path().to_str().unwrap().into(),
            env: vec![],
            actions: vec![],
            on_failure: vec![],
            on_success: vec![],
            on_recovery: vec![],
            on_cancel: vec![],
            on_waiting: vec![],
            on_suppressed: vec![],
            ..Default::default()
        };
        edit(&mut input);
        let pipeline = db.create_pipeline(&input).unwrap();
        Self {
            runner: Runner::new(db.clone(), Events::new()),
            db,
            pipeline,
            _dir: dir,
        }
    }

    async fn start(&self) -> Run {
        self.start_with(TriggerInfo {
            trigger: "manual".into(),
            ..TriggerInfo::default()
        })
        .await
    }

    async fn start_with(&self, info: TriggerInfo) -> Run {
        self.runner
            .start(self.pipeline.clone(), info)
            .await
            .unwrap()
    }

    async fn wait_for(&self, id: Id, timeout: Duration, predicate: impl Fn(&Run) -> bool) -> Run {
        tokio::time::timeout(timeout, async {
            loop {
                let run = self.db.get_run(id).unwrap().unwrap();
                if predicate(&run) {
                    break run;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn finish(&self, id: Id) -> Run {
        self.wait_for(id, Duration::from_secs(30), |run| run.status.is_final())
            .await
    }

    fn logs(&self, id: Id) -> Vec<LogLine> {
        self.db.get_logs(id, 0, 0).unwrap()
    }
}

fn action(script: &str) -> Action {
    Action {
        name: "Comando".into(),
        script: script.into(),
        workdir: None,
        shell: Some(if cfg!(windows) { "cmd" } else { "sh" }.into()),
        continue_on_error: false,
        timeout_secs: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn pausa_apos_falhas_e_sucesso_retoma() {
    let fixture = Fixture::with_input(|input| {
        input.pause_after_failures = Some(2);
        input.env.push(EnvVar {
            key: "CODIGO".into(),
            value: "1".into(),
            secret: false,
            ..Default::default()
        });
        input.actions.push(action(if cfg!(windows) {
            "exit /b %CODIGO%"
        } else {
            "exit \"$CODIGO\""
        }));
    });
    let le_pipeline = || {
        fixture
            .db
            .get_pipeline(fixture.pipeline.id, false)
            .unwrap()
            .unwrap()
    };
    for somadas in 1..=2 {
        let run = fixture.finish(fixture.start().await.id).await;
        assert_eq!(run.status, Status::Failed);
        let p = le_pipeline();
        assert_eq!(p.consecutive_failures, somadas);
        assert_eq!(p.paused_at.is_some(), somadas == 2);
    }

    let run = fixture
        .start_with(TriggerInfo {
            trigger: "manual".into(),
            vars: vec![RunVar {
                key: "CODIGO".into(),
                value: "0".into(),
            }],
            ..Default::default()
        })
        .await;
    assert_eq!(fixture.finish(run.id).await.status, Status::Success);
    assert_eq!(le_pipeline().paused_at, None);
    assert_eq!(le_pipeline().consecutive_failures, 0);
}

#[tokio::test]
async fn push_ja_enfileirado_roda_e_retoma_mas_novo_push_ignora_snapshot_antigo() {
    let fixture = Fixture::with_input(|input| {
        input.pause_after_failures = Some(1);
        input.actions.push(Action {
            kind: ActionKind::Approval,
            ..action("")
        });
        input.actions.push(action(if cfg!(windows) {
            "exit /b %CODIGO%"
        } else {
            "exit \"$CODIGO\""
        }));
        input.env.push(EnvVar {
            key: "CODIGO".into(),
            value: "0".into(),
            secret: false,
            ..Default::default()
        });
    });
    let primeiro = fixture
        .start_with(TriggerInfo {
            trigger: "manual".into(),
            vars: vec![RunVar {
                key: "CODIGO".into(),
                value: "1".into(),
            }],
            ..Default::default()
        })
        .await;
    let push = || TriggerInfo {
        trigger: "push".into(),
        ..Default::default()
    };
    let segundo = fixture
        .runner
        .start_on_push(fixture.pipeline.clone(), push())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(segundo.status, Status::Queued);
    fixture
        .wait_for(primeiro.id, Duration::from_secs(10), |run| {
            run.status == Status::Waiting
        })
        .await;
    assert!(
        fixture
            .runner
            .approve(primeiro.id, true, "Admin", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(primeiro.id).await.status, Status::Failed);
    fixture
        .wait_for(segundo.id, Duration::from_secs(10), |run| {
            run.status == Status::Waiting
        })
        .await;

    assert!(
        fixture
            .db
            .get_pipeline(fixture.pipeline.id, false)
            .unwrap()
            .unwrap()
            .paused_at
            .is_some()
    );
    assert!(
        fixture
            .runner
            .start_on_push(fixture.pipeline.clone(), push())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .runner
            .approve(segundo.id, true, "Admin", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(segundo.id).await.status, Status::Success);
    assert_eq!(
        fixture
            .db
            .get_pipeline(fixture.pipeline.id, false)
            .unwrap()
            .unwrap()
            .paused_at,
        None
    );
    assert_eq!(
        fixture
            .db
            .list_runs(Some(fixture.pipeline.id), 10)
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn falha_na_admissao_conta_antes_do_run_mais_antigo() {
    let fixture = Fixture::with_input(|input| {
        input.pause_after_failures = Some(2);
        input.actions.push(Action {
            kind: ActionKind::Approval,
            ..action("")
        });
        input
            .actions
            .push(action(if cfg!(windows) { "exit /b 1" } else { "exit 1" }));
    });
    let antigo = fixture.start().await;
    fixture
        .wait_for(antigo.id, Duration::from_secs(10), |run| {
            run.status == Status::Waiting
        })
        .await;
    fixture
        .db
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER falha_ao_gravar_comentario BEFORE UPDATE OF comment ON runs
         BEGIN SELECT RAISE(ABORT, 'falha simulada'); END;",
        )
        .unwrap();
    let novo = fixture
        .runner
        .start(
            fixture.pipeline.clone(),
            TriggerInfo {
                trigger: "manual".into(),
                comment: Some("Loja".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(novo.is_err());

    let runs = fixture.db.list_runs(Some(fixture.pipeline.id), 10).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].status, Status::Failed);
    let le_pipeline = || {
        fixture
            .db
            .get_pipeline(fixture.pipeline.id, false)
            .unwrap()
            .unwrap()
    };
    assert_eq!(le_pipeline().consecutive_failures, 1);
    assert_eq!(le_pipeline().paused_at, None);

    assert!(
        fixture
            .runner
            .approve(antigo.id, true, "Admin", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(antigo.id).await.status, Status::Failed);
    let pausado = le_pipeline();
    assert_eq!(pausado.paused_run_id, Some(antigo.id));
    assert_eq!(pausado.paused_failures, Some(2));
}

fn long_action() -> Action {
    action(if cfg!(windows) {
        "ping -n 30 127.0.0.1 >nul"
    } else {
        "sleep 30"
    })
}

#[test]
fn shell_remove_credenciais_herdadas_e_aceita_env_do_pipeline() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let mut env = HashMap::new();
    let (key, value) = ("DEPLOYER_TOKEN", "token-do-pipeline");
    let (command, _script) =
        shell::prepare_command(&fixture.pipeline, &fixture.pipeline.actions[0], &env).unwrap();
    let entry = command.as_std().get_envs().find(|(name, _)| *name == key);
    assert!(matches!(entry, Some((_, None))), "{key}");
    assert!(command.as_std().get_envs().all(|(name, _)| name != "PATH"));
    env.insert(key.to_owned(), value.to_owned());
    let (command, _script) =
        shell::prepare_command(&fixture.pipeline, &fixture.pipeline.actions[0], &env).unwrap();
    let entry = command.as_std().get_envs().find(|(name, _)| *name == key);
    assert_eq!(entry.and_then(|(_, value)| value), Some(value.as_ref()));
}

#[tokio::test]
async fn log_limita_linhas_e_mascara_segredo_multilinha() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let run = fixture
        .db
        .create_run(&fixture.pipeline, "manual", None, None, None)
        .unwrap();
    let first = "primeira-linha-secreta";
    let second = "segunda-linha-secreta";
    let known = HashSet::from([format!("{first}\r\n  {second}  \ncurta\n")]);
    let secrets = step_secrets(&known, None, None);
    let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
    let log = fixture.runner.step_log(run.id, 0, &secrets);
    let long = "x".repeat(64 * 1024);
    let input = format!("{first}\r\n  {second}  \ncurta\n{long}\r\n\nfinal");
    log.read(input.as_bytes(), "out").await.unwrap();
    assert_eq!(
        output(&fixture, run.id, 0),
        ["***", "  ***  ", "curta", long.as_str(), "", "final"]
    );
}

#[tokio::test]
async fn log_trunca_linhas_longas_sem_expor_segredos_ou_cortar_utf8_e_ansi() {
    const LIMIT: usize = 64 * 1024;
    const SUFFIX: &str = "\x1b[0m … [linha truncada]";
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let run = fixture
        .db
        .create_run(&fixture.pipeline, "manual", None, None, None)
        .unwrap();
    let secret = "prefixo-sigiloso-123";
    let secrets = [secret];
    let log = fixture.runner.step_log(run.id, 0, &secrets);
    let prefix = "x".repeat(LIMIT - 5);
    let tail = "x".repeat(200 * 1024 - prefix.len() - secret.len());
    let input = format!("{prefix}{secret}{tail}\r\nseguinte\n");
    log.read(input.as_bytes(), "out").await.unwrap();

    let prefix_utf8 = "x".repeat(LIMIT - 1);
    let prefix_ansi = "x".repeat(LIMIT - 4);
    let input = format!("{prefix_utf8}éabcdefghij\n{prefix_ansi}\x1b[31mabcdefghij\n");
    let log = fixture.runner.step_log(run.id, 1, &[]);
    log.read(input.as_bytes(), "out").await.unwrap();

    let log = fixture.runner.step_log(run.id, 2, &[]);
    let input = tokio::io::repeat(b'x').take(5 * 1024 * 1024);
    log.read(input, "err").await.unwrap();

    let lines = output(&fixture, run.id, 0);
    assert_eq!(lines, [format!("{prefix}***xx{SUFFIX}"), "seguinte".into()]);
    assert!(lines.iter().all(|line| !line.contains(&secret[..4])));
    assert_eq!(
        output(&fixture, run.id, 1),
        [
            format!("{prefix_utf8}{SUFFIX}"),
            format!("{prefix_ansi}{SUFFIX}")
        ]
    );
    let lines: Vec<_> = fixture
        .db
        .get_logs(run.id, 2, 0)
        .unwrap()
        .into_iter()
        .map(|line| (line.stream, line.text))
        .collect();
    assert_eq!(
        lines,
        [("err".into(), format!("{}{SUFFIX}", "x".repeat(LIMIT)))]
    );
}

#[test]
fn mascara_formas_codificadas_do_segredo() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let secret = "p@ss w/ord:\u{e9}1?>";
    let known = HashSet::from([secret.to_owned()]);
    let secrets = step_secrets(&known, None, None);
    let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
    let log = fixture.runner.step_log(1, 0, &secrets);
    for (encoded, masked) in [
        // URL: RFC 3986, hex minusculo, formulario (espaco como +) e quote do Python (mantem /).
        ("p%40ss%20w%2Ford%3A%C3%A91%3F%3E", "***"),
        ("p%40ss%20w%2ford%3a%c3%a91%3f%3e", "***"),
        ("p%40ss+w%2Ford%3A%C3%A91%3F%3E", "***"),
        ("p%40ss%20w/ord%3A%C3%A91%3F%3E", "***"),
        // JSON: com \/ e com nao-ASCII em \uXXXX.
        ("p@ss w\\/ord:\u{e9}1?>", "***"),
        ("p@ss w/ord:\\u00e91?>", "***"),
        ("p@ss w\\/ord:\\u00e91?>", "***"),
        // Base64 padrao (o preenchimento sobra) e de URL.
        ("cEBzcyB3L29yZDrDqTE/Pg==", "***=="),
        ("cEBzcyB3L29yZDrDqTE_Pg", "***"),
    ] {
        assert_eq!(
            log.mask(&format!("a {encoded} b")),
            format!("a {masked} b"),
            "{encoded}"
        );
    }
    // Segredo curto: so o texto literal (formas codificadas curtas casariam por acaso).
    let short = HashSet::from(["abc 123".to_owned()]);
    assert_eq!(step_secrets(&short, None, None), ["abc 123"]);
}

#[tokio::test]
async fn log_do_passo_tem_teto_e_segue_drenando() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let run = fixture
        .db
        .create_run(&fixture.pipeline, "manual", None, None, None)
        .unwrap();
    let mut log = fixture.runner.step_log(run.id, 0, &[]);
    log.max_lines = 5;
    let input: String = (0..50).map(|i| format!("linha {i}\n")).collect();
    log.read(input.as_bytes(), "out").await.unwrap();
    // A tentativa seguinte usa o mesmo log: a saida continua descartada, as mensagens do deployer nao.
    log.read("mais\n".as_bytes(), "err").await.unwrap();
    log.write("sys", "Tentativa 2 de 2").unwrap();
    drop(log);
    let lines: Vec<_> = fixture
        .db
        .get_logs(run.id, 0, 0)
        .unwrap()
        .into_iter()
        .map(|line| (line.seq, line.stream, line.text))
        .collect();
    let mut expected: Vec<(i64, String, String)> = (0..5)
        .map(|i| (i, "out".into(), format!("linha {i}")))
        .collect();
    expected.push((
        5,
        "sys".into(),
        "Log cortado: o passo passou do limite de 5 linhas ou 50 MB; o restante da saída foi descartado"
            .into(),
    ));
    expected.push((6, "sys".into(), "Tentativa 2 de 2".into()));
    assert_eq!(lines, expected);

    let mut log = fixture.runner.step_log(run.id, 1, &[]);
    log.max_bytes = 2 * 1024;
    let input = format!("{}\n{}\n", "a".repeat(1500), "b".repeat(1500));
    log.read(input.as_bytes(), "out").await.unwrap();
    drop(log);
    assert_eq!(output(&fixture, run.id, 1), ["a".repeat(1500)]);
    assert_eq!(
        sys(&fixture, run.id, 1),
        [
            "Log cortado: o passo passou do limite de 100000 linhas ou 2 KB; o restante da saída foi descartado"
        ]
    );
}

#[tokio::test]
async fn log_grava_em_lote_e_publica_na_ordem() {
    use tokio::io::AsyncWriteExt;

    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let run = fixture
        .db
        .create_run(&fixture.pipeline, "manual", None, None, None)
        .unwrap();
    let mut events = fixture.runner.events.subscribe();
    let log = fixture.runner.step_log(run.id, 0, &[]);
    let input: String = (0..250).map(|i| format!("{i}\n")).collect();
    log.read(input.as_bytes(), "out").await.unwrap();
    let mut published = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::Log { line } = event {
            published.push((line.seq, line.text));
        }
    }
    let expected: Vec<_> = (0..250).map(|i| (i, i.to_string())).collect();
    assert_eq!(published, expected);
    assert_eq!(output(&fixture, run.id, 0).len(), 250);

    // Saida parada: a linha da fila e gravada no prazo do lote, sem esperar a proxima nem o fim.
    let (mut writer, reader) = tokio::io::duplex(1024);
    writer.write_all(b"parcial\n").await.unwrap();
    let log = fixture.runner.step_log(run.id, 1, &[]);
    let reading = log.read(reader, "out");
    tokio::pin!(reading);
    let saved = async {
        while fixture.db.count_log_lines(run.id, 1).unwrap() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        result = &mut reading => panic!("a leitura terminou antes do fim da saida: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(5), saved) => {
            result.expect("linha nao gravada no prazo do lote");
        }
    }
    drop(writer);
    reading.await.unwrap();
    assert_eq!(output(&fixture, run.id, 1), ["parcial"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn success() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(run.steps[0].status, Status::Success);
    assert_eq!(run.steps[0].exit_code, Some(0));
    assert!(
        fixture
            .logs(run.id)
            .iter()
            .any(|line| line.stream == "out" && line.text == "ok")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_skips_remaining_steps() {
    let fixture = Fixture::new(vec![action("exit 3"), action("echo nunca")], vec![]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert_eq!(run.steps[0].exit_code, Some(3));
    assert_eq!(run.steps[1].status, Status::Skipped);
}

#[tokio::test(flavor = "multi_thread")]
async fn continues_after_allowed_failure() {
    let mut fails = action("exit 3");
    fails.continue_on_error = true;
    let fixture = Fixture::new(vec![fails, action("echo depois")], vec![]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert_eq!(run.steps[1].status, Status::Success);
}

#[tokio::test(flavor = "multi_thread")]
async fn masks_secret_in_all_streams() {
    let fixture = Fixture::new(
        vec![action("echo abc123")],
        vec![EnvVar {
            key: "SENHA".into(),
            value: "abc123".into(),
            secret: true,
            ..Default::default()
        }],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    let logs = fixture.logs(run.id);
    assert!(
        logs.iter()
            .any(|line| line.stream == "out" && line.text == "***")
    );
    assert!(
        logs.iter()
            .any(|line| line.stream == "sys" && line.text == "$ echo ***")
    );
    assert!(logs.iter().all(|line| !line.text.contains("abc123")));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancels_running_action() {
    let mut long = long_action();
    long.script = format!("echo iniciou\n{}", long.script);
    let fixture = Fixture::with_hooks(
        vec![long, action("echo nunca")],
        vec![],
        vec![action("echo falha")],
        vec![action("echo sucesso")],
    );
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            run.status == Status::Running
                && fixture
                    .logs(run.id)
                    .iter()
                    .any(|line| line.stream == "out" && line.text == "iniciou")
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture
        .wait_for(run.id, Duration::from_secs(8), |run| run.status.is_final())
        .await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Cancelled,
            Status::Skipped,
            Status::Skipped,
            Status::Skipped
        ]
    );
    assert!(
        fixture
            .logs(run.id)
            .iter()
            .any(|line| line.stream == "sys" && line.text == "Cancelado")
    );
    assert!(!fixture.runner.cancel(run.id).await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn times_out() {
    let mut long = long_action();
    long.timeout_secs = Some(1);
    let fixture = Fixture::new(vec![long], vec![]);
    let run = fixture.start().await;
    let run = fixture
        .wait_for(run.id, Duration::from_secs(10), |run| run.status.is_final())
        .await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert!(
        fixture
            .logs(run.id)
            .iter()
            .any(|line| line.stream == "sys" && line.text == "Timeout de 1s")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn processo_em_segundo_plano_com_a_saida_nao_prende_o_passo() {
    let fixture = Fixture::new(
        vec![
            action(if cfg!(windows) {
                "start /b ping -n 16 127.0.0.1\necho fim"
            } else {
                "sleep 15 &\necho fim"
            }),
            action("echo depois"),
        ],
        vec![],
    );
    let started = std::time::Instant::now();
    let run = fixture.finish(fixture.start().await.id).await;
    // Sem a espera limitada, o passo so terminaria quando o processo fechasse a saida (15 s).
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(run.steps[0].exit_code, Some(0));
    assert!(output(&fixture, run.id, 0).iter().any(|line| line == "fim"));
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|line| line.contains("processo em segundo plano ainda usa a saída")),
        "{messages:?}"
    );
    assert_eq!(output(&fixture, run.id, 1), ["depois"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn processo_em_segundo_plano_continua_depois_do_passo() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("vivo.txt");
    let path = marker.display().to_string();
    // No Windows, o job do passo matava o processo ao fechar o handle no fim do passo.
    let starter = if cfg!(windows) {
        Action {
            shell: Some("pwsh".into()),
            ..action(&format!(
                "Start-Process -WindowStyle Hidden -FilePath pwsh -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 2; Set-Content -LiteralPath ''{path}'' -Value vivo'"
            ))
        }
    } else {
        action(&format!(
            "(sleep 2; echo vivo > '{path}') >/dev/null 2>&1 &"
        ))
    };
    let fixture = Fixture::new(vec![starter], vec![]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let alive = tokio::time::timeout(Duration::from_secs(20), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(
        alive.is_ok(),
        "o processo em segundo plano morreu junto com o passo"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn queues_runs_in_creation_order() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let mut events = fixture.runner.events.subscribe();
    let first = fixture.start().await;
    let second = fixture.start().await;
    let first = fixture.finish(first.id).await;
    let second = fixture.finish(second.id).await;
    assert_eq!(first.status, Status::Success);
    assert_eq!(second.status, Status::Success);
    assert!(second.started_at.unwrap() >= first.finished_at.unwrap());
    let transitions = tokio::time::timeout(Duration::from_secs(5), async {
        let mut transitions = Vec::new();
        while transitions.len() < 4 {
            if let Event::RunStatus { run_id, status, .. } = events.recv().await.unwrap() {
                transitions.push((run_id, status));
            }
        }
        transitions
    })
    .await
    .unwrap();
    assert_eq!(
        transitions,
        [
            (first.id, Status::Running),
            (first.id, Status::Success),
            (second.id, Status::Running),
            (second.id, Status::Success),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sequences_logs_across_streams() {
    let fixture = Fixture::new(vec![action("echo um\n>&2 echo dois\necho tres")], vec![]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    let logs = fixture.logs(run.id);
    assert_eq!(logs.len(), 4);
    assert!(
        logs.iter()
            .any(|line| line.stream == "err" && line.text == "dois")
    );
    assert!(logs.iter().map(|line| line.seq).eq(0..logs.len() as i64));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancels_queued_run_before_previous_run_finishes() {
    let fixture = Fixture::with_hooks(
        vec![long_action()],
        vec![],
        vec![action("echo falha")],
        vec![action("echo sucesso")],
    );
    let first = fixture.start().await;
    let second = fixture.start().await;
    assert!(fixture.runner.cancel(second.id).await.unwrap());
    let second = fixture.db.get_run(second.id).unwrap().unwrap();
    assert_eq!(second.status, Status::Cancelled);
    assert_eq!(step_statuses(&second), [Status::Skipped; 3]);
    assert!(second.started_at.is_none());
    assert!(fixture.runner.cancel(first.id).await.unwrap());
    assert_eq!(fixture.finish(first.id).await.status, Status::Cancelled);
}

fn step_statuses(run: &Run) -> Vec<Status> {
    run.steps.iter().map(|step| step.status).collect()
}

fn print_env(keys: &[&str], exit: &str) -> Action {
    let mut script = String::new();
    for key in keys {
        if cfg!(windows) {
            script.push_str(&format!(r#"Write-Output "$env:{key}""#));
        } else {
            script.push_str(&format!(r#"echo "${key}""#));
        }
        script.push('\n');
    }
    script.push_str(exit);
    Action {
        script,
        shell: None,
        ..action("")
    }
}

fn ignored_failure(name: &str, code: i32) -> Action {
    Action {
        name: name.into(),
        continue_on_error: true,
        ..print_env(&[], &format!("exit {code}"))
    }
}

#[tokio::test]
async fn erro_ignorado_marca_passo_e_roda_on_suppressed() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("Testes", 3), action("echo depois")];
        input.on_success = vec![action("echo ok")];
        input.on_suppressed = vec![print_env(
            &["DEPLOYER_SUPPRESSED_STEPS", "DEPLOYER_STATUS"],
            "exit 0",
        )];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Success,
            Status::Success
        ]
    );
    assert_eq!(
        run.steps.iter().map(|s| s.group).collect::<Vec<_>>(),
        [
            StepGroup::Main,
            StepGroup::Main,
            StepGroup::OnSuccess,
            StepGroup::OnSuppressed
        ]
    );
    assert!(run.steps[0].suppressed);
    assert!(run.steps[1..].iter().all(|step| !step.suppressed));
    assert_eq!(run.steps[0].exit_code, Some(3));
    assert!(sys(&fixture, run.id, 0).iter().any(|line| {
        line == "Erro ignorado: a ação está configurada para seguir em caso de falha"
    }));
    assert_eq!(output(&fixture, run.id, 3), ["Testes", "success"]);
    assert!(
        fixture
            .db
            .get_run_values(run.id)
            .unwrap()
            .iter()
            .any(|value| {
                value.key == "DEPLOYER_SUPPRESSED_STEPS"
                    && value.value == "Testes"
                    && value.source == "deployer"
            })
    );
}

#[tokio::test]
async fn sem_erro_ignorado_on_suppressed_fica_pulado() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![action("echo ok")];
        input.on_suppressed = vec![action("echo x")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(step_statuses(&run), [Status::Success, Status::Skipped]);
    assert!(run.steps.iter().all(|step| !step.suppressed));
}

#[tokio::test]
async fn run_que_falha_nao_roda_on_suppressed() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3), print_env(&[], "exit 1")];
        input.on_failure = vec![action("echo falha")];
        input.on_suppressed = vec![action("echo x")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Failed,
            Status::Success,
            Status::Skipped
        ]
    );
    assert!(run.steps[0].suppressed);
    assert!(!run.steps[1].suppressed);
}

#[tokio::test]
async fn falha_em_on_suppressed_falha_o_run() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3)];
        input.on_failure = vec![action("echo falha")];
        input.on_suppressed = vec![print_env(&[], "exit 1"), action("echo x")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Failed,
            Status::Skipped
        ]
    );
    assert!(!run.steps[2].suppressed);
}

#[tokio::test]
async fn suppressed_steps_lista_varias_acoes() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![
            ignored_failure("A", 3),
            ignored_failure("B", 4),
            print_env(&["DEPLOYER_SUPPRESSED_STEPS"], "exit 0"),
        ];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(output(&fixture, run.id, 2), ["A, B"]);
}

#[tokio::test]
async fn erro_ignorado_em_on_success_roda_on_suppressed_uma_vez() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![action("echo ok")];
        input.on_success = vec![ignored_failure("X", 2)];
        input.on_suppressed = vec![action("echo aviso")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert!(run.steps[1].suppressed);
    assert_eq!(run.steps[2].status, Status::Success);
    assert_eq!(output(&fixture, run.id, 2), ["aviso"]);
}

#[tokio::test]
async fn erro_ignorado_em_on_recovery_roda_on_suppressed_uma_vez() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![action("echo ok")];
        input.on_success = vec![action("echo sucesso")];
        input.on_recovery = vec![ignored_failure("Recuperacao", 2)];
        input.on_suppressed = vec![print_env(&["DEPLOYER_SUPPRESSED_STEPS"], "exit 0")];
    });
    let previous = fixture
        .db
        .create_run(&fixture.pipeline, "manual", None, None, None)
        .unwrap();
    fixture
        .db
        .set_run_status(previous.id, Status::Failed)
        .unwrap();

    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Success,
            Status::Success,
            Status::Failed,
            Status::Success
        ]
    );
    assert!(run.steps[2].suppressed);
    assert_eq!(output(&fixture, run.id, 3), ["Recuperacao"]);
}

#[tokio::test]
async fn erro_ignorado_dentro_de_on_suppressed_nao_repete() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3)];
        input.on_suppressed = vec![
            ignored_failure("B", 4),
            print_env(&["DEPLOYER_SUPPRESSED_STEPS"], "exit 0"),
        ];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [Status::Failed, Status::Failed, Status::Success]
    );
    assert!(run.steps[1].suppressed);
    assert_eq!(output(&fixture, run.id, 2), ["A, B"]);
}

#[tokio::test]
async fn falha_em_on_success_nao_roda_nenhum_aviso() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3)];
        input.on_failure = vec![action("echo falha")];
        input.on_success = vec![print_env(&[], "exit 1")];
        input.on_suppressed = vec![action("echo x")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Failed,
            Status::Skipped
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn erro_ignorado_em_aguardando_aprovacao() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval("Publicar?")];
        input.on_waiting = vec![ignored_failure("W", 5)];
        input.on_suppressed = vec![print_env(&["DEPLOYER_SUPPRESSED_STEPS"], "exit 0")];
    });
    let run = fixture.start().await;
    let waiting = fixture.wait_waiting(run.id).await;
    assert!(waiting.steps[1].suppressed);
    assert_eq!(waiting.steps[2].status, Status::Queued);
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Operador", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [Status::Success, Status::Failed, Status::Success]
    );
    assert_eq!(output(&fixture, run.id, 2), ["W"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelamento_dentro_de_on_suppressed_roda_on_cancel() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3)];
        input.on_cancel = vec![print_env(
            &["DEPLOYER_STATUS", "DEPLOYER_SUPPRESSED_STEPS"],
            "exit 0",
        )];
        input.on_suppressed = vec![
            Action {
                continue_on_error: true,
                ..long_action()
            },
            action("echo nunca"),
        ];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            run.steps[2].status == Status::Running
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Cancelled,
            Status::Skipped
        ]
    );
    assert!(run.steps[0].suppressed);
    assert!(!run.steps[2].suppressed);
    assert_eq!(output(&fixture, run.id, 1), ["cancelled", "A"]);
}

#[tokio::test]
async fn runs_failure_hook_with_main_failure_context() {
    let fixture = Fixture::with_hooks(
        vec![
            print_env(
                &[
                    "DEPLOYER_PIPELINE",
                    "DEPLOYER_RUN_NUMBER",
                    "DEPLOYER_STATUS",
                ],
                "exit 3",
            ),
            action("echo pulado"),
        ],
        vec![],
        vec![print_env(&["DEPLOYER_FAILED_STEP", "DEPLOYER_STATUS"], "")],
        vec![action("echo pulado")],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Success,
            Status::Skipped
        ]
    );
    assert_eq!(run.steps[2].group, StepGroup::OnFailure);
    let output = |step| {
        fixture
            .db
            .get_logs(run.id, step, 0)
            .unwrap()
            .into_iter()
            .filter(|line| line.stream == "out")
            .map(|line| line.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(output(0), ["Teste", "1", "running"]);
    assert_eq!(output(2), ["Comando", "failed"]);
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn computes_changeset_from_previous_successful_run() {
    // A acao simula o "git fetch/reset" do deploy: cria um commit novo na pasta do pipeline.
    let commit = if cfg!(windows) {
        "echo %RANDOM%>>b.txt && git add b.txt && git commit -q -m Deploy"
    } else {
        "echo $$ >> b.txt && git add b.txt && git commit -q -m Deploy"
    };
    let fixture = Fixture::with_hooks(
        vec![action(commit)],
        vec![],
        vec![],
        vec![print_env(
            &[
                "DEPLOYER_PRE_COMMIT",
                "DEPLOYER_HEAD_COMMIT",
                "DEPLOYER_STATS_COMMITS",
                "DEPLOYER_FILES_ADDED",
                "DEPLOYER_COMMIT",
            ],
            "",
        )],
    );
    let dir = std::path::Path::new(&fixture.pipeline.workdir);
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "dev@example.com"]);
    git(dir, &["config", "user.name", "Dev"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        dir.join("a.txt"),
        "um
",
    )
    .unwrap();
    git(dir, &["add", "a.txt"]);
    git(dir, &["commit", "-q", "-m", "Primeiro"]);

    // Run 1: sem deploy anterior, compara o HEAD novo com o pai.
    let first = fixture.finish(fixture.start().await.id).await;
    assert_eq!(
        first.status,
        Status::Success,
        "{:?}",
        fixture.logs(first.id)
    );
    let head1 = git(dir, &["rev-parse", "HEAD"]);
    assert_eq!(first.pre_commit, None);
    assert_eq!(first.head_commit.as_deref(), Some(head1.as_str()));
    assert_eq!(first.commit.as_deref(), Some(&head1[..7]));
    assert_eq!(first.commit_message.as_deref(), Some("Deploy"));
    let changes = fixture.db.get_run_changes(first.id).unwrap().unwrap();
    assert!(!changes.from_previous_run);
    assert_eq!((changes.total_commits, changes.added), (1, 1));

    // Run 2: base = HEAD do run 1.
    let second = fixture.finish(fixture.start().await.id).await;
    assert_eq!(second.status, Status::Success);
    let head2 = git(dir, &["rev-parse", "HEAD"]);
    assert_eq!(second.pre_commit.as_deref(), Some(head1.as_str()));
    let changes = fixture.db.get_run_changes(second.id).unwrap().unwrap();
    assert!(changes.from_previous_run);
    assert_eq!(changes.base.as_deref(), Some(head1.as_str()));
    assert_eq!(
        (changes.total_commits, changes.changed, changes.added),
        (1, 1, 0)
    );
    let hook: Vec<_> = fixture
        .db
        .get_logs(second.id, 1, 0)
        .unwrap()
        .into_iter()
        .filter(|line| line.stream == "out")
        .map(|line| line.text)
        .collect();
    assert_eq!(hook, [head1.as_str(), head2.as_str(), "1", "", &head2[..7]]);
}

#[tokio::test]
async fn runs_success_hook_and_skips_failure_hook() {
    let fixture = Fixture::with_hooks(
        vec![action("echo ok")],
        vec![],
        vec![action("exit 3")],
        vec![action("echo sucesso")],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [Status::Success, Status::Skipped, Status::Success]
    );
    assert_eq!(run.steps[2].group, StepGroup::OnSuccess);
}

#[tokio::test]
async fn success_hook_failure_fails_run_and_skips_remaining_hook_steps() {
    let fixture = Fixture::with_hooks(
        vec![action("echo ok")],
        vec![],
        vec![action("echo pulado")],
        vec![action("exit 3"), action("echo pulado")],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Success,
            Status::Skipped,
            Status::Failed,
            Status::Skipped
        ]
    );
}

type Requests = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

async fn notification_server(
    status: axum::http::StatusCode,
) -> (String, Requests, tokio::task::JoinHandle<()>) {
    use axum::{Json, Router, extract::OriginalUri, routing::post};

    let requests = Requests::default();
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(post(
        move |OriginalUri(uri): OriginalUri, Json(payload): Json<serde_json::Value>| {
            let received = received.clone();
            async move {
                received
                    .lock()
                    .unwrap()
                    .push((uri.path().to_owned(), payload));
                (status, "resposta do servidor")
            }
        },
    ));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, requests, server)
}

#[tokio::test]
async fn sends_teams_and_telegram_and_masks_credentials() {
    let (base, requests, server) = notification_server(axum::http::StatusCode::OK).await;
    let teams_url = format!("{base}/teams/private-webhook");
    let token = "bot-secret";
    let mut fixture = Fixture::with_hooks(
        vec![action("exit 3")],
        vec![
            EnvVar {
                key: "TEAMS_URL".into(),
                value: teams_url.clone(),
                secret: false,
                ..Default::default()
            },
            EnvVar {
                key: "TELEGRAM_TOKEN".into(),
                value: token.into(),
                secret: true,
                ..Default::default()
            },
            EnvVar {
                key: "CHAT".into(),
                value: "-42".into(),
                secret: false,
                ..Default::default()
            },
        ],
        vec![
            Action {
                kind: ActionKind::Teams,
                url: Some("${TEAMS_URL}".into()),
                ..Action::default()
            },
            Action {
                kind: ActionKind::Telegram,
                url: Some(format!("{base}/")),
                token: Some("${TELEGRAM_TOKEN}".into()),
                chat_id: Some("${CHAT}".into()),
                script:
                    "Aviso ${DEPLOYER_PIPELINE} ${DEPLOYER_STATUS}${UNKNOWN}\n${TELEGRAM_TOKEN}"
                        .into(),
                ..Action::default()
            },
            Action {
                kind: ActionKind::Teams,
                url: Some("${TEAMS_URL}".into()),
                script: "${TEAMS_URL}".into(),
                ..Action::default()
            },
        ],
        vec![],
    );
    fixture.runner.public_url = "https://deployer.example".into();
    let run = fixture
        .runner
        .start(
            fixture.pipeline.clone(),
            TriggerInfo {
                trigger: "push".into(),
                triggered_by: Some("Ana".into()),
                commit: Some("abc123".into()),
                commit_message: Some("Atualiza app".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let run = fixture.finish(run.id).await;
    server.abort();
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Success,
            Status::Success
        ]
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let (path, teams) = &requests[0];
    assert_eq!(path, "/teams/private-webhook");
    assert_eq!(teams["type"], "message");
    let attachment = &teams["attachments"][0];
    assert_eq!(
        attachment["contentType"],
        "application/vnd.microsoft.card.adaptive"
    );
    let card = &attachment["content"];
    assert_eq!(card["version"], "1.4");
    assert_eq!(card["body"][0]["color"], "Attention");
    assert_eq!(card["body"][0]["text"], "❌ Teste #1 falhou");
    let run_url = format!("https://deployer.example/#/runs/{}", run.id);
    assert_eq!(
        card["body"][1]["text"],
        format!(
            "Passo que falhou: Comando\n\nBranch: main\n\nCommit: abc123 - Atualiza app\n\nDisparado por: Ana\n\n{run_url}"
        )
    );
    assert_eq!(card["actions"][0]["type"], "Action.OpenUrl");
    assert_eq!(card["actions"][0]["url"], run_url);
    let (path, telegram) = &requests[1];
    assert_eq!(path, &format!("/bot{token}/sendMessage"));
    assert_eq!(
        telegram,
        &json!({
            "chat_id": "-42",
            "text": format!("Aviso Teste failed\n{token}"),
            "disable_web_page_preview": true,
        })
    );
    assert_eq!(
        requests[2].1["attachments"][0]["content"]["body"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for step in &run.steps {
        for line in fixture.db.get_logs(run.id, step.index, 0).unwrap() {
            assert!(!line.text.contains(token));
            assert!(!line.text.contains(&teams_url));
        }
    }
}

#[tokio::test]
async fn notification_http_error_fails_step() {
    let (base, requests, server) =
        notification_server(axum::http::StatusCode::INTERNAL_SERVER_ERROR).await;
    let fixture = Fixture::with_hooks(
        vec![],
        vec![],
        vec![],
        vec![Action {
            kind: ActionKind::Teams,
            url: Some(base),
            ..Action::default()
        }],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert_eq!(run.steps[0].exit_code, Some(1));
    let requests = requests.lock().unwrap();
    let heading = &requests[0].1["attachments"][0]["content"]["body"][0];
    assert_eq!(heading["text"], "✅ Teste #1 concluido com sucesso");
    assert_eq!(heading["color"], "Good");
    assert!(
        fixture
            .logs(run.id)
            .iter()
            .any(|line| { line.stream == "err" && line.text == "HTTP 500: resposta do servidor" })
    );
}

// ---------------------------------------------------------------- acao desligada, condicoes, tentativas

/// Acao que imprime uma variavel (cmd no Windows, sh no resto).
fn echo_var(name: &str) -> Action {
    action(&if cfg!(windows) {
        format!("echo %{name}%")
    } else {
        format!("echo \"${name}\"")
    })
}

fn print_file_var(name: &str) -> Action {
    action(&if cfg!(windows) {
        format!("type \"%{name}%\"")
    } else {
        format!("cat \"${name}\"")
    })
}

fn config_var(value: &str, secret: bool) -> EnvVar {
    EnvVar {
        key: "CONFIG".into(),
        value: value.into(),
        secret,
        kind: EnvKind::File,
        ..Default::default()
    }
}

#[tokio::test]
async fn file_var_gets_path_and_is_removed_after_run() {
    let key =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA0123456789+/\n-----END OPENSSH PRIVATE KEY-----";
    let fixture = Fixture::new(
        vec![
            echo_var("CONFIG"),
            print_file_var("CONFIG"),
            print_file_var("DEPLOY_KEY"),
        ],
        vec![
            config_var("a=1\nb=2\n", false),
            EnvVar {
                key: "DEPLOY_KEY".into(),
                value: key.into(),
                secret: true,
                kind: EnvKind::SshKey,
                ..Default::default()
            },
        ],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(output(&fixture, run.id, 1), ["a=1", "b=2"]);
    assert_eq!(output(&fixture, run.id, 2), ["***", "***", "***"]);
    let lines = output(&fixture, run.id, 0);
    let path = Path::new(&lines[0]);
    assert!(path.is_absolute());
    assert!(path.ends_with(Path::new("vars").join("CONFIG")));
    assert!(!path.exists());
    assert!(!path.parent().unwrap().parent().unwrap().exists());
}

#[tokio::test]
async fn file_var_removed_when_run_fails_or_is_cancelled() {
    for cancel in [false, true] {
        let fixture = Fixture::new(
            vec![
                echo_var("CONFIG"),
                if cancel {
                    long_action()
                } else {
                    action("exit 1")
                },
            ],
            vec![config_var("a=1\nb=2\n", false)],
        );
        let run = fixture.start().await;
        if cancel {
            fixture
                .wait_for(run.id, Duration::from_secs(10), |run| {
                    run.steps[1].status == Status::Running
                })
                .await;
            let lines = output(&fixture, run.id, 0);
            assert!(Path::new(&lines[0]).is_file());
            assert!(fixture.runner.cancel(run.id).await.unwrap());
        }
        let run = fixture.finish(run.id).await;
        assert_eq!(
            run.status,
            if cancel {
                Status::Cancelled
            } else {
                Status::Failed
            }
        );
        let lines = output(&fixture, run.id, 0);
        let path = Path::new(&lines[0]);
        assert!(!path.exists());
        assert!(!path.parent().unwrap().parent().unwrap().exists());
    }
}

#[tokio::test]
async fn secret_file_var_masks_content_and_values_show_path() {
    let long_line = "conteudo-secreto".repeat(640);
    let content =
        format!("senha-muito-longa-123456\r\nchave-secundaria-987654\n{long_line}\ncurta\n");
    let fixture = Fixture::new(
        vec![echo_var("CONFIG"), print_file_var("CONFIG")],
        vec![config_var(&content, true)],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(output(&fixture, run.id, 1), ["***", "***", "***", "curta"]);
    let values = fixture.db.get_run_values(run.id).unwrap();
    let file = values.iter().find(|var| var.key == "CONFIG").unwrap();
    assert_eq!(file.kind, EnvKind::File);
    assert!(file.secret);
    assert_eq!(output(&fixture, run.id, 0), [file.value.as_str()]);
}

/// Saida (stream "out") de um passo.
fn output(fixture: &Fixture, run_id: Id, step: usize) -> Vec<String> {
    fixture
        .db
        .get_logs(run_id, step, 0)
        .unwrap()
        .into_iter()
        .filter(|line| line.stream == "out")
        .map(|line| line.text)
        .collect()
}

/// Mensagens do deployer (stream "sys") de um passo.
fn sys(fixture: &Fixture, run_id: Id, step: usize) -> Vec<String> {
    fixture
        .db
        .get_logs(run_id, step, 0)
        .unwrap()
        .into_iter()
        .filter(|line| line.stream == "sys")
        .map(|line| line.text)
        .collect()
}

fn condition(kind: ConditionKind, key: &str, value: &str) -> Condition {
    Condition {
        kind,
        key: key.into(),
        value: value.into(),
    }
}

fn with_conditions(script: &str, conditions: Vec<Condition>) -> Action {
    Action {
        conditions,
        ..action(script)
    }
}

fn with_result(name: &str, expected: &str) -> Action {
    with_conditions(
        "echo ok",
        vec![condition(ConditionKind::ActionStatus, name, expected)],
    )
}

#[tokio::test]
async fn condicao_resultado_de_outra_acao_e_modo_qualquer() {
    let by_result = |value| condition(ConditionKind::ActionStatus, "Testes", value);
    let by_env = || condition(ConditionKind::VarIs, "AMBIENTE", "dev");
    let any = |name: &str, result| Action {
        name: name.into(),
        condition_mode: ConditionMode::Any,
        ..with_conditions("echo ok", vec![by_env(), by_result(result)])
    };
    let fixture = Fixture::new(
        vec![
            Action {
                name: "Testes".into(),
                continue_on_error: true,
                ..action("exit 3")
            },
            Action {
                name: "Avisar".into(),
                ..with_result("Testes", "failed")
            },
            Action {
                name: "Publicar".into(),
                ..with_result("Testes", "success")
            },
            Action {
                name: "Erro ignorado".into(),
                ..with_result("Testes", "suppressed")
            },
            any("Qualquer", "failed"),
            any("Nenhuma", "skipped"),
        ],
        vec![EnvVar {
            key: "AMBIENTE".into(),
            value: "producao".into(),
            secret: false,
            ..Default::default()
        }],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Skipped,
            Status::Success,
            Status::Success,
            Status::Skipped
        ]
    );
    assert!(run.steps[0].suppressed);
    assert!(sys(&fixture, run.id, 2).iter().any(|line| {
        line == "Condição não atendida: a ação \"Testes\" falhou com erro ignorado, esperado: terminou com sucesso"
    }));
    assert!(
        sys(&fixture, run.id, 5)
            .iter()
            .any(|line| line.starts_with("Nenhuma condição atendida: "))
    );
}

#[tokio::test]
async fn condicao_sobre_acao_pulada_em_outro_grupo() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![
            Action {
                name: "Testes".into(),
                ..action("exit 1")
            },
            Action {
                name: "Publicar".into(),
                ..action("echo x")
            },
        ];
        input.on_failure = vec![
            Action {
                name: "Rollback".into(),
                ..with_result("Publicar", "failed")
            },
            Action {
                name: "Avisar".into(),
                ..with_result("Testes", "failed")
            },
            with_result("Confirmar publicação", "skipped"),
        ];
        input.on_success = vec![Action {
            name: "Confirmar publicação".into(),
            ..action("echo x")
        }];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Skipped,
            Status::Success,
            Status::Success,
            Status::Skipped,
        ]
    );
    assert_eq!(
        sys(&fixture, run.id, 2),
        ["Condição não atendida: a ação \"Publicar\" foi pulada, esperado: falhou"]
    );
}

#[tokio::test]
async fn condicao_sobre_acao_que_ainda_nao_rodou() {
    let fixture = Fixture::new(
        vec![
            Action {
                name: "Antes".into(),
                ..with_result("Depois", "success")
            },
            Action {
                name: "Depois".into(),
                ..action("echo x")
            },
        ],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(step_statuses(&run), [Status::Skipped, Status::Success]);
    assert_eq!(
        sys(&fixture, run.id, 0),
        ["Condição não atendida: a ação \"Depois\" ainda não terminou"]
    );
}

#[tokio::test]
async fn condicao_dia_e_hora_no_runner() {
    let ranges = vec![
        condition(ConditionKind::HourRange, "00:00", "12:00"),
        condition(ConditionKind::HourRange, "12:00", "00:00"),
    ];
    let fixture = Fixture::new(
        vec![
            Action {
                name: "Dia".into(),
                ..with_conditions(
                    "echo ok",
                    vec![condition(ConditionKind::Weekday, "", "0,1,2,3,4,5,6")],
                )
            },
            Action {
                name: "Qualquer hora".into(),
                condition_mode: ConditionMode::Any,
                ..with_conditions("echo ok", ranges.clone())
            },
            Action {
                name: "Nunca".into(),
                ..with_conditions("echo ok", ranges)
            },
        ],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(
        step_statuses(&run),
        [Status::Success, Status::Success, Status::Skipped]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn condicoes_entre_grupo_principal_e_on_waiting() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![
            Action {
                name: "Testes".into(),
                ..action("echo ok")
            },
            Action {
                name: "Aprovar".into(),
                ..approval("Publicar?")
            },
            Action {
                name: "Publicar".into(),
                ..with_result("Avisar", "success")
            },
        ];
        input.on_waiting = vec![
            Action {
                name: "Avisar".into(),
                ..with_result("Testes", "success")
            },
            with_result("Aprovar", "success"),
        ];
    });
    let run = fixture.start().await;
    let waiting = fixture.wait_waiting(run.id).await;
    assert_eq!(
        step_statuses(&waiting),
        [
            Status::Success,
            Status::Waiting,
            Status::Queued,
            Status::Success,
            Status::Skipped
        ]
    );
    assert_eq!(
        sys(&fixture, run.id, 4),
        ["Condição não atendida: a ação \"Aprovar\" ainda não terminou"]
    );
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Operador", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(run.steps[2].status, Status::Success);
}

#[tokio::test(flavor = "multi_thread")]
async fn condicao_sobre_aprovacao_rejeitada_ou_expirada() {
    for timeout in [None, Some(1)] {
        let fixture = Fixture::with_input(|input| {
            input.actions = vec![Action {
                name: "Aprovar".into(),
                continue_on_error: true,
                timeout_secs: timeout,
                ..approval("Publicar?")
            }];
            input.on_cancel = vec![
                with_result("Aprovar", "suppressed"),
                with_result("Aprovar", "failed"),
            ];
        });
        let run = fixture.start().await;
        if timeout.is_none() {
            fixture.wait_waiting(run.id).await;
            assert!(
                fixture
                    .runner
                    .approve(run.id, false, "Operador", None)
                    .await
                    .unwrap()
            );
        }
        let run = fixture.finish(run.id).await;
        assert_eq!(run.status, Status::Cancelled);
        assert_eq!(
            step_statuses(&run),
            [Status::Failed, Status::Skipped, Status::Success]
        );
        assert!(!run.steps[0].suppressed);
        assert_eq!(
            sys(&fixture, run.id, 1),
            [
                "Condição não atendida: a ação \"Aprovar\" falhou, esperado: falhou com erro ignorado"
            ]
        );
    }
}

#[tokio::test]
async fn disabled_action_is_skipped() {
    let fixture = Fixture::new(
        vec![
            Action {
                disabled: true,
                ..action("exit 3")
            },
            action("echo depois"),
        ],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(step_statuses(&run), [Status::Skipped, Status::Success]);
    assert_eq!(sys(&fixture, run.id, 0), ["Ação desligada"]);
}

#[tokio::test]
async fn conditions_on_variables_and_trigger() {
    let fixture = Fixture::new(
        vec![
            with_conditions(
                "echo producao",
                vec![condition(ConditionKind::VarIs, "AMBIENTE", "producao")],
            ),
            with_conditions(
                "echo dev",
                vec![condition(ConditionKind::VarIs, "AMBIENTE", "dev")],
            ),
            with_conditions(
                "echo ana",
                vec![
                    condition(ConditionKind::TriggeredBy, "", "Bia, ana"),
                    condition(ConditionKind::VarContains, "AMBIENTE", "duc"),
                    condition(ConditionKind::VarIsNot, "AMBIENTE", "${OUTRO}"),
                ],
            ),
            with_conditions(
                "echo manual",
                vec![condition(ConditionKind::TriggeredBy, "", "manual")],
            ),
            with_conditions(
                "echo push",
                vec![condition(ConditionKind::TriggeredBy, "", "webhook, Bia")],
            ),
        ],
        vec![
            EnvVar {
                key: "AMBIENTE".into(),
                value: "producao".into(),
                secret: false,
                ..Default::default()
            },
            EnvVar {
                key: "OUTRO".into(),
                value: "homologacao".into(),
                secret: false,
                ..Default::default()
            },
        ],
    );
    let run = fixture
        .start_with(TriggerInfo {
            trigger: "manual".into(),
            triggered_by: Some("Ana".into()),
            ..TriggerInfo::default()
        })
        .await;
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Success,
            Status::Skipped,
            Status::Success,
            Status::Success,
            Status::Skipped
        ]
    );
    assert_eq!(
        sys(&fixture, run.id, 1),
        ["Condição não atendida: AMBIENTE = \"producao\", esperado \"dev\""]
    );
    assert_eq!(
        sys(&fixture, run.id, 4),
        ["Condição não atendida: disparado por \"Ana\" (manual), esperado \"webhook, Bia\""]
    );
    assert!(output(&fixture, run.id, 1).is_empty());
}

fn init_repo(dir: &std::path::Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "dev@example.com"]);
    git(dir, &["config", "user.name", "Dev"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("a.txt"), "um\n").unwrap();
    git(dir, &["add", "a.txt"]);
    git(dir, &["commit", "-q", "-m", "Primeiro"]);
}

#[tokio::test]
async fn failed_changeset_refresh_clears_previous_changes_and_retries() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    let pipeline = &fixture.pipeline;
    let dir = Path::new(&pipeline.workdir);
    init_repo(dir);
    let head = git(dir, &["rev-parse", "HEAD"]);
    let run = fixture
        .db
        .create_run(pipeline, "push", None, Some(&head), Some("Primeiro"))
        .unwrap();
    let mut env = fixture.runner.action_env(pipeline, &run);
    fixture
        .runner
        .refresh_changes(pipeline, run.id, &mut env, Some(0))
        .await
        .unwrap();
    assert_eq!(env["DEPLOYER_HEAD_COMMIT"], head);
    assert_eq!(env["DEPLOYER_CHANGED_FILES"], "A a.txt");
    assert!(fixture.db.get_run_changes(run.id).unwrap().is_some());

    // O ref resolve para um hash, mas o objeto nao existe.
    let missing = "0123456789012345678901234567890123456789";
    let head_ref = dir.join(".git/refs/heads/main");
    std::fs::write(&head_ref, format!("{missing}\n")).unwrap();
    assert_eq!(changeset::head(dir).await.as_deref(), Some(missing));
    fixture
        .runner
        .step_log(run.id, 0, &[])
        .write("out", "antes")
        .unwrap();
    fixture
        .runner
        .refresh_changes(pipeline, run.id, &mut env, Some(0))
        .await
        .unwrap();

    assert!(fixture.db.get_run_changes(run.id).unwrap().is_none());
    let saved = fixture.db.get_run(run.id).unwrap().unwrap();
    assert!(saved.head_commit.is_none());
    assert_eq!(saved.commit.as_deref(), Some(head.as_str()));
    assert_eq!(env["DEPLOYER_COMMIT"], head);
    assert_eq!(env["DEPLOYER_COMMIT_MESSAGE"], "Primeiro");
    assert!(env["DEPLOYER_CHANGES_SUMMARY"].is_empty());
    for (key, _) in changeset::env_vars(&Default::default()) {
        assert!(env[&key].is_empty(), "{key}");
    }
    fixture
        .runner
        .step_log(run.id, 0, &[])
        .write("out", "depois")
        .unwrap();
    let logs = fixture.logs(run.id);
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0].text, "antes");
    assert_eq!(logs[1].stream, "sys");
    assert!(
        logs[1]
            .text
            .starts_with("Falha ao calcular as mudanças da execução:")
    );
    assert_eq!(logs[2].text, "depois");

    std::fs::write(head_ref, format!("{head}\n")).unwrap();
    fixture
        .runner
        .refresh_changes(pipeline, run.id, &mut env, Some(0))
        .await
        .unwrap();
    assert_eq!(env["DEPLOYER_HEAD_COMMIT"], head);
    assert_eq!(env["DEPLOYER_CHANGED_FILES"], "A a.txt");
    assert!(fixture.db.get_run_changes(run.id).unwrap().is_some());
}

#[tokio::test]
async fn failed_request_write_finishes_run_before_returning_error() {
    let fixture = Fixture::new(vec![action("echo ok")], vec![]);
    fixture
        .db
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_run_request BEFORE UPDATE OF comment ON runs
             BEGIN SELECT RAISE(ABORT, 'erro de teste'); END;",
        )
        .unwrap();
    let error = fixture
        .runner
        .start(
            fixture.pipeline.clone(),
            TriggerInfo {
                trigger: "manual".into(),
                comment: Some("Teste".into()),
                ..TriggerInfo::default()
            },
        )
        .await
        .unwrap_err();

    assert!(error.to_string().contains("erro de teste"));
    let runs = fixture.db.list_runs(Some(fixture.pipeline.id), 10).unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.status, Status::Failed);
    assert_eq!(step_statuses(run), [Status::Skipped]);
    assert!(run.finished_at.is_some());
    assert!(!fixture.runner.has_queued(fixture.pipeline.id));
    let logs = fixture.db.get_logs(run.id, 0, 0).unwrap();
    assert!(logs.iter().any(|line| {
        line.stream == "sys" && line.text == "Falha ao registrar a execução: erro de teste"
    }));
}

#[tokio::test]
async fn erro_interno_fecha_os_passos_e_roda_em_caso_de_falha() {
    let fixture = Fixture::with_hooks(
        vec![
            Action {
                name: "Publicar".into(),
                ..action("echo ok")
            },
            action("echo nunca"),
        ],
        vec![],
        vec![print_env(
            &["DEPLOYER_STATUS", "DEPLOYER_FAILED_STEP"],
            "exit 0",
        )],
        vec![],
    );
    // Falha do banco no meio do run (como disco cheio): gravar o sucesso do primeiro passo da erro.
    fixture
        .db
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER disco_cheio BEFORE UPDATE OF status ON run_steps
              WHEN NEW.idx = 0 AND NEW.status = 'success'
             BEGIN SELECT RAISE(ABORT, 'disco cheio (teste)'); END;",
        )
        .unwrap();
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    // Nenhum passo fica rodando ou na fila, e Em caso de falha avisou.
    assert_eq!(
        step_statuses(&run),
        [Status::Failed, Status::Skipped, Status::Success]
    );
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().any(
            |m| m.starts_with("Erro interno do deployer:") && m.contains("disco cheio (teste)")
        ),
        "{messages:?}"
    );
    assert_eq!(output(&fixture, run.id, 2), ["failed", "Publicar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_files_condition_uses_run_changeset() {
    let commit = if cfg!(windows) {
        "echo %RANDOM%>>b.txt && git add b.txt && git commit -q -m Deploy"
    } else {
        "echo $$ >> b.txt && git add b.txt && git commit -q -m Deploy"
    };
    let docs = || {
        with_conditions(
            "echo docs",
            vec![condition(ConditionKind::ChangedFiles, "*.md, docs/**", "")],
        )
    };
    let fixture = Fixture::new(
        vec![
            action(commit),
            docs(),
            with_conditions(
                "echo b",
                vec![condition(ConditionKind::ChangedFiles, "src/**\nb.txt", "")],
            ),
        ],
        vec![],
    );
    init_repo(std::path::Path::new(&fixture.pipeline.workdir));

    // Primeiro deploy (sem run anterior com sucesso): a condicao vale.
    let first = fixture.finish(fixture.start().await.id).await;
    assert_eq!(
        step_statuses(&first),
        [Status::Success; 3],
        "{:?}",
        fixture.logs(first.id)
    );

    // Segundo: so b.txt mudou.
    let second = fixture.finish(fixture.start().await.id).await;
    assert_eq!(second.status, Status::Success);
    assert_eq!(
        step_statuses(&second),
        [Status::Success, Status::Skipped, Status::Success]
    );
    assert_eq!(
        sys(&fixture, second.id, 1),
        [
            "Condição não atendida: nenhum arquivo alterado casa com \"*.md, docs/**\" (1 arquivo(s) no changeset)"
        ]
    );

    // Pasta sem git: sem changeset, a condicao vale.
    let plain = Fixture::new(vec![docs()], vec![]);
    let run = plain.finish(plain.start().await.id).await;
    assert_eq!(step_statuses(&run), [Status::Success]);
}

/// Falha nas duas primeiras execucoes e passa na terceira (contador em arquivos na pasta).
fn flaky_action() -> Action {
    action(if cfg!(windows) {
        "if exist c2.txt exit 0\nif exist c1.txt echo.>c2.txt\necho.>c1.txt\nexit 1"
    } else {
        "[ -f c2.txt ] && exit 0\n[ -f c1.txt ] && touch c2.txt\ntouch c1.txt\nexit 1"
    })
}

#[tokio::test]
async fn retries_failed_action() {
    let fixture = Fixture::new(
        vec![Action {
            retries: 2,
            retry_interval_secs: 1,
            ..flaky_action()
        }],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(run.steps[0].exit_code, Some(0));
    let messages = sys(&fixture, run.id, 0);
    for expected in ["Tentativa 1 de 3", "Tentativa 2 de 3", "Tentativa 3 de 3"] {
        assert!(messages.iter().any(|m| m == expected), "{messages:?}");
    }

    // Sem tentativas suficientes: falha.
    let fixture = Fixture::new(
        vec![Action {
            retries: 1,
            ..flaky_action()
        }],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[0].exit_code, Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_during_retry_interval_does_not_retry() {
    let fixture = Fixture::new(
        vec![Action {
            retries: 3,
            retry_interval_secs: 30,
            ..action("exit 1")
        }],
        vec![],
    );
    let run = fixture.start().await;
    // "Tentativa 1 de 4" e o "$ exit 1" no log: a primeira tentativa rodou.
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            sys(&fixture, run.id, 0).len() >= 2
        })
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture
        .wait_for(run.id, Duration::from_secs(5), |run| run.status.is_final())
        .await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(run.steps[0].status, Status::Cancelled);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().all(|m| m != "Tentativa 2 de 4"),
        "{messages:?}"
    );
}

// ---------------------------------------------------------------- grupos novos

#[tokio::test]
async fn recovery_runs_after_failed_run() {
    let check = action(if cfg!(windows) {
        "if exist falha.txt exit 1\nexit 0"
    } else {
        "if [ -f falha.txt ]; then exit 1; fi"
    });
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![check];
        input.on_success = vec![action("echo sucesso")];
        input.on_recovery = vec![echo_var("DEPLOYER_STATUS")];
    });
    let marker = std::path::Path::new(&fixture.pipeline.workdir).join("falha.txt");
    std::fs::write(&marker, "x").unwrap();
    let failed = fixture.finish(fixture.start().await.id).await;
    assert_eq!(failed.status, Status::Failed);
    assert_eq!(
        step_statuses(&failed),
        [Status::Failed, Status::Skipped, Status::Skipped]
    );

    std::fs::remove_file(&marker).unwrap();
    let recovered = fixture.finish(fixture.start().await.id).await;
    assert_eq!(recovered.status, Status::Success);
    assert_eq!(step_statuses(&recovered), [Status::Success; 3]);
    assert_eq!(recovered.steps[2].group, StepGroup::OnRecovery);
    assert_eq!(output(&fixture, recovered.id, 2), ["success"]);

    // Anterior ja deu certo: nao e recuperacao.
    let again = fixture.finish(fixture.start().await.id).await;
    assert_eq!(
        step_statuses(&again),
        [Status::Success, Status::Success, Status::Skipped]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_runs_on_cancel_group() {
    let mut long = long_action();
    long.script = format!("echo iniciou\n{}", long.script);
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![long, action("echo nunca")];
        input.on_failure = vec![action("echo falha")];
        input.on_success = vec![action("echo sucesso")];
        input.on_recovery = vec![action("echo voltou")];
        input.on_cancel = vec![echo_var("DEPLOYER_STATUS")];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            output(&fixture, run.id, 0).iter().any(|t| t == "iniciou")
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Cancelled,
            Status::Skipped,
            Status::Skipped,
            Status::Skipped,
            Status::Skipped,
            Status::Success
        ]
    );
    assert_eq!(run.steps[5].group, StepGroup::OnCancel);
    assert_eq!(output(&fixture, run.id, 5), ["cancelled"]);
    let values = fixture.db.get_run_values(run.id).unwrap();
    assert!(
        values
            .iter()
            .any(|v| v.key == "DEPLOYER_STATUS" && v.value == "cancelled")
    );
}

#[tokio::test]
async fn cancel_is_rejected_after_final_status_is_decided() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![action("echo ok")];
        input.on_cancel = vec![action("echo cancelado")];
    });
    let run = fixture.start().await;
    // Neste runtime o executor so avanca quando o teste devolve o controle.
    let (status, signal) = fixture.runner.begin_finalization(run.id, Status::Success);
    assert_eq!(status, Status::Success);
    assert!(signal.is_none());
    assert!(!fixture.runner.cancel(run.id).await.unwrap());

    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(step_statuses(&run), [Status::Success, Status::Skipped]);
}

#[tokio::test(flavor = "multi_thread")]
async fn second_cancel_interrupts_only_on_cancel_group() {
    let mut long = long_action();
    long.script = format!("echo iniciou\n{}", long.script);
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![long.clone()];
        input.on_cancel = vec![long, action("echo nunca")];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            output(&fixture, run.id, 0).iter().any(|t| t == "iniciou")
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            output(&fixture, run.id, 1).iter().any(|t| t == "iniciou")
        })
        .await;
    let current = fixture.db.get_run(run.id).unwrap().unwrap();
    assert!(!current.status.is_final());
    assert_eq!(current.steps[0].status, Status::Cancelled);
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture
        .wait_for(run.id, Duration::from_secs(8), |run| run.status.is_final())
        .await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&run),
        [Status::Cancelled, Status::Cancelled, Status::Skipped]
    );
}

// ---------------------------------------------------------------- aprovacao

fn approval(question: &str) -> Action {
    Action {
        name: "Aprovar".into(),
        kind: ActionKind::Approval,
        script: question.into(),
        ..Action::default()
    }
}

impl Fixture {
    async fn wait_waiting(&self, id: Id) -> Run {
        self.wait_for(id, Duration::from_secs(10), |run| {
            run.status == Status::Waiting
        })
        .await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_approved_continues() {
    let fixture = Fixture::new(
        vec![
            approval("Subir ${DEPLOYER_BRANCH} para Produção?"),
            action("echo depois"),
        ],
        vec![],
    );
    let mut events = fixture.runner.events.subscribe();
    let run = fixture.start().await;
    let waiting = fixture.wait_waiting(run.id).await;
    assert_eq!(waiting.steps[0].status, Status::Waiting);
    assert_eq!(waiting.steps[1].status, Status::Queued);
    assert_eq!(waiting.steps.len(), 2);
    assert!(!Status::Waiting.is_final());
    assert_eq!(
        sys(&fixture, run.id, 0),
        ["Aguardando aprovação: Subir main para Produção?"]
    );
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", Some(" pode subir ".into()))
            .await
            .unwrap()
    );
    // Ja decidido: nao aceita outra decisao.
    assert!(
        !fixture
            .runner
            .approve(run.id, false, "Bia", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(step_statuses(&run), [Status::Success, Status::Success]);
    assert_eq!(run.approved_by.as_deref(), Some("Ana"));
    assert!(run.approved_at.is_some());
    assert_eq!(
        sys(&fixture, run.id, 0),
        [
            "Aguardando aprovação: Subir main para Produção?",
            "Aprovado por Ana: pode subir"
        ]
    );
    assert!(
        !fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let statuses = tokio::time::timeout(Duration::from_secs(5), async {
        let mut statuses = Vec::new();
        while statuses.last() != Some(&Status::Success) {
            if let Event::RunStatus { status, .. } = events.recv().await.unwrap() {
                statuses.push(status);
            }
        }
        statuses
    })
    .await
    .unwrap();
    assert_eq!(
        statuses,
        [
            Status::Running,
            Status::Waiting,
            Status::Running,
            Status::Success
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn on_waiting_roda_antes_da_espera_com_contexto_da_aprovacao() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![Action {
            name: "Liberar producao".into(),
            ..approval("Publicar ${DEPLOYER_BRANCH}?")
        }];
        input.on_waiting = vec![
            echo_var("DEPLOYER_APPROVAL_QUESTION"),
            echo_var("DEPLOYER_APPROVAL_STEP"),
        ];
    });
    let run = fixture.start().await;
    let waiting = fixture.wait_waiting(run.id).await;
    assert_eq!(
        step_statuses(&waiting),
        [Status::Waiting, Status::Success, Status::Success]
    );
    assert_eq!(output(&fixture, run.id, 1), ["Publicar main?"]);
    assert_eq!(output(&fixture, run.id, 2), ["Liberar producao"]);
    assert_eq!(
        sys(&fixture, run.id, 0),
        ["Aguardando aprovação: Publicar main?"]
    );
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(run.id).await.status, Status::Success);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_waiting_roda_apenas_antes_da_primeira_aprovacao() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval("Primeira?"), approval("Segunda?")];
        input.on_waiting = vec![echo_var("DEPLOYER_APPROVAL_QUESTION")];
    });
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let waiting_again = fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            run.steps[0].status == Status::Success && run.steps[1].status == Status::Waiting
        })
        .await;
    assert_eq!(waiting_again.steps[2].status, Status::Success);
    assert_eq!(output(&fixture, run.id, 2), ["Primeira?"]);
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(run.id).await.status, Status::Success);
}

#[tokio::test(flavor = "multi_thread")]
async fn falha_em_on_waiting_vira_aviso_sem_impedir_a_aprovacao() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval("Pode publicar?")];
        input.on_waiting = vec![action(if cfg!(windows) { "exit /b 1" } else { "exit 1" })];
    });
    let run = fixture.start().await;
    let waiting = fixture.wait_waiting(run.id).await;
    assert_eq!(waiting.status, Status::Waiting);
    assert_eq!(waiting.steps[0].status, Status::Waiting);
    assert_eq!(waiting.steps[1].status, Status::Failed);
    assert!(
        sys(&fixture, run.id, 1)
            .iter()
            .any(|line| line.contains("Aviso: ação de Aguardando aprovação falhou"))
    );
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let finished = fixture.finish(run.id).await;
    assert_eq!(finished.status, Status::Success);
    assert_eq!(finished.steps[1].status, Status::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelamento_durante_on_waiting_cancela_o_run() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval("Pode publicar?"), action("echo nunca")];
        input.on_cancel = vec![action("echo cancelado")];
        input.on_waiting = vec![long_action(), action("echo nunca")];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            run.steps[3].status == Status::Running
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let finished = fixture.finish(run.id).await;
    assert_eq!(finished.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&finished),
        [
            Status::Cancelled,
            Status::Skipped,
            Status::Success,
            Status::Cancelled,
            Status::Skipped
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_rejected_cancels_and_runs_on_cancel() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval(""), action("echo nunca")];
        input.on_failure = vec![action("echo falha")];
        input.on_cancel = vec![echo_var("DEPLOYER_STATUS")];
    });
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    assert_eq!(
        sys(&fixture, run.id, 0),
        ["Aguardando aprovação: Aprovar para continuar?"]
    );
    assert!(
        fixture
            .runner
            .approve(run.id, false, "Ana", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Skipped,
            Status::Success
        ]
    );
    assert_eq!(run.approved_by.as_deref(), Some("Ana"));
    assert_eq!(sys(&fixture, run.id, 0)[1], "Rejeitado por Ana");
    assert_eq!(output(&fixture, run.id, 3), ["cancelled"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_timeout_rejects() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![Action {
            timeout_secs: Some(1),
            ..approval("Pode?")
        }];
        input.on_cancel = vec![action("echo cancelou")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(step_statuses(&run), [Status::Failed, Status::Success]);
    assert_eq!(run.approved_by, None);
    assert_eq!(
        sys(&fixture, run.id, 0),
        [
            "Aguardando aprovação: Pode?",
            "Tempo limite de 1s esgotado: rejeitado automaticamente"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_waiting_for_approval() {
    let fixture = Fixture::new(vec![approval("Pode?"), action("echo nunca")], vec![]);
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(step_statuses(&run), [Status::Cancelled, Status::Skipped]);
    assert_eq!(sys(&fixture, run.id, 0)[1], "Cancelado");
}

// ---------------------------------------------------------------- variaveis entre acoes e valores

#[tokio::test]
async fn valores_mascaram_segredo_de_integracao_usada_no_run() {
    use crate::integrations::{IntegrationInput, IntegrationKind};

    let (base, _, server) = notification_server(axum::http::StatusCode::OK).await;
    let endpoint = format!("{base}/segredo-da-integracao");
    let writer = action(&if cfg!(windows) {
        format!(">>\"%DEPLOYER_ENV_FILE%\" echo COPIA={endpoint}")
    } else {
        format!("echo 'COPIA={endpoint}' >> \"$DEPLOYER_ENV_FILE\"")
    });
    let mut fixture = Fixture::new(
        vec![
            Action {
                kind: ActionKind::Teams,
                ..Default::default()
            },
            writer,
        ],
        vec![],
    );
    let integration = fixture
        .db
        .create_integration(&IntegrationInput {
            project_id: None,
            kind: IntegrationKind::Teams,
            name: "Teams de teste".into(),
            settings: Default::default(),
            secrets: [("url".into(), endpoint)].into(),
        })
        .unwrap();
    fixture.pipeline.actions[0].integration_id = Some(integration.id);
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let values = fixture.db.get_run_values(run.id).unwrap();
    assert_eq!(
        values
            .iter()
            .find(|value| value.key == "COPIA")
            .unwrap()
            .value,
        "***"
    );
}

#[tokio::test]
async fn env_file_passes_values_and_run_values_mask_secrets() {
    let writer = action(if cfg!(windows) {
        "echo %DEPLOYER_ENV_FILE%\n\
         >>\"%DEPLOYER_ENV_FILE%\" echo # comentario\n\
         >>\"%DEPLOYER_ENV_FILE%\" echo VERSAO=1.2.3\n\
         >>\"%DEPLOYER_ENV_FILE%\" echo deployer_x=hack\n\
         >>\"%DEPLOYER_ENV_FILE%\" echo VAZOU=x%SENHA%x\n\
         >>\"%DEPLOYER_ENV_FILE%\" echo PLAIN=trocado"
    } else {
        "echo \"$DEPLOYER_ENV_FILE\"\n\
         echo '# comentario' >> \"$DEPLOYER_ENV_FILE\"\n\
         echo VERSAO=1.2.3 >> \"$DEPLOYER_ENV_FILE\"\n\
         echo deployer_x=hack >> \"$DEPLOYER_ENV_FILE\"\n\
         echo \"VAZOU=x${SENHA}x\" >> \"$DEPLOYER_ENV_FILE\"\n\
         echo PLAIN=trocado >> \"$DEPLOYER_ENV_FILE\""
    });
    let reader = action(if cfg!(windows) {
        "echo v=%VERSAO% s=%DEPLOYER_STATUS% p=%PLAIN%"
    } else {
        "echo \"v=$VERSAO s=$DEPLOYER_STATUS p=$PLAIN\""
    });
    let secret = "senha-falsa-de-teste";
    let fixture = Fixture::new(
        vec![writer, reader],
        vec![
            EnvVar {
                key: "SENHA".into(),
                value: secret.into(),
                secret: true,
                ..Default::default()
            },
            EnvVar {
                key: "PLAIN".into(),
                value: "visivel".into(),
                secret: false,
                ..Default::default()
            },
        ],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 1), ["v=1.2.3 s=running p=trocado"]);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "Variaveis para as proximas acoes: VERSAO, VAZOU, PLAIN"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(
            |m| m == "DEPLOYER_ENV_FILE: deployer_x ignorada (nomes DEPLOYER_* sao reservados)"
        ),
        "{messages:?}"
    );
    // A pasta temporaria do run foi apagada.
    let env_file = std::path::PathBuf::from(output(&fixture, run.id, 0)[0].trim());
    assert!(env_file.is_absolute(), "{env_file:?}");
    assert!(!env_file.parent().unwrap().exists());

    let values = fixture.db.get_run_values(run.id).unwrap();
    let value = |key: &str| {
        values
            .iter()
            .find(|v| v.key == key)
            .unwrap_or_else(|| panic!("{key} ausente em {values:?}"))
    };
    let senha = value("SENHA");
    assert_eq!(
        (senha.value.as_str(), senha.secret, senha.source.as_str()),
        ("********", true, "pipeline")
    );
    let plain = value("PLAIN");
    assert_eq!(
        (plain.value.as_str(), plain.secret, plain.source.as_str()),
        ("trocado", false, "action")
    );
    let versao = value("VERSAO");
    assert_eq!(
        (versao.value.as_str(), versao.source.as_str()),
        ("1.2.3", "action")
    );
    assert_eq!(value("VAZOU").value, "x***x");
    let status = value("DEPLOYER_STATUS");
    assert_eq!(
        (status.value.as_str(), status.source.as_str()),
        ("success", "deployer")
    );
    assert_eq!(value("DEPLOYER_RUN_ID").value, run.id.to_string());
    assert!(
        values
            .iter()
            .all(|v| v.key != "DEPLOYER_ENV_FILE" && v.key != "deployer_x")
    );
    assert!(values.iter().all(|v| !v.value.contains(secret)));
}

#[tokio::test(flavor = "multi_thread")]
async fn env_file_masks_previous_secret_values() {
    let write = |assignments: &[&str]| {
        let script = assignments
            .iter()
            .map(|assignment| {
                if cfg!(windows) {
                    format!(">>\"%DEPLOYER_ENV_FILE%\" echo {assignment}")
                } else {
                    format!("echo '{assignment}' >> \"$DEPLOYER_ENV_FILE\"")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        action(&script)
    };
    let fixture = Fixture::new(
        vec![
            write(&[
                "SENHA=segredo-intermediario",
                "ALIAS=xsegredo-intermediariox",
            ]),
            write(&["senha=segredo-atual", "alias=ysegredo-intermediarioy"]),
            action("echo segredo-original segredo-intermediario segredo-atual"),
        ],
        vec![EnvVar {
            key: "SENHA".into(),
            value: "segredo-original".into(),
            secret: true,
            ..Default::default()
        }],
    );

    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 2), ["*** *** ***"]);
    let values = fixture.db.get_run_values(run.id).unwrap();
    assert_eq!(
        values
            .iter()
            .filter(|v| v.key.eq_ignore_ascii_case("alias"))
            .map(|v| (v.key.as_str(), v.value.as_str()))
            .collect::<Vec<_>>(),
        [("alias", "y***y")]
    );
    assert!(
        values
            .iter()
            .any(|v| v.key == "SENHA" && v.secret && v.source == "action")
    );
}

#[tokio::test]
async fn env_file_bloqueia_nomes_perigosos_sem_cadastro() {
    let script = [
        "PATH=/caminho/falso",
        "LD_PRELOAD=/tmp/x.so",
        "Git_Ssh_Command=evil",
        "NODE_OPTIONS=--trace-warnings",
        "VERSAO=2",
    ]
    .iter()
    .map(|assignment| {
        if cfg!(windows) {
            format!(">>\"%DEPLOYER_ENV_FILE%\" echo {assignment}")
        } else {
            format!("echo '{assignment}' >> \"$DEPLOYER_ENV_FILE\"")
        }
    })
    .collect::<Vec<_>>()
    .join("\n");
    // NODE_OPTIONS foi cadastrada pelo admin: a acao pode redefini-la.
    let fixture = Fixture::new(
        vec![
            action(&script),
            print_env(&["VERSAO", "NODE_OPTIONS"], "exit 0"),
        ],
        vec![env_var("NODE_OPTIONS", "")],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    // O PATH falso nem deixaria o shell do passo seguinte ser encontrado.
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 1), ["2", "--trace-warnings"]);
    let messages = sys(&fixture, run.id, 0);
    for key in ["PATH", "LD_PRELOAD", "Git_Ssh_Command"] {
        let expected = format!(
            "DEPLOYER_ENV_FILE: {key} ignorada (nome bloqueado por seguranca; cadastre a variavel no pipeline, no projeto ou nas globais para permitir)"
        );
        assert!(messages.contains(&expected), "{messages:?}");
    }
    assert!(
        messages
            .iter()
            .any(|m| m == "Variaveis para as proximas acoes: NODE_OPTIONS, VERSAO"),
        "{messages:?}"
    );
    let values = fixture.db.get_run_values(run.id).unwrap();
    assert!(
        values
            .iter()
            .filter(|v| v.source == "action")
            .all(|v| v.key == "NODE_OPTIONS" || v.key == "VERSAO"),
        "{values:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_and_values_endpoints() {
    let fixture = Fixture::new(vec![approval("Pode?"), action("echo ok")], vec![]);
    let app = crate::infra::http::router(crate::infra::http::AppState {
        db: fixture.db.clone(),
        events: fixture.runner.events.clone(),
        runner: fixture.runner.clone(),
        token: Some("token-falso-de-teste".into()),
        data_dir: Default::default(),
        setup_code: None,
        running: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    let post = |path: String, body: serde_json::Value| {
        http.post(format!("{base}{path}"))
            .bearer_auth("token-falso-de-teste")
            .json(&body)
            .send()
    };

    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    let response = post(
        format!("/runs/{}/approve", run.id),
        json!({"approve": "sim"}),
    )
    .await
    .unwrap();
    assert!(response.status().is_client_error());
    let response = post(
        format!("/runs/{}/approve", run.id),
        json!({"approve": true, "comment": "ok"}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 204);
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(run.approved_by.as_deref(), Some("api"));

    // Run terminado nao esta esperando aprovacao.
    let response = post(
        format!("/runs/{}/approve", run.id),
        json!({"approve": true}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 409);
    let response = post("/runs/999999/approve".into(), json!({"approve": true}))
        .await
        .unwrap();
    assert_eq!(response.status(), 404);

    let response = http
        .get(format!("{base}/runs/{}/values", run.id))
        .bearer_auth("token-falso-de-teste")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let values: Vec<crate::runs::RunValue> = response.json().await.unwrap();
    assert!(
        values
            .iter()
            .any(|v| v.key == "DEPLOYER_STATUS" && v.value == "success")
    );
    server.abort();
}

fn push(trigger: &str) -> TriggerInfo {
    TriggerInfo {
        trigger: trigger.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn skip_queued_pula_so_push_e_agendamento_na_fila() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![long_action()];
        input.skip_queued = Some(true);
    });
    let first = fixture.start_with(push("push")).await;
    fixture
        .wait_for(first.id, Duration::from_secs(10), |run| {
            run.status == Status::Running
        })
        .await;
    let manual = fixture.start_with(push("manual")).await;
    let old_push = fixture.start_with(push("push")).await;
    assert!(fixture.runner.has_queued(fixture.pipeline.id));
    let newest = fixture.start_with(push("schedule")).await;

    let old_push = fixture.db.get_run(old_push.id).unwrap().unwrap();
    assert_eq!(old_push.status, Status::Skipped);
    assert!(old_push.started_at.is_none());
    assert!(fixture.logs(old_push.id).iter().any(|line| {
        line.text == format!("Pulado: o run #{} mais novo entrou na fila", newest.number)
    }));
    // manual e o que esta rodando nao sao pulados
    let manual_now = fixture.db.get_run(manual.id).unwrap().unwrap();
    assert_eq!(manual_now.status, Status::Queued);
    let first_now = fixture.db.get_run(first.id).unwrap().unwrap();
    assert_eq!(first_now.status, Status::Running);

    for id in [newest.id, manual.id, first.id] {
        fixture.runner.cancel(id).await.unwrap();
    }
    assert_eq!(fixture.finish(first.id).await.status, Status::Cancelled);
    assert!(!fixture.runner.has_queued(fixture.pipeline.id));
}

#[tokio::test]
async fn deployer_branch_usa_o_branch_real() {
    let fixture = Fixture::with_input(|input| {
        input.branch = "release/*".into();
        input.actions = vec![echo_var("DEPLOYER_BRANCH")];
    });
    for (branch, expected) in [(Some("release/1.2"), "release/1.2"), (None, "release/*")] {
        let run = fixture
            .start_with(TriggerInfo {
                branch: branch.map(str::to_owned),
                ..push("push")
            })
            .await;
        let run = fixture.finish(run.id).await;
        assert_eq!(run.status, Status::Success);
        assert_eq!(run.branch.as_deref(), Some(expected));
        assert_eq!(output(&fixture, run.id, 0), vec![expected]);
        assert!(
            fixture
                .db
                .get_run_values(run.id)
                .unwrap()
                .iter()
                .any(|value| value.key == "DEPLOYER_BRANCH" && value.value == expected)
        );
    }
}

#[tokio::test]
async fn fila_esperta_pula_so_o_mesmo_branch() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![long_action()];
        input.branch = "release/*".into();
        input.skip_queued = Some(true);
    });
    let push_branch = |branch: &str| TriggerInfo {
        branch: Some(branch.to_owned()),
        ..push("push")
    };
    let first = fixture.start_with(push_branch("release/1")).await;
    fixture
        .wait_for(first.id, Duration::from_secs(10), |run| {
            run.status == Status::Running
        })
        .await;
    let older = fixture.start_with(push_branch("release/1")).await;
    let other = fixture.start_with(push_branch("release/2")).await;
    let newest = fixture.start_with(push_branch("release/1")).await;

    assert_eq!(
        fixture.db.get_run(older.id).unwrap().unwrap().status,
        Status::Skipped
    );
    assert_eq!(
        fixture.db.get_run(other.id).unwrap().unwrap().status,
        Status::Queued
    );
    assert_eq!(
        fixture.db.get_run(newest.id).unwrap().unwrap().status,
        Status::Queued
    );
    assert_eq!(
        fixture.db.get_run(first.id).unwrap().unwrap().status,
        Status::Running
    );
    for id in [newest.id, other.id, first.id] {
        fixture.runner.cancel(id).await.unwrap();
    }
    assert_eq!(fixture.finish(first.id).await.status, Status::Cancelled);
}

#[tokio::test]
async fn sem_skip_queued_nada_e_pulado() {
    let fixture = Fixture::with_input(|input| input.actions = vec![long_action()]);
    let first = fixture.start_with(push("push")).await;
    let second = fixture.start_with(push("push")).await;
    let _third = fixture.start_with(push("push")).await;
    let second = fixture.db.get_run(second.id).unwrap().unwrap();
    assert_eq!(second.status, Status::Queued);
    for run in fixture.db.list_runs(Some(fixture.pipeline.id), 10).unwrap() {
        fixture.runner.cancel(run.id).await.unwrap();
    }
    assert_eq!(fixture.finish(first.id).await.status, Status::Cancelled);
}

#[tokio::test]
async fn comentario_e_variaveis_do_run_ficam_gravados() {
    let fixture = Fixture::with_input(|input| {
        input.env.push(EnvVar {
            key: "VERSAO".into(),
            value: "1.0".into(),
            secret: false,
            ..Default::default()
        });
        input.site_url = Some("https://example.com".into());
        input.actions = vec![print_env(
            &["VERSAO", "DEPLOYER_RUN_COMMENT", "DEPLOYER_SITE_URL"],
            "",
        )];
    });
    let run = fixture
        .start_with(TriggerInfo {
            trigger: "manual".into(),
            comment: Some("deploy da sprint".into()),
            vars: vec![crate::runs::RunVar {
                key: "versao".into(),
                value: "2.0".into(),
            }],
            ..Default::default()
        })
        .await;
    assert_eq!(run.comment.as_deref(), Some("deploy da sprint"));
    let saved = fixture.finish(run.id).await;
    assert_eq!(saved.status, Status::Success);
    assert_eq!(saved.comment.as_deref(), Some("deploy da sprint"));
    assert_eq!(saved.run_vars.len(), 1);
    assert_eq!(saved.run_vars[0].key, "versao");
    let logs = fixture.logs(run.id);
    for expected in ["2.0", "deploy da sprint", "https://example.com"] {
        assert!(
            logs.iter()
                .any(|line| line.stream == "out" && line.text == expected)
        );
    }
    let values = fixture.db.get_run_values(run.id).unwrap();
    let version = values.iter().find(|value| value.key == "VERSAO").unwrap();
    assert_eq!(version.value, "2.0");
    assert_eq!(version.source, "run");
}

#[tokio::test]
async fn only_first_failure_considers_the_previous_run() {
    let fixture = Fixture::new(
        vec![Action {
            only_first_failure: true,
            ..action("echo ok")
        }],
        vec![],
    );
    for (previous_status, expected) in [
        (Status::Failed, Status::Skipped),
        (Status::Success, Status::Success),
    ] {
        let previous = fixture
            .db
            .create_run(&fixture.pipeline, "manual", None, None, None)
            .unwrap();
        fixture
            .db
            .set_run_status(previous.id, previous_status)
            .unwrap();
        let run = fixture.start().await;
        let finished = fixture.finish(run.id).await;
        assert_eq!(step_statuses(&finished), [expected]);
        assert_eq!(
            fixture.logs(run.id).iter().any(|line| {
                line.step == 0
                    && line.stream == "sys"
                    && line.text
                        == "Pulado: o run anterior tambem falhou (avisar so na primeira falha)"
            }),
            expected == Status::Skipped
        );
    }
}

#[tokio::test]
async fn inherited_env_priority_sources_and_log_masking() {
    use crate::infra::db::test_support::project_input;
    use crate::integrations::SECRET_MASK;

    let env = |key: &str, value: &str, secret| EnvVar {
        key: key.into(),
        value: value.into(),
        secret,
        ..Default::default()
    };
    let fixture = Fixture::new(
        vec![print_env(
            &["GLOBAL_TOKEN", "PROJECT_TOKEN", "X", "Y", "Z"],
            "",
        )],
        vec![env("X", "pipeline-x", false), env("Y", "pipeline-y", false)],
    );
    let project = fixture
        .db
        .create_project_with_env(
            &project_input("Projeto", vec![]),
            &[
                env("x", "project-x", false),
                env("y", "project-y", false),
                env("Z", "project-z", false),
                env("PROJECT_TOKEN", "segredo-do-projeto", true),
            ],
        )
        .unwrap();
    assert_eq!(project.id, fixture.pipeline.project_id);
    fixture
        .db
        .set_global_env(&[
            env("x", "global-x", false),
            env("y", "global-y", false),
            env("z", "global-z", false),
            env("W", "global-w", false),
            env("GLOBAL_TOKEN", "segredo-global", true),
        ])
        .unwrap();

    let run = fixture
        .start_with(TriggerInfo {
            trigger: "manual".into(),
            vars: vec![RunVar {
                key: "x".into(),
                value: "run-x".into(),
            }],
            ..TriggerInfo::default()
        })
        .await;
    assert_eq!(fixture.finish(run.id).await.status, Status::Success);
    let logs: Vec<_> = fixture
        .logs(run.id)
        .into_iter()
        .filter(|line| line.stream == "out")
        .map(|line| line.text)
        .collect();
    assert_eq!(logs, ["***", "***", "run-x", "pipeline-y", "project-z"]);
    let values = fixture.db.get_run_values(run.id).unwrap();
    for (key, value, source, secret) in [
        ("X", "run-x", "run", false),
        ("Y", "pipeline-y", "pipeline", false),
        ("Z", "project-z", "project", false),
        ("W", "global-w", "global", false),
        ("GLOBAL_TOKEN", SECRET_MASK, "global", true),
        ("PROJECT_TOKEN", SECRET_MASK, "project", true),
    ] {
        let matches: Vec<_> = values
            .iter()
            .filter(|v| v.key.eq_ignore_ascii_case(key))
            .collect();
        assert_eq!(matches.len(), 1, "{key}");
        let v = matches[0];
        assert_eq!(
            (&*v.key, &*v.value, &*v.source, v.secret),
            (key, value, source, secret)
        );
    }
}

fn early_exit(name: &str, message: &str) -> Action {
    Action {
        name: name.into(),
        kind: ActionKind::EarlyExit,
        script: message.into(),
        ..Action::default()
    }
}

fn env_var(key: &str, value: &str) -> EnvVar {
    EnvVar {
        key: key.into(),
        value: value.into(),
        secret: false,
        ..Default::default()
    }
}

#[tokio::test]
async fn encerrar_execucao_termina_com_sucesso_e_pula_o_resto() {
    let fixture = Fixture::with_input(|input| {
        input.env = vec![env_var("MOTIVO", "sem mudanças")];
        input.actions = vec![
            action("echo antes"),
            early_exit("Encerrar", "Nada a fazer: ${MOTIVO}"),
            action("echo depois"),
        ];
        input.on_failure = vec![action("echo falha")];
        input.on_success = vec![print_env(&["DEPLOYER_EXIT_STEP"], "exit 0")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert!(run.early_exit);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Success,
            Status::Success,
            Status::Skipped,
            Status::Skipped,
            Status::Success
        ]
    );
    assert_eq!(run.steps[1].exit_code, Some(0));
    assert_eq!(output(&fixture, run.id, 1), ["Nada a fazer: sem mudanças"]);
    assert_eq!(
        sys(&fixture, run.id, 1),
        ["Execução encerrada com sucesso: as próximas ações de Ao executar foram puladas"]
    );
    assert_eq!(
        sys(&fixture, run.id, 2),
        ["Pulada: a execução foi encerrada pela ação \"Encerrar\""]
    );
    assert_eq!(output(&fixture, run.id, 4), ["Encerrar"]);
}

#[tokio::test]
async fn encerrar_execucao_com_condicao_nao_atendida_segue() {
    let fixture = Fixture::with_input(|input| {
        input.env = vec![env_var("PARAR", "nao")];
        input.actions = vec![
            Action {
                conditions: vec![condition(ConditionKind::VarIs, "PARAR", "sim")],
                ..early_exit("Encerrar", "")
            },
            action("echo depois"),
        ];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert!(!run.early_exit);
    assert_eq!(step_statuses(&run), [Status::Skipped, Status::Success]);
    assert_eq!(output(&fixture, run.id, 1), ["depois"]);
}

#[tokio::test]
async fn encerrar_em_grupo_de_falha_so_encerra_o_grupo() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![action("exit 1")];
        input.on_failure = vec![early_exit("Parar avisos", ""), action("echo x")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(!run.early_exit);
    assert_eq!(
        step_statuses(&run),
        [Status::Failed, Status::Success, Status::Skipped]
    );
    assert_eq!(
        sys(&fixture, run.id, 2),
        ["Pulada: o grupo foi encerrado pela ação \"Parar avisos\""]
    );
    assert_eq!(
        sys(&fixture, run.id, 1),
        ["Grupo Em caso de falha encerrado: as próximas ações deste grupo foram puladas"]
    );
    assert!(output(&fixture, run.id, 1).is_empty());
}

#[tokio::test]
async fn encerrar_depois_de_erro_ignorado_roda_on_suppressed() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![
            ignored_failure("A", 3),
            early_exit("Encerrar", ""),
            action("echo x"),
        ];
        input.on_suppressed = vec![action("echo aviso")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Skipped,
            Status::Success
        ]
    );
    assert!(run.steps[0].suppressed);
}

#[tokio::test(flavor = "multi_thread")]
async fn encerrar_antes_da_aprovacao_nao_espera() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![early_exit("Encerrar", ""), approval("Publicar?")];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(step_statuses(&run), [Status::Success, Status::Skipped]);
}

#[tokio::test(flavor = "multi_thread")]
async fn encerrar_em_aguardando_aprovacao_so_encerra_o_grupo() {
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![approval("Publicar?")];
        input.on_waiting = vec![early_exit("Parar", ""), action("echo x")];
    });
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Operador", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success);
    assert!(!run.early_exit);
    assert_eq!(
        step_statuses(&run),
        [Status::Success, Status::Success, Status::Skipped]
    );
    assert!(
        fixture
            .db
            .get_run_values(run.id)
            .unwrap()
            .iter()
            .all(|value| value.key != "DEPLOYER_EXIT_STEP" || value.value.is_empty())
    );
}

// ---------------------------------------------------------------- tempo limite da execucao

/// Acao que leva cerca de `secs` segundos e termina com sucesso.
fn slow_action(secs: u32) -> Action {
    action(&if cfg!(windows) {
        format!("ping -n {} 127.0.0.1 >nul", secs + 1)
    } else {
        format!("sleep {secs}")
    })
}

/// Linha "sys" do passo interrompido pelo tempo limite da execucao.
fn interrupted_by_timeout(secs: u64) -> String {
    format!("Tempo limite da execução ({secs}s) esgotado: a ação foi interrompida")
}

impl Fixture {
    /// Espera o run terminar em ate 15 s (o tempo limite precisa interromper a acao longa de 30 s).
    async fn finish_soon(&self, id: Id) -> Run {
        self.wait_for(id, Duration::from_secs(15), |run| run.status.is_final())
            .await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tempo_limite_interrompe_e_roda_on_failure() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![long_action(), action("echo depois")];
        input.on_success = vec![action("echo ok")];
        input.on_failure = vec![print_env(
            &[
                "DEPLOYER_FAILED_STEP",
                "DEPLOYER_TIMED_OUT",
                "DEPLOYER_STATUS",
            ],
            "exit 0",
        )];
    });
    assert_eq!(fixture.pipeline.timeout_secs, Some(2));
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Skipped,
            Status::Success,
            Status::Skipped
        ]
    );
    assert_eq!(run.steps[0].exit_code, None);
    assert!(!run.steps[0].suppressed);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.contains(&interrupted_by_timeout(2)),
        "{messages:?}"
    );
    assert!(messages.iter().all(|m| m != "Cancelado"), "{messages:?}");
    assert_eq!(output(&fixture, run.id, 2), ["Comando", "true", "failed"]);
    let values = fixture.db.get_run_values(run.id).unwrap();
    assert!(
        values.iter().any(|value| value.key == "DEPLOYER_TIMED_OUT"
            && value.value == "true"
            && value.source == "deployer"),
        "{values:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn espera_por_aprovacao_nao_conta_no_tempo_limite() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(3);
        input.actions = vec![approval("Publicar?"), long_action()];
    });
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    // Mais que o limite inteiro esperando a decisao: o run continua esperando.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let waiting = fixture.db.get_run(run.id).unwrap().unwrap();
    assert_eq!(waiting.status, Status::Waiting);
    assert!(!waiting.timed_out);
    let approved_at = std::time::Instant::now();
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let run = fixture.finish_soon(run.id).await;
    // Retomou com o que sobrava (quase os 3 s), sem descontar a espera.
    assert!(
        approved_at.elapsed() >= Duration::from_secs(2),
        "{:?}",
        approved_at.elapsed()
    );
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    assert_eq!(step_statuses(&run), [Status::Success, Status::Failed]);
    let messages = sys(&fixture, run.id, 1);
    assert!(
        messages.contains(&interrupted_by_timeout(3)),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tempo_limite_em_grupo_de_sucesso_falha_sem_on_failure() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![action("echo ok")];
        input.on_failure = vec![action("echo falha")];
        input.on_success = vec![long_action(), action("echo x")];
    });
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Success,
            Status::Skipped,
            Status::Failed,
            Status::Skipped
        ]
    );
    let messages = sys(&fixture, run.id, 2);
    assert!(
        messages.contains(&interrupted_by_timeout(2)),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelar_antes_do_tempo_limite_continua_cancelado() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(3);
        input.actions = vec![long_action()];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(10), |run| {
            run.steps[0].status == Status::Running
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture.finish_soon(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert!(!run.timed_out);
    assert_eq!(step_statuses(&run), [Status::Cancelled]);
    // Depois do prazo, nada muda.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let later = fixture.db.get_run(run.id).unwrap().unwrap();
    assert_eq!(later.status, Status::Cancelled);
    assert!(!later.timed_out);
    assert_eq!(step_statuses(&later), [Status::Cancelled]);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .all(|m| !m.starts_with("Tempo limite da execução")),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sem_tempo_limite_nada_muda() {
    let fixture = Fixture::new(vec![slow_action(2)], vec![]);
    assert_eq!(fixture.pipeline.timeout_secs, None);
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert!(!run.timed_out);
    assert_eq!(step_statuses(&run), [Status::Success]);
}

#[tokio::test(flavor = "multi_thread")]
async fn em_caso_de_falha_nao_tem_limite() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![action("exit 1")];
        input.on_failure = vec![slow_action(3), action("echo fim")];
    });
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(!run.timed_out);
    assert_eq!(
        step_statuses(&run),
        [Status::Failed, Status::Success, Status::Success]
    );
    assert_eq!(output(&fixture, run.id, 2), ["fim"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn tempo_limite_na_espera_entre_tentativas() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![Action {
            retries: 3,
            retry_interval_secs: 30,
            ..action("exit 1")
        }];
    });
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    assert_eq!(run.steps[0].status, Status::Failed);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.contains(&interrupted_by_timeout(2)),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .all(|m| m != "Tentativa 2 de 4" && m != "Tentativa 3 de 4"),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tempo_limite_em_aguardando_aprovacao_guarda_a_acao_interrompida() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![approval("Publicar?")];
        input.on_waiting = vec![Action {
            name: "Avisar".into(),
            ..long_action()
        }];
        input.on_failure = vec![print_env(&["DEPLOYER_FAILED_STEP"], "exit 0")];
    });
    let run = fixture.finish_soon(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    // Passos: aprovacao (0), Em caso de falha (1), Avisar em Aguardando aprovacao (2).
    assert_eq!(
        step_statuses(&run),
        [Status::Failed, Status::Success, Status::Failed]
    );
    let messages = sys(&fixture, run.id, 2);
    assert!(
        messages.contains(&interrupted_by_timeout(2)),
        "{messages:?}"
    );
    assert!(
        messages.iter().all(|m| !m.starts_with("Aviso:")),
        "{messages:?}"
    );
    assert!(
        sys(&fixture, run.id, 0)
            .contains(&"Tempo limite da execução (2s) esgotado antes desta ação começar".into())
    );
    assert_eq!(output(&fixture, run.id, 1), ["Avisar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn tempo_limite_on_failure_roda_sem_limite_e_pode_ser_cancelado() {
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![long_action()];
        // A primeira acao passa do limite do pipeline e termina mesmo assim.
        input.on_failure = vec![slow_action(3), long_action()];
        input.on_cancel = vec![action("echo cancelado")];
    });
    let run = fixture.start().await;
    fixture
        .wait_for(run.id, Duration::from_secs(20), |run| {
            run.steps[2].status == Status::Running
        })
        .await;
    assert!(fixture.runner.cancel(run.id).await.unwrap());
    let run = fixture.finish_soon(run.id).await;
    assert_eq!(run.status, Status::Cancelled);
    assert!(run.timed_out);
    assert_eq!(
        step_statuses(&run),
        [
            Status::Failed,
            Status::Success,
            Status::Cancelled,
            Status::Success
        ]
    );
    assert_eq!(output(&fixture, run.id, 3), ["cancelado"]);
}

// ---------------------------------------------------------------- variaveis persistentes

fn persistent(key: &str, value: &str, secret: bool) -> EnvVar {
    EnvVar {
        key: key.into(),
        value: value.into(),
        secret,
        persistent: true,
        ..Default::default()
    }
}

/// Escreve `key=value` em $DEPLOYER_ENV_FILE (`print` imprime antes o valor atual) e sai com `exit`.
fn write_env(key: &str, value: &str, print: bool, exit: &str) -> Action {
    let mut script = String::new();
    if cfg!(windows) {
        if print {
            script.push_str(&format!("echo %{key}%\n"));
        }
        script.push_str(&format!(">>\"%DEPLOYER_ENV_FILE%\" echo {key}={value}\n"));
    } else {
        if print {
            script.push_str(&format!("echo \"${key}\"\n"));
        }
        script.push_str(&format!("echo {key}={value} >> \"$DEPLOYER_ENV_FILE\"\n"));
    }
    script.push_str(exit);
    action(&script)
}

/// Como `write_env`, mas o valor gravado (`head` + `tail`) nao aparece inteiro no texto do script:
/// a linha "$ comando" do log mostra o script antes de rodar, quando o valor novo ainda nao e segredo.
fn write_env_split(key: &str, head: &str, tail: &str) -> Action {
    action(&if cfg!(windows) {
        // `^` so escapa o caractere seguinte: o cmd grava head + tail.
        format!(">>\"%DEPLOYER_ENV_FILE%\" echo {key}={head}^{tail}\n")
    } else {
        format!("echo {key}={head}''{tail} >> \"$DEPLOYER_ENV_FILE\"\n")
    })
}

/// Variavel salva no pipeline do fixture.
fn pipeline_var(fixture: &Fixture, key: &str) -> EnvVar {
    fixture
        .db
        .get_pipeline(fixture.pipeline.id, false)
        .unwrap()
        .unwrap()
        .env
        .into_iter()
        .find(|var| var.key == key)
        .unwrap()
}

/// Variavel salva no projeto do fixture.
fn project_var(fixture: &Fixture, key: &str) -> EnvVar {
    fixture
        .db
        .get_project(fixture.pipeline.project_id)
        .unwrap()
        .unwrap()
        .env
        .into_iter()
        .find(|var| var.key == key)
        .unwrap()
}

/// Cria o projeto do fixture (id 1) com estas variaveis.
fn create_project(fixture: &Fixture, env: &[EnvVar]) {
    use crate::infra::db::test_support::project_input;

    let project = fixture
        .db
        .create_project_with_env(&project_input("Loja", vec![]), env)
        .unwrap();
    assert_eq!(project.id, fixture.pipeline.project_id);
}

/// Copia do pipeline salvo como entrada de `update_pipeline`, com `edit` aplicado nas variaveis.
fn update_env(fixture: &Fixture, edit: impl FnOnce(&mut Vec<EnvVar>)) {
    let current = fixture
        .db
        .get_pipeline(fixture.pipeline.id, false)
        .unwrap()
        .unwrap();
    let mut input = PipelineInput {
        project_id: current.project_id,
        name: current.name,
        branch: current.branch,
        trigger: current.trigger,
        workdir: current.workdir,
        env: current.env,
        actions: current.actions,
        on_failure: current.on_failure,
        on_success: current.on_success,
        on_recovery: current.on_recovery,
        on_cancel: current.on_cancel,
        on_waiting: current.on_waiting,
        ..Default::default()
    };
    edit(&mut input.env);
    fixture
        .db
        .update_pipeline(fixture.pipeline.id, &input)
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn persistent_var_saved_on_success_and_seen_by_next_run() {
    let fixture = Fixture::new(
        vec![write_env("CONTADOR", "2", true, "")],
        vec![persistent("CONTADOR", "1", false)],
    );
    let mut events = fixture.runner.events.subscribe();
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 0), ["1"]);
    let var = pipeline_var(&fixture, "CONTADOR");
    assert_eq!((var.value.as_str(), var.persist_rev), ("2", 1));
    assert!(var.persisted_at.is_some());
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().any(|m| m
            == "CONTADOR e persistente: o novo valor sera gravado no pipeline se a execucao terminar com sucesso"),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m == "Variavel persistente CONTADOR gravada no pipeline: 1 -> 2"),
        "{messages:?}"
    );
    let changed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::PipelineChanged { pipeline_id } = events.recv().await.unwrap() {
                break pipeline_id;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(changed, fixture.pipeline.id);

    // O run seguinte (com a copia antiga do pipeline) comeca do valor gravado; valor igual nao grava.
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success);
    assert_eq!(output(&fixture, run.id, 0), ["2"]);
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "Variavel persistente CONTADOR sem mudanca: nada gravado"),
        "{messages:?}"
    );
    assert_eq!(pipeline_var(&fixture, "CONTADOR").persist_rev, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_run_reads_value_saved_by_previous_run() {
    let fixture = Fixture::new(
        vec![write_env("VERSAO", "gravado-pelo-primeiro", true, "")],
        vec![persistent("VERSAO", "inicial", false)],
    );
    let first = fixture.start().await;
    let second = fixture.start().await;
    let first = fixture.finish(first.id).await;
    let second = fixture.finish(second.id).await;
    assert_eq!(first.status, Status::Success);
    assert_eq!(second.status, Status::Success);
    assert_eq!(output(&fixture, first.id, 0), ["inicial"]);
    assert_eq!(output(&fixture, second.id, 0), ["gravado-pelo-primeiro"]);
}

#[tokio::test]
async fn persistent_var_not_saved_when_run_fails() {
    let fixture = Fixture::new(
        vec![write_env("CONTADOR", "9", false, "exit 1")],
        vec![persistent("CONTADOR", "1", false)],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Failed);
    let var = pipeline_var(&fixture, "CONTADOR");
    assert_eq!((var.value.as_str(), var.persist_rev), ("1", 0));
    assert!(var.persisted_at.is_none());
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "Execucao sem sucesso: variavel persistente CONTADOR nao foi gravada"),
        "{messages:?}"
    );

    // Falha com "Seguir para a proxima acao": o status final do run decide.
    let fixture = Fixture::new(
        vec![Action {
            continue_on_error: true,
            ..write_env("CONTADOR", "9", false, "exit 1")
        }],
        vec![persistent("CONTADOR", "1", false)],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(pipeline_var(&fixture, "CONTADOR").value, "9");
}

#[tokio::test]
async fn persistent_secret_var_is_saved_without_value_in_logs() {
    let fixture = Fixture::new(
        vec![write_env_split("TOKEN", "token-novo", "-456")],
        vec![persistent("TOKEN", "token-antigo-123", true)],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "Variavel persistente TOKEN gravada no pipeline (valor secreto)"),
        "{messages:?}"
    );
    let logs = fixture.logs(run.id);
    assert!(
        logs.iter()
            .all(|line| !line.text.contains("token-antigo-123")
                && !line.text.contains("token-novo-456")),
        "{logs:?}"
    );
    let var = pipeline_var(&fixture, "TOKEN");
    assert_eq!(var.value, "token-novo-456");
    assert!(var.secret);
}

#[tokio::test]
async fn persistent_project_var_saved_in_project() {
    let fixture = Fixture::new(vec![write_env("VERSAO", "2", true, "")], vec![]);
    create_project(&fixture, &[persistent("VERSAO", "1", false)]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 0), ["1"]);
    let var = project_var(&fixture, "VERSAO");
    assert_eq!((var.value.as_str(), var.persist_rev), ("2", 1));
    assert!(var.persisted_at.is_some());
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().any(|m| m
            == "VERSAO e persistente: o novo valor sera gravado no projeto se a execucao terminar com sucesso"),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m == "Variavel persistente VERSAO gravada no projeto: 1 -> 2"),
        "{messages:?}"
    );
}

#[tokio::test]
async fn persistent_var_shadowed_by_pipeline_is_not_saved() {
    let fixture = Fixture::new(
        vec![write_env("VERSAO", "2", true, "")],
        vec![EnvVar {
            key: "VERSAO".into(),
            value: "do-pipeline".into(),
            ..Default::default()
        }],
    );
    create_project(&fixture, &[persistent("VERSAO", "1", false)]);
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    assert_eq!(output(&fixture, run.id, 0), ["do-pipeline"]);
    let var = project_var(&fixture, "VERSAO");
    assert_eq!((var.value.as_str(), var.persist_rev), ("1", 0));
    assert_eq!(pipeline_var(&fixture, "VERSAO").value, "do-pipeline");
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().all(|m| !m.contains("persistente")),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn project_var_changed_during_run_warns_and_last_write_wins() {
    let fixture = Fixture::new(
        vec![write_env("VERSAO", "2", false, ""), approval("Seguir?")],
        vec![],
    );
    create_project(&fixture, &[persistent("VERSAO", "1", false)]);
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    // Outro pipeline do projeto grava enquanto este run espera.
    fixture
        .db
        .persist_project_var(1, "VERSAO", "5", &crate::infra::now())
        .unwrap();
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let messages = sys(&fixture, run.id, 0);
    let warning = messages.iter().position(|m| {
        m == "Aviso: VERSAO mudou durante a execucao (era 1, agora 5); o valor desta execucao substitui o atual"
    });
    let saved = messages
        .iter()
        .position(|m| m == "Variavel persistente VERSAO gravada no projeto: 5 -> 2");
    assert!(
        matches!((warning, saved), (Some(w), Some(s)) if w < s),
        "{messages:?}"
    );
    let var = project_var(&fixture, "VERSAO");
    assert_eq!((var.value.as_str(), var.persist_rev), ("2", 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn var_unmarked_during_run_is_not_saved() {
    let fixture = Fixture::new(
        vec![write_env("CONTADOR", "2", false, ""), approval("Seguir?")],
        vec![persistent("CONTADOR", "1", false)],
    );
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    update_env(&fixture, |env| env[0].persistent = false);
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "CONTADOR nao e mais persistente no pipeline: valor nao gravado"),
        "{messages:?}"
    );
    let var = pipeline_var(&fixture, "CONTADOR");
    assert_eq!((var.value.as_str(), var.persistent), ("1", false));
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_marked_during_run_hides_values_in_log() {
    let fixture = Fixture::new(
        vec![
            write_env_split("TOKEN", "valor-novo", "-xyz"),
            approval("Seguir?"),
        ],
        vec![persistent("TOKEN", "valor-inicial-abc", false)],
    );
    let run = fixture.start().await;
    fixture.wait_waiting(run.id).await;
    update_env(&fixture, |env| env[0].secret = true);
    assert!(
        fixture
            .runner
            .approve(run.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let run = fixture.finish(run.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages
            .iter()
            .any(|m| m == "Variavel persistente TOKEN gravada no pipeline (valor secreto)"),
        "{messages:?}"
    );
    let logs = fixture.logs(run.id);
    assert!(
        logs.iter().filter(|line| line.stream == "sys").all(|line| {
            !line.text.contains("valor-inicial-abc") && !line.text.contains("valor-novo-xyz")
        }),
        "{logs:?}"
    );
    let var = pipeline_var(&fixture, "TOKEN");
    assert_eq!((var.value.as_str(), var.secret), ("valor-novo-xyz", true));
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_run_sees_secret_flag_changed_while_waiting() {
    let fixture = Fixture::new(
        vec![approval("Seguir?"), echo_var("TOKEN")],
        vec![persistent("TOKEN", "segredo-da-fila-123", false)],
    );
    let first = fixture.start().await;
    let second = fixture.start().await;
    fixture.wait_waiting(first.id).await;
    // O 2o run esta na fila com a copia antiga (nao secreta).
    update_env(&fixture, |env| env[0].secret = true);
    assert!(
        fixture
            .runner
            .approve(first.id, true, "Ana", None)
            .await
            .unwrap()
    );
    assert_eq!(fixture.finish(first.id).await.status, Status::Success);
    fixture.wait_waiting(second.id).await;
    assert!(
        fixture
            .runner
            .approve(second.id, true, "Ana", None)
            .await
            .unwrap()
    );
    let second = fixture.finish(second.id).await;
    assert_eq!(second.status, Status::Success);
    assert_eq!(output(&fixture, second.id, 1), ["***"]);
    assert!(
        fixture
            .logs(second.id)
            .iter()
            .all(|line| !line.text.contains("segredo-da-fila-123"))
    );
}

#[tokio::test]
async fn persist_failure_does_not_change_run_status() {
    let fixture = Fixture::new(
        vec![write_env("CONTADOR", "2", false, "")],
        vec![persistent("CONTADOR", "1", false)],
    );
    fixture
        .db
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_env_update BEFORE UPDATE OF env ON pipelines
             BEGIN SELECT RAISE(ABORT, 'erro de teste'); END;",
        )
        .unwrap();
    let run = fixture.finish(fixture.start().await.id).await;
    assert_eq!(run.status, Status::Success, "{:?}", fixture.logs(run.id));
    let messages = sys(&fixture, run.id, 0);
    assert!(
        messages.iter().any(
            |m| m.starts_with("Falha ao gravar a variavel persistente CONTADOR: ")
                && m.contains("erro de teste")
        ),
        "{messages:?}"
    );
    assert_eq!(pipeline_var(&fixture, "CONTADOR").value, "1");
}

/// Requisicao recebida pelo servidor de teste do Telegram: caminho, content-type e corpo bruto.
type RawRequests = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

/// Responde 200 em sendMessage e `document_status` em sendDocument; guarda o corpo bruto
/// (o multipart do sendDocument nao e JSON).
async fn telegram_server(
    document_status: axum::http::StatusCode,
) -> (String, RawRequests, tokio::task::JoinHandle<()>) {
    use axum::{extract::OriginalUri, http::HeaderMap, routing::post};

    let requests = RawRequests::default();
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(post(
        move |OriginalUri(uri): OriginalUri, headers: HeaderMap, body: axum::body::Bytes| {
            let received = received.clone();
            async move {
                let content_type = headers
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let path = uri.path().to_owned();
                let status = if path.ends_with("/sendDocument") {
                    document_status
                } else {
                    axum::http::StatusCode::OK
                };
                received
                    .lock()
                    .unwrap()
                    .push((path, content_type, body.to_vec()));
                (status, "resposta do servidor")
            }
        },
    ));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, requests, server)
}

const TELEGRAM_TOKEN: &str = "123:token-do-bot";

fn telegram_action(base: &str, script: &str, params: &[(&str, &str)]) -> Action {
    Action {
        name: "Avisar".into(),
        kind: ActionKind::Telegram,
        url: Some(base.into()),
        token: Some(TELEGRAM_TOKEN.into()),
        chat_id: Some("-42".into()),
        script: script.into(),
        params: params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        ..Action::default()
    }
}

fn secret_var(key: &str, value: &str) -> EnvVar {
    EnvVar {
        key: key.into(),
        value: value.into(),
        secret: true,
        ..Default::default()
    }
}

fn step_text(fixture: &Fixture, run: &Run, step: usize) -> String {
    fixture
        .db
        .get_logs(run.id, step, 0)
        .unwrap()
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn telegram_html_with_failed_step_log() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let secret = "valor-secreto-xyz";
    let failing = if cfg!(windows) {
        "Write-Output \"$env:SEGREDO\"\nWrite-Output \"$([char]27)[31mcor$([char]27)[0m\"\nWrite-Output fim-da-falha\nexit 1"
    } else {
        "echo \"$SEGREDO\"\nprintf '\\033[31mcor\\033[0m\\n'\necho fim-da-falha\nexit 1"
    };
    let fixture = Fixture::with_input(|input| {
        input.name = "Loja <prod>".into();
        input.env = vec![secret_var("SEGREDO", secret)];
        input.actions = vec![
            action("echo inicio"),
            Action {
                script: failing.into(),
                shell: None,
                ..action("")
            },
        ];
        input.on_failure = vec![telegram_action(
            &base,
            "",
            &[("parse_mode", "html"), ("attach_log", "failed_step")],
        )];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[2].status, Status::Success);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let (path, _, body) = &requests[0];
    assert_eq!(path, &format!("/bot{TELEGRAM_TOKEN}/sendMessage"));
    let message: serde_json::Value = serde_json::from_slice(body).unwrap();
    assert_eq!(message["parse_mode"], "HTML");
    let text = message["text"].as_str().unwrap();
    assert!(text.starts_with("<b>❌ Loja &lt;prod&gt; #1 falhou</b>\n"));
    let (path, content_type, body) = &requests[1];
    assert_eq!(path, &format!("/bot{TELEGRAM_TOKEN}/sendDocument"));
    assert!(content_type.starts_with("multipart/form-data"));
    let body = String::from_utf8_lossy(body);
    assert!(body.contains("name=\"document\""));
    assert!(body.contains("filename=\"execucao-1-passo-2.txt\""));
    assert!(body.contains("== Passo 2:"));
    assert!(body.contains("fim-da-falha"));
    assert!(body.contains("***"));
    assert!(!body.contains("inicio"));
    assert!(!body.contains(secret));
    assert!(!body.contains('\x1b'));
    assert!(step_text(&fixture, &run, 2).contains("Log enviado (HTTP 200)"));
}

#[tokio::test]
async fn telegram_run_log_includes_all_previous_steps() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_hooks(
        vec![action("echo um"), action("echo dois")],
        vec![],
        vec![],
        vec![telegram_action(&base, "ok", &[("attach_log", "run")])],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Success);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body = String::from_utf8_lossy(&requests[1].2);
    assert!(body.contains("filename=\"execucao-1.txt\""));
    assert!(body.contains("== Passo 1:"));
    assert!(body.contains("== Passo 2:"));
    assert!(!body.contains("== Passo 3:"));
}

#[tokio::test]
async fn telegram_without_failed_step_skips_document() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_hooks(
        vec![action("echo ok")],
        vec![],
        vec![],
        vec![telegram_action(
            &base,
            "ok",
            &[("attach_log", "failed_step")],
        )],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.steps[1].status, Status::Success);
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(
        step_text(&fixture, &run, 1)
            .contains("Nenhum passo falhou nesta execucao: log nao anexado")
    );
}

#[tokio::test]
async fn telegram_document_error_fails_step() {
    let (base, _requests, server) = telegram_server(axum::http::StatusCode::BAD_REQUEST).await;
    let fixture = Fixture::with_hooks(
        vec![action("exit 3")],
        vec![],
        vec![telegram_action(
            &base,
            "falhou",
            &[("attach_log", "failed_step")],
        )],
        vec![],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.steps[1].status, Status::Failed);
    for step in &run.steps {
        let text = step_text(&fixture, &run, step.index);
        assert!(!text.contains(TELEGRAM_TOKEN));
    }
    let text = step_text(&fixture, &run, 1);
    assert!(text.contains("Mensagem enviada, mas o envio do log falhou"));
    assert!(text.contains("HTTP 400:"));
}

#[tokio::test]
async fn telegram_markdown_v2_masks_escaped_secret() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_hooks(
        vec![],
        vec![secret_var("TOKEN_X", "token.a_b-c")],
        vec![],
        vec![telegram_action(
            &base,
            "Valor: ${TOKEN_X}",
            &[("parse_mode", "markdown_v2")],
        )],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    // A mensagem enviada leva o valor escapado; so o log nao pode mostrar nenhuma versao.
    let message: serde_json::Value =
        serde_json::from_slice(&requests.lock().unwrap()[0].2).unwrap();
    assert_eq!(message["text"], "Valor: token\\.a\\_b\\-c");
    let text = step_text(&fixture, &run, 0);
    assert!(!text.contains("token\\.a\\_b\\-c"));
    assert!(!text.contains("token.a_b-c"));
    assert!(text.contains("***"));
}

#[tokio::test]
async fn telegram_formatted_message_too_long_fails_without_sending() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_hooks(
        vec![],
        vec![EnvVar {
            key: "GRANDE".into(),
            value: "a".repeat(5000),
            secret: false,
            ..Default::default()
        }],
        vec![],
        vec![telegram_action(
            &base,
            "${GRANDE}",
            &[("parse_mode", "html")],
        )],
    );
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.steps[0].status, Status::Failed);
    assert!(requests.lock().unwrap().is_empty());
    assert!(step_text(&fixture, &run, 0).contains("A mensagem passou de 4096 caracteres"));
}

#[tokio::test]
async fn telegram_run_log_in_on_suppressed() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_input(|input| {
        input.actions = vec![ignored_failure("A", 3)];
        input.on_suppressed = vec![telegram_action(&base, "ok", &[("attach_log", "run")])];
    });
    let run = fixture.finish(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Success);
    assert!(run.steps[0].suppressed);
    assert_eq!(run.steps[1].status, Status::Success);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body = String::from_utf8_lossy(&requests[1].2);
    assert!(body.contains("filename=\"execucao-1.txt\""));
    assert!(
        body.contains("== Passo 1: A (Ao executar) - falhou (erro ignorado) =="),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn telegram_failed_step_after_run_timeout() {
    let (base, requests, server) = telegram_server(axum::http::StatusCode::OK).await;
    let fixture = Fixture::with_input(|input| {
        input.timeout_secs = Some(2);
        input.actions = vec![long_action()];
        input.on_failure = vec![telegram_action(
            &base,
            "falhou",
            &[("attach_log", "failed_step")],
        )];
    });
    let run = fixture.finish_soon(fixture.start().await.id).await;
    server.abort();
    assert_eq!(run.status, Status::Failed);
    assert!(run.timed_out);
    assert_eq!(run.steps[1].status, Status::Success);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body = String::from_utf8_lossy(&requests[1].2);
    assert!(
        body.contains("filename=\"execucao-1-passo-1.txt\""),
        "{body}"
    );
    assert!(
        body.contains("Tempo limite da execução (2s) esgotado"),
        "{body}"
    );
}
