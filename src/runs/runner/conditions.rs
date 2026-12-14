//! Condicoes das acoes, combinadas com E ou OU conforme o modo.

use super::notify::expand;
use crate::pipelines::{
    ACTION_RESULTS, Action, Condition, ConditionKind, ConditionMode, StepGroup, parse_hour,
    parse_weekdays,
};
use crate::runs::{Changeset, RunStep, Status};
use chrono::{Datelike, NaiveDateTime, Timelike};
use globset::{GlobBuilder, GlobSetBuilder};
use std::collections::HashMap;

/// Dados consultados pelas condicoes de um passo.
pub(super) struct Facts<'a> {
    pub(super) env: &'a HashMap<String, String>,
    pub(super) changes: Option<&'a Changeset>,
    pub(super) now: NaiveDateTime,
    pub(super) step: usize,
    pub(super) actions: &'a [(StepGroup, &'a Action)],
    pub(super) run_steps: Option<&'a [RunStep]>,
}

/// None = a acao roda. Some(motivo) = texto para o log do passo.
pub(super) fn unmet(
    conditions: &[Condition],
    mode: ConditionMode,
    facts: &Facts<'_>,
) -> Option<String> {
    if conditions.is_empty() {
        return None;
    }
    if mode == ConditionMode::All {
        return conditions
            .iter()
            .find_map(|condition| check(condition, facts).err())
            .map(|reason| format!("Condição não atendida: {reason}"));
    }
    let mut reasons = Vec::new();
    for condition in conditions {
        match check(condition, facts) {
            Ok(()) => return None,
            Err(reason) => reasons.push(reason),
        }
    }
    Some(format!("Nenhuma condição atendida: {}", reasons.join("; ")))
}

/// true se alguma condicao precisa do changeset (para so ler do banco quando precisa).
pub(super) fn needs_changes(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .any(|condition| condition.kind == ConditionKind::ChangedFiles)
}

pub(super) fn needs_steps(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .any(|condition| condition.kind == ConditionKind::ActionStatus)
}

fn check(condition: &Condition, facts: &Facts<'_>) -> Result<(), String> {
    let env = facts.env;
    let var = |name: &str| env.get(name).map(String::as_str).unwrap_or("");
    match condition.kind {
        ConditionKind::ChangedFiles if condition.key.trim().is_empty() => {
            Err("padroes de arquivos vazios".into())
        }
        ConditionKind::ChangedFiles => changed_files(&condition.key, facts.changes),
        ConditionKind::Weekday => weekday(&condition.value, facts.now),
        ConditionKind::HourRange => hour_range(&condition.key, &condition.value, facts.now),
        ConditionKind::ActionStatus => action_status(&condition.key, &condition.value, facts),
        ConditionKind::VarIs | ConditionKind::VarIsNot | ConditionKind::VarContains => {
            let name = condition.key.trim();
            if name.is_empty() {
                return Err("nome da variavel vazio".into());
            }
            let actual = var(name);
            let expected = expand(&condition.value, env);
            match condition.kind {
                ConditionKind::VarIs if actual != expected => {
                    Err(format!("{name} = \"{actual}\", esperado \"{expected}\""))
                }
                ConditionKind::VarIsNot if actual == expected => Err(format!(
                    "{name} = \"{actual}\", esperado diferente de \"{expected}\""
                )),
                ConditionKind::VarContains if !actual.contains(&expected) => {
                    Err(format!("{name} = \"{actual}\" não contém \"{expected}\""))
                }
                _ => Ok(()),
            }
        }
        ConditionKind::TriggeredBy => {
            if condition.value.trim().is_empty() {
                return Err("origem da execucao vazia".into());
            }
            let expanded = expand(&condition.value, env);
            let wanted: Vec<&str> = list(&expanded).collect();
            let by = var("DEPLOYER_TRIGGERED_BY");
            let trigger = var("DEPLOYER_TRIGGER");
            if wanted.is_empty() || wanted.iter().any(|w| triggered_by(w, by, trigger)) {
                Ok(())
            } else {
                let who = if by.is_empty() { "(ninguém)" } else { by };
                Err(format!(
                    "disparado por \"{who}\" ({trigger}), esperado \"{}\"",
                    wanted.join(", ")
                ))
            }
        }
    }
}

fn weekday(value: &str, now: NaiveDateTime) -> Result<(), String> {
    const DAYS: [&str; 7] = [
        "domingo", "segunda", "terça", "quarta", "quinta", "sexta", "sábado",
    ];
    let days =
        parse_weekdays(value).map_err(|_| format!("dias da semana inválidos \"{value}\""))?;
    let today = now.weekday().num_days_from_sunday();
    if days.contains(&today) {
        return Ok(());
    }
    let expected: Vec<_> = days.iter().map(|&day| DAYS[day as usize]).collect();
    Err(format!(
        "hoje é {}, esperado {}",
        DAYS[today as usize],
        expected.join(", ")
    ))
}

fn hour_range(start: &str, end: &str, now: NaiveDateTime) -> Result<(), String> {
    let invalid = || format!("faixa de hora inválida \"{start}\" a \"{end}\"");
    let start = parse_hour(start).ok_or_else(invalid)?;
    let end = parse_hour(end).ok_or_else(invalid)?;
    let minute = now.hour() * 60 + now.minute();
    let inside = match start.cmp(&end) {
        std::cmp::Ordering::Less => (start..end).contains(&minute),
        std::cmp::Ordering::Greater => minute >= start || minute < end,
        std::cmp::Ordering::Equal => return Err(invalid()),
    };
    if inside {
        return Ok(());
    }
    let hour = |minute: u32| format!("{:02}:{:02}", minute / 60, minute % 60);
    Err(format!(
        "hora atual {}, esperado entre {} e {}",
        hour(minute),
        hour(start),
        hour(end)
    ))
}

fn action_status(name: &str, expected: &str, facts: &Facts<'_>) -> Result<(), String> {
    if !ACTION_RESULTS.contains(&expected) {
        return Err(format!("resultado esperado inválido \"{expected}\""));
    }
    let name = name.trim();
    let (index, _) = facts
        .actions
        .iter()
        .enumerate()
        .find(|(index, (_, action))| {
            *index != facts.step && !name.is_empty() && action.name.trim() == name
        })
        .ok_or_else(|| format!("nenhuma ação deste pipeline se chama \"{name}\""))?;
    let step = facts
        .run_steps
        .and_then(|steps| steps.iter().find(|step| step.index == index));
    let actual = match step {
        Some(RunStep {
            status: Status::Failed,
            suppressed: true,
            ..
        }) => "suppressed",
        Some(step)
            if matches!(
                step.status,
                Status::Success | Status::Failed | Status::Skipped
            ) =>
        {
            step.status.as_str()
        }
        Some(RunStep {
            status: Status::Cancelled,
            ..
        }) => {
            return Err(format!("a ação \"{name}\" foi cancelada"));
        }
        _ => return Err(format!("a ação \"{name}\" ainda não terminou")),
    };
    if actual == expected || (expected == "failed" && actual == "suppressed") {
        return Ok(());
    }
    let label = |result| match result {
        "success" => "terminou com sucesso",
        "failed" => "falhou",
        "skipped" => "foi pulada",
        "suppressed" => "falhou com erro ignorado",
        _ => unreachable!(),
    };
    Err(format!(
        "a ação \"{name}\" {}, esperado: {}",
        label(actual),
        label(expected)
    ))
}

/// Itens separados por virgula ou quebra de linha, sem espacos e sem vazios.
fn list(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// Palavras que, na lista do "Disparado por", sao tipos de disparo e nao nomes de usuario.
const TRIGGER_KINDS: [&str; 5] = ["manual", "push", "webhook", "schedule", "retry"];

/// Sem diferenciar maiusculas. Um tipo de disparo ("manual", "push", "schedule" ou "retry"; "webhook"
/// e sinonimo de "push") so casa com o tipo; qualquer outro item so casa com quem disparou. Assim um
/// login "manual" ou "retry" nao satisfaz a condicao de tipo. Para citar um usuario com o nome de um
/// tipo, use "@" na frente ("@manual").
fn triggered_by(wanted: &str, by: &str, trigger: &str) -> bool {
    let wanted = wanted.to_lowercase();
    if let Some(name) = wanted.strip_prefix('@') {
        let by = by.to_lowercase();
        return !by.is_empty() && (name == by || wanted == by);
    }
    if TRIGGER_KINDS.contains(&wanted.as_str()) {
        let wanted = if wanted == "webhook" { "push" } else { &wanted };
        return wanted == trigger.to_lowercase();
    }
    !by.is_empty() && wanted == by.to_lowercase()
}

/// Algum arquivo do changeset casa com algum glob. Sem changeset (pasta sem git) ou primeiro deploy
/// (sem run anterior com sucesso): vale. Lista de arquivos truncada sem casamento: vale (nao da para
/// saber). Glob sem "/" casa em qualquer pasta (como no .gitignore); um glob tambem casa com tudo que
/// estiver dentro da pasta de mesmo nome.
fn changed_files(patterns: &str, changes: Option<&Changeset>) -> Result<(), String> {
    let patterns: Vec<&str> = list(patterns)
        .map(|p| p.trim_start_matches("./").trim_start_matches('/'))
        .filter(|p| !p.is_empty())
        .collect();
    if patterns.is_empty() {
        return Ok(());
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in &patterns {
        let base = pattern.trim_end_matches('/');
        let mut variants = vec![base.to_owned(), format!("{base}/**")];
        if !base.contains('/') {
            variants.extend([format!("**/{base}"), format!("**/{base}/**")]);
        }
        for variant in variants {
            let glob = GlobBuilder::new(&variant)
                .literal_separator(true)
                .build()
                .map_err(|error| format!("padrão inválido \"{pattern}\": {error}"))?;
            builder.add(glob);
        }
    }
    let set = builder
        .build()
        .map_err(|error| format!("padrões inválidos: {error}"))?;
    let Some(changes) = changes.filter(|changes| changes.from_previous_run) else {
        return Ok(());
    };
    let hit = changes.files.iter().any(|file| {
        set.is_match(&file.path)
            || file
                .old_path
                .as_deref()
                .is_some_and(|old| set.is_match(old))
    });
    if hit || changes.total_files > changes.files.len() {
        Ok(())
    } else {
        Err(format!(
            "nenhum arquivo alterado casa com \"{}\" ({} arquivo(s) no changeset)",
            patterns.join(", "),
            changes.total_files
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::ChangeFile;

    fn facts(env: &HashMap<String, String>) -> Facts<'_> {
        Facts {
            env,
            changes: None,
            now: chrono::NaiveDate::from_ymd_opt(2026, 12, 7)
                .unwrap()
                .and_hms_opt(19, 42, 0)
                .unwrap(),
            step: 0,
            actions: &[],
            run_steps: None,
        }
    }

    fn changes(paths: &[&str]) -> Changeset {
        Changeset {
            from_previous_run: true,
            files: paths
                .iter()
                .map(|path| ChangeFile {
                    status: "M".into(),
                    path: (*path).into(),
                    old_path: None,
                    additions: Some(1),
                    deletions: Some(0),
                })
                .collect(),
            total_files: paths.len(),
            ..Changeset::default()
        }
    }

    fn files(pattern: &str, paths: &[&str]) -> bool {
        changed_files(pattern, Some(&changes(paths))).is_ok()
    }

    fn condition(kind: ConditionKind, key: &str, value: &str) -> Condition {
        Condition {
            kind,
            key: key.into(),
            value: value.into(),
        }
    }

    #[test]
    fn dia_da_semana() {
        let env = HashMap::from([("DIAS".into(), "1".into())]);
        let mut facts = facts(&env);
        let test = |value: &str, facts: &Facts<'_>| {
            unmet(
                &[condition(ConditionKind::Weekday, "", value)],
                ConditionMode::All,
                facts,
            )
        };
        assert_eq!(test("1,2,3,4,5", &facts), None);
        assert_eq!(
            test("6,0", &facts).as_deref(),
            Some("Condição não atendida: hoje é segunda, esperado domingo, sábado")
        );
        for value in ["9", "${DIAS}"] {
            assert_eq!(
                test(value, &facts).unwrap(),
                format!("Condição não atendida: dias da semana inválidos \"{value}\"")
            );
        }
        facts.now += chrono::Duration::days(5);
        assert_eq!(test("6,0", &facts), None);
    }

    #[test]
    fn faixa_de_hora_inclusive_meia_noite() {
        let env = HashMap::new();
        let clock = facts(&env).now.date();
        let test = |start, end, hour, minute| {
            let facts = Facts {
                now: clock.and_hms_opt(hour, minute, 59).unwrap(),
                ..facts(&env)
            };
            unmet(
                &[condition(ConditionKind::HourRange, start, end)],
                ConditionMode::All,
                &facts,
            )
        };
        assert_eq!(
            test("08:00", "18:00", 19, 42).as_deref(),
            Some("Condição não atendida: hora atual 19:42, esperado entre 08:00 e 18:00")
        );
        assert_eq!(test("08:00", "18:00", 8, 0), None);
        assert!(test("08:00", "18:00", 18, 0).is_some());
        for (hour, minute, allowed) in
            [(23, 10, true), (5, 59, true), (6, 0, false), (12, 0, false)]
        {
            assert_eq!(test("22:00", "06:00", hour, minute).is_none(), allowed);
        }
        assert_eq!(test("18:00", "00:00", 23, 59), None);
        assert!(test("18:00", "00:00", 0, 0).is_some());
        assert_eq!(
            test("8:00", "9:30", 19, 42).as_deref(),
            Some("Condição não atendida: hora atual 19:42, esperado entre 08:00 e 09:30")
        );
        assert_eq!(
            test("8:00", "08:00", 8, 0).as_deref(),
            Some("Condição não atendida: faixa de hora inválida \"8:00\" a \"08:00\"")
        );
    }

    #[test]
    fn resultado_de_outra_acao() {
        let env = HashMap::new();
        let actions = [" A ", "B", "C", "D", "E", "F", "A"].map(|name| Action {
            name: name.into(),
            continue_on_error: name == "C",
            ..Action::default()
        });
        let actions: Vec<_> = actions
            .iter()
            .map(|action| (StepGroup::Main, action))
            .collect();
        let statuses = [
            Status::Success,
            Status::Failed,
            Status::Failed,
            Status::Skipped,
            Status::Queued,
            Status::Cancelled,
            Status::Failed,
        ];
        let steps: Vec<_> = actions
            .iter()
            .zip(statuses)
            .enumerate()
            .map(|(index, ((group, action), status))| RunStep {
                index,
                group: *group,
                name: action.name.clone(),
                status,
                suppressed: index == 1,
                exit_code: None,
                started_at: None,
                finished_at: None,
            })
            .collect();
        let mut facts = Facts {
            actions: &actions,
            run_steps: Some(&steps),
            step: steps.len(),
            ..facts(&env)
        };
        for (name, result) in [
            (" A ", "success"),
            ("B", "failed"),
            ("B", "suppressed"),
            ("C", "failed"),
            ("D", "skipped"),
        ] {
            assert_eq!(action_status(name, result, &facts), Ok(()));
        }
        for (name, result, reason) in [
            (
                "A",
                "failed",
                "a ação \"A\" terminou com sucesso, esperado: falhou",
            ),
            (
                "C",
                "suppressed",
                "a ação \"C\" falhou, esperado: falhou com erro ignorado",
            ),
            ("E", "success", "a ação \"E\" ainda não terminou"),
            ("F", "success", "a ação \"F\" foi cancelada"),
            ("Z", "success", "nenhuma ação deste pipeline se chama \"Z\""),
            ("a", "success", "nenhuma ação deste pipeline se chama \"a\""),
            ("A", "SUCCESS", "resultado esperado inválido \"SUCCESS\""),
        ] {
            assert_eq!(action_status(name, result, &facts).unwrap_err(), reason);
        }
        facts.step = 0;
        assert_eq!(action_status("A", "failed", &facts), Ok(()));
        facts.actions = &actions[..6];
        assert_eq!(
            action_status("A", "success", &facts).unwrap_err(),
            "nenhuma ação deste pipeline se chama \"A\""
        );
    }

    #[test]
    fn modo_qualquer_uma() {
        let env = HashMap::new();
        let facts = facts(&env);
        let weekday = |days| condition(ConditionKind::Weekday, "", days);
        assert_eq!(
            unmet(&[weekday("0"), weekday("1")], ConditionMode::Any, &facts),
            None
        );
        assert_eq!(
            unmet(&[weekday("0"), weekday("6")], ConditionMode::Any, &facts).as_deref(),
            Some(
                "Nenhuma condição atendida: hoje é segunda, esperado domingo; hoje é segunda, esperado sábado"
            )
        );
        assert_eq!(
            unmet(&[weekday("1"), weekday("6")], ConditionMode::All, &facts).as_deref(),
            Some("Condição não atendida: hoje é segunda, esperado sábado")
        );
        for mode in [ConditionMode::All, ConditionMode::Any] {
            assert_eq!(unmet(&[], mode, &facts), None);
        }
    }

    #[test]
    fn globs_de_arquivos_alterados() {
        let paths = [
            "composer.lock",
            "config/Migrations/2024_x.php",
            "src/App.php",
        ];
        assert!(files("composer.lock", &paths));
        assert!(files("config/Migrations/**", &paths));
        assert!(files("config/Migrations", &paths));
        assert!(files("*.php", &paths));
        assert!(files("package.json, src/*.php", &paths));
        assert!(files("package.json\nsrc", &paths));
        assert!(!files("package.json", &paths));
        assert!(!files("config/*.php", &paths));
        assert!(!files("*.lock", &["vendor/x/composer.json"]));
        // sem changeset ou primeiro deploy: vale
        assert!(changed_files("nada", None).is_ok());
        let mut first = changes(&["a.txt"]);
        first.from_previous_run = false;
        assert!(changed_files("nada", Some(&first)).is_ok());
        assert!(changed_files("[", Some(&changes(&["a"]))).is_err());
        assert!(changed_files("[", None).is_err());
    }

    #[test]
    fn variaveis_e_disparo() {
        let env: HashMap<String, String> = [
            ("AMBIENTE", "producao"),
            ("ALVO", "producao"),
            ("DEPLOYER_TRIGGER", "push"),
            ("DEPLOYER_TRIGGERED_BY", "Ana"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let cond = |kind, key: &str, value: &str| Condition {
            kind,
            key: key.into(),
            value: value.into(),
        };
        let ok = |c: Condition| unmet(&[c], ConditionMode::All, &facts(&env)).is_none();
        assert!(ok(cond(ConditionKind::VarIs, "AMBIENTE", "${ALVO}")));
        assert!(!ok(cond(ConditionKind::VarIs, "AMBIENTE", "dev")));
        assert!(ok(cond(ConditionKind::VarIsNot, "AMBIENTE", "dev")));
        assert!(ok(cond(ConditionKind::VarContains, "AMBIENTE", "duc")));
        assert!(!ok(cond(ConditionKind::VarContains, "INEXISTENTE", "x")));
        assert!(ok(cond(ConditionKind::TriggeredBy, "", "Bia, ana")));
        assert!(ok(cond(ConditionKind::TriggeredBy, "", "webhook")));
        assert!(ok(cond(ConditionKind::TriggeredBy, "", "push")));
        assert!(!ok(cond(ConditionKind::TriggeredBy, "", "manual, Bia")));
        let reason = unmet(
            &[
                cond(ConditionKind::VarIs, "AMBIENTE", "producao"),
                cond(ConditionKind::VarIs, "AMBIENTE", "dev"),
            ],
            ConditionMode::All,
            &facts(&env),
        )
        .unwrap();
        assert_eq!(
            reason,
            "Condição não atendida: AMBIENTE = \"producao\", esperado \"dev\""
        );
    }

    #[test]
    fn disparado_por_separa_tipo_e_usuario() {
        // Tipo so casa com o tipo; nome so casa com quem disparou.
        assert!(triggered_by("manual", "Ana", "manual"));
        assert!(triggered_by("Push", "", "push"));
        assert!(triggered_by("webhook", "Ana", "push"));
        assert!(triggered_by("schedule", "Agendamento", "schedule"));
        assert!(triggered_by("agendamento", "Agendamento", "schedule"));
        assert!(triggered_by("ana", "Ana", "push"));
        assert!(!triggered_by("ana", "", "push"));
        // Login igual a um tipo de disparo nao satisfaz a condicao de tipo.
        for login in ["manual", "retry", "schedule", "push", "webhook"] {
            for trigger in ["manual", "push", "schedule", "retry"] {
                if login != trigger && !(login == "webhook" && trigger == "push") {
                    assert!(!triggered_by(login, login, trigger), "{login} em {trigger}");
                }
            }
        }
        // O nome de um tipo so cita o usuario com "@".
        assert!(triggered_by("@manual", "manual", "push"));
        assert!(!triggered_by("@manual", "Ana", "manual"));
        assert!(!triggered_by("@ana", "", "manual"));
        assert!(triggered_by("@ana", "@ana", "manual"));
        // Um nome de usuario nao casa com o tipo.
        assert!(!triggered_by("Ana", "Bia", "ana"));
    }
}
