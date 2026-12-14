//! Tempo limite da execucao (Pipeline.timeout_secs): um relogio por run que pausa durante a espera
//! por aprovacao e, ao estourar, interrompe o run pelo mesmo sinal do cancelamento.
//!
//! O saldo fica no proprio `ActiveRun` e so muda com o lock de `state`; o vigia so e acordado para
//! reler. Nao usamos um canal que guarda so o ultimo valor (ex.: `watch<bool>`): ele juntaria
//! "pausou" e "retomou" e o vigia descontaria tambem o tempo esperando a aprovacao.
//!
//! Contam o grupo principal (com Aguardando aprovacao) e os grupos de sucesso. O relogio para antes de
//! Em caso de falha (`Runner::stop_clock`) e quando o resultado e decidido (`begin_finalization`), entao
//! Em caso de falha e Ao cancelar nunca sao limitados.

use super::{ActiveRun, Runner};
use crate::infra::Id;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// Saldo do relogio. So muda com o lock de `state` pego.
pub(super) struct RunClock {
    /// Quanto sobra, contado a partir de `running_since`.
    left: Duration,
    /// Desde quando esta contando; None = pausado (esperando decisao de aprovacao).
    running_since: Option<Instant>,
    /// Acorda o vigia quando o relogio pausa, retoma ou para.
    wake: Arc<Notify>,
}

impl RunClock {
    /// Relogio ja contando a partir de `now`.
    pub(super) fn new(limit: Duration, now: Instant, wake: Arc<Notify>) -> RunClock {
        RunClock {
            left: limit,
            running_since: Some(now),
            wake,
        }
    }

    /// Instante do estouro (`running_since + left`); None se pausado (ou se o prazo nem cabe no
    /// relogio, o que so acontece com um valor fora do limite da API gravado direto no banco).
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.running_since
            .and_then(|since| since.checked_add(self.left))
    }

    /// Desconta o tempo que passou contando (saturando em zero), pausa e acorda o vigia.
    pub(super) fn pause(&mut self, now: Instant) {
        if let Some(since) = self.running_since.take() {
            self.left = self
                .left
                .saturating_sub(now.saturating_duration_since(since));
        }
        self.wake.notify_one();
    }

    /// Volta a contar a partir de `now` (se estava pausado) e acorda o vigia.
    pub(super) fn resume(&mut self, now: Instant) {
        if self.running_since.is_none() {
            self.running_since = Some(now);
        }
        self.wake.notify_one();
    }

    /// Contando e `now` ja chegou ao prazo. Pausado nunca esta estourado.
    pub(super) fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|at| now >= at)
    }
}

/// Liga o relogio do run (chamar com o lock de `state` pego, ao virar Running) e solta o vigia.
pub(super) fn start_clock(runner: &Runner, active: &mut ActiveRun, run_id: Id, secs: u64) {
    let wake = Arc::new(Notify::new());
    active.clock = Some(RunClock::new(
        Duration::from_secs(secs),
        Instant::now(),
        wake.clone(),
    ));
    tokio::spawn(watchdog(runner.clone(), run_id, wake));
}

/// Tira o relogio do run (se houver) e acorda o vigia, que entao termina.
pub(super) fn drop_clock(active: &mut ActiveRun) {
    if let Some(clock) = active.clock.take() {
        clock.wake.notify_one();
    }
}

/// Pausa (true) ou retoma (false) o relogio; chamar com o lock de `state` pego.
pub(super) fn pause_clock(active: &mut ActiveRun, paused: bool) {
    if let Some(clock) = active.clock.as_mut() {
        let now = Instant::now();
        if paused {
            clock.pause(now);
        } else {
            clock.resume(now);
        }
    }
}

/// Vigia: le o prazo com o lock, dorme ate ele (ou ate ser acordado) e chama `Runner::time_out`, que
/// confere de novo com o lock. Termina quando o run ou o relogio somem. `Notify::notify_one` guarda a
/// permissao quando o vigia ainda nao esta esperando, entao nenhuma mudanca se perde.
async fn watchdog(runner: Runner, run_id: Id, wake: Arc<Notify>) {
    loop {
        let deadline = {
            let state = runner.state.lock().unwrap();
            match state
                .runs
                .get(&run_id)
                .and_then(|active| active.clock.as_ref())
            {
                None => return,
                Some(clock) => clock.deadline(),
            }
        };
        match deadline {
            // Pausado: espera retomar ou parar.
            None => wake.notified().await,
            Some(at) => tokio::select! {
                _ = tokio::time::sleep_until(at) => runner.time_out(run_id),
                _ = wake.notified() => {}
            },
        }
    }
}

impl Runner {
    /// Estouro: com o lock, so marca se o relogio existe, esta contando e ja passou do prazo (o vigia
    /// pode acordar no mesmo instante em que a aprovacao pausou: ai nao faz nada e o vigia volta ao
    /// laco). Ignora se o resultado ja foi decidido ou se o run ja foi cancelado (o cancelamento
    /// pedido antes do estouro vence).
    pub(super) fn time_out(&self, run_id: Id) {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.runs.get_mut(&run_id) else {
            return;
        };
        if !active
            .clock
            .as_ref()
            .is_some_and(|clock| clock.expired(Instant::now()))
        {
            return;
        }
        drop_clock(active);
        if active.final_status.is_some() || active.cancelled || active.timed_out {
            return;
        }
        active.timed_out = true;
        active.cancelled = true;
        active.cancel_signal.notify_one();
        tracing::warn!(run_id, "tempo limite da execucao esgotado");
    }

    /// Para o relogio antes de Em caso de falha (o grupo nao e limitado) e devolve o sinal de
    /// cancelamento que o grupo deve usar. Se o relogio ja tinha estourado, tira as marcas
    /// (`timed_out`, `cancelled`) e troca o sinal por um novo (o antigo ja foi notificado).
    ///
    /// Um cancelamento pedido entre o estouro e esta chamada se perde: a API respondeu 200, mas Em
    /// caso de falha roda assim mesmo (o pedido caiu no sinal antigo, que e descartado aqui). Aceito:
    /// a janela e curta e quem cancela pode cancelar de novo durante Em caso de falha.
    pub(super) fn stop_clock(&self, run_id: Id) -> Arc<Notify> {
        let mut state = self.state.lock().unwrap();
        let active = state
            .runs
            .get_mut(&run_id)
            .expect("run ativo durante a execucao");
        drop_clock(active);
        if active.timed_out {
            active.timed_out = false;
            active.cancelled = false;
            active.cancel_signal = Arc::new(Notify::new());
        }
        active.cancel_signal.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(limit: u64, at: Instant) -> RunClock {
        RunClock::new(Duration::from_secs(limit), at, Arc::new(Notify::new()))
    }

    #[test]
    fn relogio_desconta_so_o_tempo_contando() {
        let s = Duration::from_secs;
        let t0 = Instant::now();
        let mut clock = clock(10, t0);
        assert_eq!(clock.deadline(), Some(t0 + s(10)));
        assert!(!clock.expired(t0 + s(9)));

        clock.pause(t0 + s(3));
        assert_eq!(clock.deadline(), None);
        // Pausado nunca esta estourado, por mais que o tempo passe.
        assert!(!clock.expired(t0 + s(50)));
        assert!(!clock.expired(t0 + s(1000)));

        // Retoma com os 7 s que sobravam.
        clock.resume(t0 + s(100));
        assert_eq!(clock.deadline(), Some(t0 + s(107)));

        // Pausar e retomar no mesmo instante nao muda o saldo.
        clock.pause(t0 + s(104));
        clock.resume(t0 + s(104));
        assert_eq!(clock.deadline(), Some(t0 + s(107)));

        // Retomar quem ja esta contando nao reinicia a contagem.
        clock.resume(t0 + s(105));
        assert_eq!(clock.deadline(), Some(t0 + s(107)));

        assert!(!clock.expired(t0 + s(106)));
        assert!(clock.expired(t0 + s(107)));
        assert!(clock.expired(t0 + s(200)));

        // Pausar depois do prazo zera o saldo (sem estourar enquanto pausado).
        clock.pause(t0 + s(300));
        assert!(!clock.expired(t0 + s(400)));
        clock.resume(t0 + s(500));
        assert_eq!(clock.deadline(), Some(t0 + s(500)));
        assert!(clock.expired(t0 + s(500)));
    }

    #[test]
    fn pausar_duas_vezes_nao_desconta_de_novo() {
        let s = Duration::from_secs;
        let t0 = Instant::now();
        let mut clock = clock(10, t0);
        clock.pause(t0 + s(4));
        clock.pause(t0 + s(8));
        clock.resume(t0 + s(20));
        assert_eq!(clock.deadline(), Some(t0 + s(26)));
    }
}
