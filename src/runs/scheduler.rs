//! Dispara pipelines agendados no horario local.

use super::runner::{Runner, TriggerInfo};
use crate::infra::db::Db;
use crate::pipelines::schedule::next_after;
use chrono::{DateTime, Local, TimeDelta};
use std::time::Duration;

pub async fn tick(db: &Db, runner: &Runner, last: DateTime<Local>, now: DateTime<Local>) -> usize {
    let pipelines = match db.list_pipelines(false) {
        Ok(pipelines) => pipelines,
        Err(error) => {
            tracing::warn!(%error, "falha ao listar pipelines para agendamento");
            return 0;
        }
    };
    let gap = now - last;
    let mut triggered = 0;
    for pipeline in pipelines
        .into_iter()
        .filter(|pipeline| !pipeline.disabled && pipeline.paused_at.is_none())
    {
        let Some(expr) = pipeline
            .schedule
            .as_deref()
            .filter(|expr| !expr.trim().is_empty())
        else {
            continue;
        };
        let pipeline_id = pipeline.id;
        if pipeline.has_branch_pattern() {
            tracing::warn!(pipeline_id, "agendamento ignorado: branch com padrao");
            continue;
        }
        // Branch fixo gravado antes da validacao atual (ex.: com `;` ou `$`) nao vira DEPLOYER_BRANCH.
        if !pipeline.branch.is_empty()
            && let Err(error) = crate::pipelines::branch::validate_name(&pipeline.branch)
        {
            tracing::warn!(pipeline_id, %error, "agendamento ignorado: branch invalido");
            continue;
        }
        if gap > TimeDelta::minutes(5) {
            tracing::warn!(
                pipeline_id,
                seconds = gap.num_seconds(),
                "agendamento perdido"
            );
            continue;
        }
        if next_after(expr, last).is_none_or(|next| next > now) {
            continue;
        }
        let info = TriggerInfo {
            trigger: "schedule".into(),
            triggered_by: Some("Agendamento".into()),
            ..Default::default()
        };
        // Confere a fila e entra nela sob o mesmo lock do executor (sem corrida com um push).
        match runner.start_unless_queued(pipeline, info).await {
            Ok(Some(_)) => triggered += 1,
            Ok(None) => {}
            Err(error) => tracing::warn!(pipeline_id, %error, "falha ao disparar agendamento"),
        }
    }
    triggered
}

/// Recuo do relogio acima deste valor e tratado como acerto de hora (relogio adiantado corrigido),
/// nao como oscilacao do NTP: a contagem recomeca do instante atual.
const MAX_CLOCK_SETBACK: TimeDelta = TimeDelta::hours(1);

/// Proximo `last` do agendador. O relogio pode voltar (NTP): com `last = now`, os horarios entre o
/// instante novo e o antigo disparariam de novo. Fica o maior instante ja visto, salvo num recuo grande
/// (relogio que estava adiantado), que de outro modo deixaria o agendador parado ate alcancar o antigo.
fn next_last(last: DateTime<Local>, now: DateTime<Local>) -> DateTime<Local> {
    if now >= last {
        return now;
    }
    if last - now > MAX_CLOCK_SETBACK {
        tracing::warn!(
            seconds = (last - now).num_seconds(),
            "relogio voltou mais de uma hora: agendamento recomeca do horario atual"
        );
        return now;
    }
    last
}

pub fn spawn(db: Db, runner: Runner) {
    {
        let db = db.clone();
        tokio::spawn(async move {
            // Retencao dos logs: no boot e uma vez por dia.
            loop {
                prune_logs(&db).await;
                tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
            }
        });
    }
    tokio::spawn(async move {
        let mut last = Local::now();
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let now = Local::now();
            tick(&db, &runner, last, now).await;
            last = next_last(last, now);
        }
    });
}

/// Apaga as linhas de log que passaram da retencao (ver `Db::prune_logs_step`), um lote por vez,
/// soltando o lock do banco entre os lotes para nao segurar as execucoes em andamento.
pub async fn prune_logs(db: &Db) -> usize {
    let cutoff = (Local::now() - TimeDelta::days(crate::runs::store::LOG_RETENTION_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let mut runs = 0;
    loop {
        match db.prune_logs_step(
            &cutoff,
            crate::runs::store::LOG_KEEP_RUNS,
            crate::runs::store::LOG_PRUNE_CHUNK,
        ) {
            Ok(Some(true)) => runs += 1,
            Ok(Some(false)) => {}
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "falha na retencao dos logs");
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if runs > 0 {
        tracing::info!(runs, "retencao: logs antigos removidos");
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::db::test_support::{pipeline_input, test_db};
    use crate::infra::events::Events;
    use crate::pipelines::{Action, PipelineInput};
    use crate::runs::Status;
    use chrono::TimeZone;

    fn hora(hour: u32, minute: u32, second: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 2, 10, hour, minute, second)
            .single()
            .unwrap()
    }

    fn fixture() -> (Db, Runner, PipelineInput) {
        let db = test_db();
        let runner = Runner::new(db.clone(), Events::new());
        let mut input = pipeline_input("Agendado");
        input.schedule = Some("0 3 * * *".into());
        input.actions.clear();
        (db, runner, input)
    }

    #[tokio::test]
    async fn dispara_no_horario() {
        let (db, runner, input) = fixture();
        let pipeline = db.create_pipeline(&input).unwrap();

        assert_eq!(tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await, 1);
        let runs = db.list_runs(Some(pipeline.id), 10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].trigger, "schedule");
        assert_eq!(runs[0].triggered_by.as_deref(), Some("Agendamento"));
    }

    #[tokio::test]
    async fn ignora_pipeline_com_branch_padrao() {
        let (db, runner, input) = fixture();
        let pipeline = db.create_pipeline(&input).unwrap();
        db.lock()
            .unwrap()
            .execute(
                "UPDATE pipelines SET branch = 'release/*' WHERE id = ?1",
                [pipeline.id],
            )
            .unwrap();
        assert_eq!(tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await, 0);
        assert!(db.list_runs(Some(pipeline.id), 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn ignora_intervalo_maior_que_cinco_minutos() {
        let (db, runner, input) = fixture();
        db.create_pipeline(&input).unwrap();

        assert_eq!(tick(&db, &runner, hora(2, 50, 0), hora(3, 0, 10)).await, 0);
        assert!(db.list_runs(None, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn ignora_pipeline_pausado() {
        let (db, runner, input) = fixture();
        let pipeline = db.create_pipeline(&input).unwrap();
        db.lock()
            .unwrap()
            .execute(
                "UPDATE pipelines SET paused_at = '2026-01-01T00:00:00-03:00' WHERE id = ?1",
                [pipeline.id],
            )
            .unwrap();

        assert_eq!(tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await, 0);
        assert!(db.list_runs(Some(pipeline.id), 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn ignora_pipeline_desabilitado() {
        let (db, runner, mut input) = fixture();
        input.disabled = Some(true);
        db.create_pipeline(&input).unwrap();

        assert_eq!(tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await, 0);
        assert!(db.list_runs(None, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn ignora_pipeline_sem_agendamento() {
        let (db, runner, mut input) = fixture();
        input.schedule = None;
        db.create_pipeline(&input).unwrap();

        assert_eq!(tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await, 0);
        assert!(db.list_runs(None, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn ticks_consecutivos_disparam_uma_vez() {
        let (db, runner, input) = fixture();
        db.create_pipeline(&input).unwrap();
        let primeiro_tick = hora(3, 0, 10);

        assert_eq!(tick(&db, &runner, hora(2, 59, 30), primeiro_tick).await, 1);
        let first = db.list_runs(None, 10).unwrap().pop().unwrap();
        runner.cancel(first.id).await.unwrap();
        assert_eq!(tick(&db, &runner, primeiro_tick, hora(3, 0, 30)).await, 0);
        assert_eq!(db.list_runs(None, 10).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn relogio_que_volta_nao_dispara_de_novo() {
        let (db, runner, input) = fixture();
        db.create_pipeline(&input).unwrap();
        // Dispara as 03:00:10; o NTP volta o relogio para 02:59:50 e depois ele segue.
        let mut last = hora(2, 59, 30);
        let mut triggered = 0;
        for now in [
            hora(3, 0, 10),
            hora(2, 59, 50),
            hora(3, 0, 5),
            hora(3, 0, 30),
        ] {
            triggered += tick(&db, &runner, last, now).await;
            last = next_last(last, now);
            // Fila vazia a cada volta: so o `last` pode impedir o segundo disparo.
            for run in db.list_runs(None, 10).unwrap() {
                runner.cancel(run.id).await.unwrap();
            }
        }
        assert_eq!(triggered, 1);
        assert_eq!(last, hora(3, 0, 30));
        assert_eq!(db.list_runs(None, 10).unwrap().len(), 1);
    }

    #[test]
    fn recuo_grande_do_relogio_recomeca_do_horario_atual() {
        assert_eq!(next_last(hora(3, 0, 10), hora(2, 59, 50)), hora(3, 0, 10));
        assert_eq!(next_last(hora(3, 0, 10), hora(3, 0, 30)), hora(3, 0, 30));
        assert_eq!(next_last(hora(5, 0, 0), hora(3, 0, 0)), hora(3, 0, 0));
    }

    #[tokio::test]
    async fn ignora_pipeline_com_run_na_fila() {
        let (db, runner, mut input) = fixture();
        let dir = tempfile::tempdir().unwrap();
        input.workdir = dir.path().to_str().unwrap().into();
        let (shell, script) = if cfg!(windows) {
            ("cmd", "ping -n 30 127.0.0.1 >nul")
        } else {
            ("sh", "sleep 30")
        };
        input.actions.push(Action {
            name: "Aguardar".into(),
            shell: Some(shell.into()),
            script: script.into(),
            ..Default::default()
        });
        let pipeline = db.create_pipeline(&input).unwrap();
        let manual = || TriggerInfo {
            trigger: "manual".into(),
            ..Default::default()
        };
        let first = runner.start(pipeline.clone(), manual()).await.unwrap();
        let queued = runner.start(pipeline.clone(), manual()).await.unwrap();
        let first_started = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = db.get_run(first.id).unwrap().unwrap().status;
                if status == Status::Running || status.is_final() {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let had_queued = runner.has_queued(pipeline.id);
        let triggered = tick(&db, &runner, hora(2, 59, 30), hora(3, 0, 10)).await;
        let runs = db.list_runs(Some(pipeline.id), 10).unwrap();

        for run in &runs {
            runner.cancel(run.id).await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while !db.get_run(first.id).unwrap().unwrap().status.is_final() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        assert_eq!(first_started.unwrap(), Status::Running);
        assert!(had_queued);
        assert_eq!(triggered, 0);
        assert_eq!(runs.len(), 2);
        assert!(
            runs.iter()
                .any(|run| run.id == queued.id && run.status == Status::Queued)
        );
    }
}
