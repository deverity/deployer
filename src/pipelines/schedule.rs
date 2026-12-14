//! Agendamento de pipelines: cron de 5 campos (minuto hora dia mes dia-da-semana), na hora local do
//! servidor. Sem segundos, sem ano e sem apelidos (@daily etc.), para a tela e a API falarem a mesma
//! lingua. Usado pela validacao da API (`validate`), pela API (`next_after` -> `Pipeline.next_run_at`)
//! e pelo agendador (src/runs/scheduler.rs).

use chrono::{DateTime, Local};
use croner::Cron;
use croner::parser::{CronParser, Seconds};

const INVALID: &str =
    "Agendamento inválido: use 5 campos (minuto hora dia mês dia-da-semana), ex.: 0 3 * * *";

/// Cinco campos, mas algum valor nao vale (ex.: hora 25).
const OUT_OF_RANGE: &str = "Agendamento inválido: confira os valores (minuto 0-59, hora 0-23, dia 1-31, mês 1-12, dia da semana 0-6)";

/// Confere a expressao. Err = mensagem em portugues para o usuario.
pub fn parse(expr: &str) -> Result<Cron, String> {
    let expr = expr.trim();
    if expr.split_whitespace().count() != 5 {
        return Err(INVALID.into());
    }
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .build()
        .parse(expr)
        .map_err(|_| OUT_OF_RANGE.into())
}

/// Valida para gravar ("" = sem agendamento).
pub fn validate(expr: &str) -> Result<(), String> {
    if expr.trim().is_empty() {
        return Ok(());
    }
    parse(expr).map(|_| ())
}

/// Proxima ocorrencia estritamente depois de `after` (None se a expressao for invalida ou nao houver).
pub fn next_after(expr: &str, after: DateTime<Local>) -> Option<DateTime<Local>> {
    next_occurrence(&parse(expr).ok()?, after)
}

pub(crate) fn next_occurrence(cron: &Cron, after: DateTime<Local>) -> Option<DateTime<Local>> {
    cron.find_next_occurrence(&after, false).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn aceita_cinco_campos_e_recusa_o_resto() {
        assert!(validate("").is_ok());
        assert!(validate("0 3 * * *").is_ok());
        assert!(validate("*/15 8-18 * * 1-5").is_ok());
        assert!(validate("0 0 3 * * *").is_err(), "segundos");
        assert!(validate("@daily").is_err(), "apelido");
        assert!(validate("0 25 * * *").is_err(), "hora fora do intervalo");
        assert!(validate("isso nao e cron").is_err());
    }

    #[test]
    fn proxima_ocorrencia_e_estritamente_depois() {
        let base = Local.with_ymd_and_hms(2026, 12, 8, 3, 0, 0).unwrap();
        let next = next_after("0 3 * * *", base).unwrap();
        assert_eq!(next, Local.with_ymd_and_hms(2026, 12, 9, 3, 0, 0).unwrap());
        let next = next_after("*/15 * * * *", base).unwrap();
        assert_eq!(next, Local.with_ymd_and_hms(2026, 12, 8, 3, 15, 0).unwrap());
        assert!(next_after("ruim", base).is_none());
    }
}
