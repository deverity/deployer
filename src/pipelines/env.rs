//! Validacao e normalizacao das variaveis de ambiente.

use super::{EnvKind, EnvVar};
use crate::infra::http::{ApiError, ApiResult};
use crate::integrations::SECRET_MASK;
use std::borrow::Cow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnvScope {
    Global,
    Project,
    Pipeline,
}

/// Resultado da gravacao de uma variavel persistente pelo runner.
#[derive(Debug, PartialEq)]
pub(crate) enum PersistOutcome {
    /// Gravada; `previous` = valor que estava salvo logo antes; `secret` = se a variavel esta secreta no banco agora.
    Saved { previous: String, secret: bool },
    /// A variavel nao existe mais ou deixou de ser persistente/texto.
    Missing,
}

/// Troca so `value`, `persist_rev` (+1) e `persisted_at` da variavel `key` (sem diferenciar maiusculas) se ela
/// for persistente e texto. Com chaves legadas repetidas, vale a ultima (a efetiva no run).
pub(crate) fn persist_in(env: &mut [EnvVar], key: &str, value: &str, at: &str) -> PersistOutcome {
    let Some(var) = env
        .iter_mut()
        .rfind(|var| var.key.eq_ignore_ascii_case(key))
    else {
        return PersistOutcome::Missing;
    };
    if !var.persistent || !var.kind.is_text() {
        return PersistOutcome::Missing;
    }
    let previous = std::mem::replace(&mut var.value, value.to_owned());
    var.persist_rev = var.persist_rev.saturating_add(1);
    var.persisted_at = Some(at.to_owned());
    PersistOutcome::Saved {
        previous,
        secret: var.secret,
    }
}

/// Regra da tela desatualizada para uma variavel recebida e a salva de mesma chave: se uma execucao gravou
/// depois que o formulario abriu (`persist_rev` diferente), mantem o valor salvo. A versao e a data gravadas sao
/// sempre as do banco; o cliente nunca define nenhuma das duas.
pub(crate) fn keep_persisted(incoming: &mut EnvVar, saved: Option<&EnvVar>) {
    if let Some(saved) = saved
        && incoming.persistent
        && saved.persistent
        && incoming.persist_rev != saved.persist_rev
    {
        incoming.value.clone_from(&saved.value);
    }
    incoming.persist_rev = saved.map_or(0, |var| var.persist_rev);
    incoming.persisted_at = saved
        .filter(|_| incoming.persistent)
        .and_then(|var| var.persisted_at.clone());
}

/// Encontra o valor mantido conforme a regra de cada escopo.
pub(crate) fn retained_env<'a>(
    var: &EnvVar,
    previous: &'a [EnvVar],
    scope: EnvScope,
) -> Option<&'a EnvVar> {
    if !var.secret
        || !(var.value.is_empty() || (scope != EnvScope::Pipeline && var.value == SECRET_MASK))
    {
        return None;
    }
    previous.iter().find(|saved| match scope {
        EnvScope::Pipeline => saved.key == var.key,
        EnvScope::Project | EnvScope::Global => saved.key.eq_ignore_ascii_case(&var.key),
    })
}

/// Copia o valor mantido, canonizando uma chave ja validada.
pub(crate) fn retained_value(var: &EnvVar, saved: &EnvVar) -> String {
    if var.kind == EnvKind::SshKey
        && let Ok(value) = normalize_ssh_key(&saved.value)
    {
        return value;
    }
    saved.value.clone()
}

/// Valida o valor efetivo e normaliza os campos enviados pelo formulario.
pub(crate) fn normalize_env(
    env: &mut [EnvVar],
    previous: &[EnvVar],
    scope: EnvScope,
) -> ApiResult<()> {
    for (i, var) in env.iter_mut().enumerate() {
        // Executar com opcoes so troca variavel de texto nao secreta do pipeline: nas demais a marca nao vale.
        if scope != EnvScope::Pipeline || !var.kind.is_text() || var.secret {
            var.editable = false;
        }
        if var.persistent {
            let error = |message| ApiError::field(format!("env.{i}.persistent"), message);
            if scope == EnvScope::Global {
                return Err(error("Variáveis globais não podem ser persistentes."));
            }
            if !var.kind.is_text() {
                return Err(error("Só variáveis do tipo texto podem ser persistentes."));
            }
        }
        if var.key.trim().is_empty() {
            continue;
        }
        if var.kind.is_text() {
            var.file_mode = None;
            continue;
        }
        if var.kind == EnvKind::SshKey {
            var.secret = true;
        }
        let mode_error = |message| ApiError::field(format!("env.{i}.file_mode"), message);
        var.file_mode = var
            .file_mode
            .take()
            .map(|mode| mode.trim().to_owned())
            .filter(|mode| !mode.is_empty());
        if let Some(mode) = &var.file_mode {
            let mode = parse_mode(mode).ok_or_else(|| {
                mode_error(
                    "Permissão inválida: use octal como 600 ou 400 (o dono precisa poder ler).",
                )
            })?;
            if var.kind == EnvKind::SshKey && mode & 0o077 != 0 {
                return Err(mode_error(
                    "Chave SSH precisa de permissão só do dono, como 600 ou 400.",
                ));
            }
        }

        let saved = retained_env(var, previous, scope);
        let value = saved.map_or(var.value.as_str(), |saved| saved.value.as_str());
        let value_error = |message| ApiError::field(format!("env.{i}.value"), message);
        match var.kind {
            EnvKind::File if value.len() > 262_144 => {
                return Err(value_error("Arquivo grande demais: use até 256 KB."));
            }
            EnvKind::SshKey => {
                let size_error = || value_error("Chave SSH grande demais: use até 16 KB.");
                if value.len() > 16_384 {
                    return Err(size_error());
                }
                let normalized = normalize_ssh_key(value).map_err(|message| {
                    value_error(if saved.is_some() {
                        "Cole a chave privada de novo: o valor salvo não é uma chave SSH válida."
                    } else {
                        message
                    })
                })?;
                if normalized.len() > 16_384 {
                    return Err(size_error());
                }
                if saved.is_none() {
                    var.value = normalized;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_mode(mode: &str) -> Option<u32> {
    if !(3..=4).contains(&mode.len()) || !mode.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return None;
    }
    u32::from_str_radix(mode, 8)
        .ok()
        .filter(|&mode| mode <= 0o777 && mode & 0o400 != 0)
}

/// Permissao efetiva da variavel arquivo.
pub(crate) fn file_mode(var: &EnvVar) -> u32 {
    var.file_mode
        .as_deref()
        .and_then(parse_mode)
        .unwrap_or(0o600)
}

/// Valida o envelope PEM/OpenSSH de uma chave privada.
pub(crate) fn normalize_ssh_key(text: &str) -> Result<String, &'static str> {
    const INVALID: &str = "Chave SSH inválida: cole a chave privada inteira, da linha -----BEGIN até a linha -----END.";
    let normalized = if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    };
    if text.is_empty() {
        return Ok(String::new());
    }
    let normalized = normalized.trim();
    let mut lines = normalized.split('\n');
    let header = lines.next().ok_or(INVALID)?;
    if ["ssh-", "ecdsa-", "sk-"]
        .iter()
        .any(|prefix| header.starts_with(prefix))
        || normalized.contains("PUBLIC KEY")
    {
        return Err(
            "Isto parece uma chave pública. Cole a chave privada (começa com -----BEGIN … PRIVATE KEY-----).",
        );
    }
    let label = header
        .strip_prefix("-----BEGIN ")
        .and_then(|header| header.strip_suffix("-----"))
        .filter(|label| label.ends_with("PRIVATE KEY"))
        .ok_or(INVALID)?;
    if lines.next_back() != Some(format!("-----END {label}-----").as_str())
        || lines.clone().next().is_none()
        || !lines.all(|line| {
            line.contains(':')
                || line
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        })
    {
        return Err(INVALID);
    }
    Ok(format!("{normalized}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";

    #[test]
    fn normaliza_chave_ssh() {
        let crlf = KEY.replace('\n', "\r\n");
        assert_eq!(
            normalize_ssh_key(&format!(" \r\n{crlf}\r\n ")).unwrap(),
            format!("{KEY}\n")
        );
        for body in [
            "AAAA",
            "Proc-Type: 4,ENCRYPTED\nDEK-Info: AES-256-CBC,ABCD\n\nAAAA",
        ] {
            let key =
                format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
            assert_eq!(normalize_ssh_key(&key).unwrap(), key);
        }
        assert_eq!(normalize_ssh_key("").unwrap(), "");
    }

    #[test]
    fn recusa_chave_publica_e_pem_quebrado() {
        for key in ["ssh-ed25519 AAAA", "-----BEGIN PUBLIC KEY-----"] {
            assert!(
                normalize_ssh_key(key)
                    .unwrap_err()
                    .contains("chave pública")
            );
        }
        for key in [
            "-----BEGIN PRIVATE KEY-----\nAAAA",
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----\nAA!A\n-----END PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----",
            "  ",
        ] {
            assert!(
                normalize_ssh_key(key)
                    .unwrap_err()
                    .contains("Chave SSH inválida")
            );
        }
    }

    #[test]
    fn valida_permissao_do_arquivo() {
        let mut var = EnvVar {
            key: "CONFIG".into(),
            kind: EnvKind::File,
            ..Default::default()
        };
        for (input, mode) in [
            ("600", 0o600),
            (" 0640 ", 0o640),
            ("400", 0o400),
            (" ", 0o600),
        ] {
            var.file_mode = Some(input.into());
            assert!(normalize_env(std::slice::from_mut(&mut var), &[], EnvScope::Global).is_ok());
            assert_eq!(file_mode(&var), mode);
        }
        assert_eq!(var.file_mode, None);
        for input in ["800", "abc", "200", "07777"] {
            var.file_mode = Some(input.into());
            assert!(normalize_env(std::slice::from_mut(&mut var), &[], EnvScope::Global).is_err());
        }
        var.file_mode = Some("640".into());
        var.kind = EnvKind::SshKey;
        assert!(normalize_env(std::slice::from_mut(&mut var), &[], EnvScope::Global).is_err());
        var.kind = EnvKind::Text;
        assert!(normalize_env(std::slice::from_mut(&mut var), &[], EnvScope::Global).is_ok());
        assert_eq!(var.file_mode, None);
    }

    #[test]
    fn normalize_env_forca_segredo_e_valida_valor_mantido() {
        let row = EnvVar {
            key: "DEPLOY_KEY".into(),
            kind: EnvKind::SshKey,
            ..Default::default()
        };
        let mut saved = [EnvVar {
            key: row.key.clone(),
            value: "texto antigo".into(),
            ..Default::default()
        }];
        let error = normalize_env(&mut [row.clone()], &saved, EnvScope::Pipeline).unwrap_err();
        assert_eq!(error.2.as_deref(), Some("env.0.value"));
        assert_eq!(
            error.1,
            "Cole a chave privada de novo: o valor salvo não é uma chave SSH válida."
        );

        saved[0].value = KEY.into();
        let mut update = [row.clone()];
        assert!(normalize_env(&mut update, &saved, EnvScope::Pipeline).is_ok());
        assert!(update[0].secret);
        assert!(update[0].value.is_empty());
        assert_eq!(retained_value(&update[0], &saved[0]), format!("{KEY}\n"));

        update[0].value = SECRET_MASK.into();
        assert!(normalize_env(&mut update, &saved, EnvScope::Pipeline).is_err());
        saved[0].key.make_ascii_lowercase();
        assert!(normalize_env(&mut update, &saved, EnvScope::Project).is_ok());
        assert_eq!(update[0].value, SECRET_MASK);

        let mut create = [EnvVar {
            value: KEY.into(),
            ..row
        }];
        assert!(normalize_env(&mut create, &[], EnvScope::Pipeline).is_ok());
        assert!(create[0].secret);
        assert_eq!(create[0].value, format!("{KEY}\n"));
    }

    fn persistent_var(key: &str, value: &str) -> EnvVar {
        EnvVar {
            key: key.into(),
            value: value.into(),
            persistent: true,
            ..Default::default()
        }
    }

    #[test]
    fn persist_in_troca_so_a_variavel_persistente() {
        let mut env = vec![
            EnvVar {
                key: "PLAIN".into(),
                value: "1".into(),
                ..Default::default()
            },
            persistent_var("VERSAO", "41"),
            EnvVar {
                key: "CONFIG".into(),
                value: "a=1".into(),
                kind: EnvKind::File,
                persistent: true,
                ..Default::default()
            },
        ];
        let original = env.clone();

        assert_eq!(
            persist_in(&mut env, "versao", "42", "2026-01-02T03:04:05-03:00"),
            PersistOutcome::Saved {
                previous: "41".into(),
                secret: false
            }
        );
        assert_eq!(env[1].value, "42");
        assert_eq!(env[1].key, "VERSAO");
        assert_eq!(env[1].persist_rev, 1);
        assert_eq!(
            env[1].persisted_at.as_deref(),
            Some("2026-01-02T03:04:05-03:00")
        );
        assert!(env[1].persistent);
        assert_eq!(env[0], original[0]);
        assert_eq!(env[2], original[2]);

        let saved = env.clone();
        for key in ["NAO_EXISTE", "PLAIN", "CONFIG"] {
            assert_eq!(
                persist_in(&mut env, key, "x", "2026-01-02T03:04:06-03:00"),
                PersistOutcome::Missing,
                "{key}"
            );
        }
        assert_eq!(env, saved);
    }

    #[test]
    fn persist_in_incrementa_a_versao() {
        let at = "2026-01-02T03:04:05-03:00";
        let mut env = vec![persistent_var("CONTADOR", "1")];
        assert!(matches!(
            persist_in(&mut env, "CONTADOR", "2", at),
            PersistOutcome::Saved { secret: false, .. }
        ));
        assert_eq!(env[0].persist_rev, 1);
        env[0].secret = true;
        assert_eq!(
            persist_in(&mut env, "CONTADOR", "3", at),
            PersistOutcome::Saved {
                previous: "2".into(),
                secret: true
            }
        );
        assert_eq!(env[0].persist_rev, 2);
        assert_eq!(env[0].persisted_at.as_deref(), Some(at));
        env[0].persist_rev = u64::MAX;
        persist_in(&mut env, "CONTADOR", "4", at);
        assert_eq!(env[0].persist_rev, u64::MAX);
    }

    #[test]
    fn keep_persisted_mantem_valor_gravado_por_execucao() {
        const T1: &str = "2026-01-02T03:04:05-03:00";
        let saved = EnvVar {
            persist_rev: 3,
            persisted_at: Some(T1.into()),
            ..persistent_var("VERSAO", "42")
        };
        let incoming = |value: &str, rev: u64, at: Option<&str>| EnvVar {
            persist_rev: rev,
            persisted_at: at.map(str::to_owned),
            ..persistent_var("VERSAO", value)
        };
        let keep = |mut var: EnvVar, saved: Option<&EnvVar>| {
            keep_persisted(&mut var, saved);
            (var.value, var.persist_rev, var.persisted_at)
        };
        let expected = |value: &str, rev: u64, at: Option<&str>| {
            (value.to_owned(), rev, at.map(str::to_owned))
        };

        // Tela aberta antes da gravacao: fica o valor da execucao.
        assert_eq!(
            keep(incoming("41", 2, None), Some(&saved)),
            expected("42", 3, Some(T1))
        );
        // Tela atualizada: vale o valor do formulario.
        assert_eq!(
            keep(incoming("100", 3, None), Some(&saved)),
            expected("100", 3, Some(T1))
        );
        // Versao forjada: o cliente nunca define a versao.
        assert_eq!(
            keep(
                incoming("100", 7, Some("2030-01-01T00:00:00Z")),
                Some(&saved)
            ),
            expected("42", 3, Some(T1))
        );
        // Duas gravacoes no mesmo segundo: a data igual nao engana a regra.
        assert_eq!(
            keep(incoming("41", 2, Some(T1)), Some(&saved)),
            expected("42", 3, Some(T1))
        );
        // Desmarcada: valor do formulario, versao preservada e sem data.
        let unmarked = EnvVar {
            persistent: false,
            ..incoming("7", 2, Some(T1))
        };
        assert_eq!(keep(unmarked, Some(&saved)), expected("7", 3, None));
        // Salva comum e recebida persistente: nao ha gravacao a proteger.
        let plain = EnvVar {
            persistent: false,
            ..saved.clone()
        };
        assert_eq!(
            keep(incoming("8", 0, None), Some(&plain)),
            expected("8", 3, Some(T1))
        );
        // Sem salvo: versao zerada.
        assert_eq!(
            keep(incoming("9", 5, Some(T1)), None),
            expected("9", 0, None)
        );
    }

    #[test]
    fn normalize_env_recusa_persistente_global_e_nao_texto() {
        let mut global = [persistent_var("VERSAO", "1")];
        let error = normalize_env(&mut global, &[], EnvScope::Global).unwrap_err();
        assert_eq!(error.2.as_deref(), Some("env.0.persistent"));
        assert_eq!(error.1, "Variáveis globais não podem ser persistentes.");

        for kind in [EnvKind::File, EnvKind::SshKey] {
            let mut vars = [
                persistent_var("VERSAO", "1"),
                EnvVar {
                    key: "CONFIG".into(),
                    kind,
                    persistent: true,
                    ..Default::default()
                },
            ];
            for scope in [EnvScope::Pipeline, EnvScope::Project] {
                let error = normalize_env(&mut vars, &[], scope).unwrap_err();
                assert_eq!(error.2.as_deref(), Some("env.1.persistent"));
                assert_eq!(
                    error.1,
                    "Só variáveis do tipo texto podem ser persistentes."
                );
            }
        }

        for scope in [EnvScope::Pipeline, EnvScope::Project] {
            let mut vars = [EnvVar {
                secret: true,
                ..persistent_var("TOKEN", "abc")
            }];
            assert!(normalize_env(&mut vars, &[], scope).is_ok());
        }
    }

    #[test]
    fn normalize_env_so_mantem_alteravel_em_texto_nao_secreto_do_pipeline() {
        let var = |key: &str, kind, secret| EnvVar {
            key: key.into(),
            value: if kind == EnvKind::SshKey {
                KEY.into()
            } else {
                "x".into()
            },
            kind,
            secret,
            editable: true,
            ..Default::default()
        };
        let rows = || {
            [
                var("VERSAO", EnvKind::Text, false),
                var("TOKEN", EnvKind::Text, true),
                var("CONFIG", EnvKind::File, false),
                var("DEPLOY_KEY", EnvKind::SshKey, false),
            ]
        };
        let mut pipeline = rows();
        assert!(normalize_env(&mut pipeline, &[], EnvScope::Pipeline).is_ok());
        assert_eq!(
            pipeline.iter().map(|var| var.editable).collect::<Vec<_>>(),
            [true, false, false, false]
        );
        for scope in [EnvScope::Project, EnvScope::Global] {
            let mut vars = rows();
            assert!(normalize_env(&mut vars, &[], scope).is_ok());
            assert!(vars.iter().all(|var| !var.editable), "{scope:?}");
        }
        // Serializa so quando ligado (export e banco antigos ficam iguais).
        let json = serde_json::to_value(&pipeline[0]).unwrap();
        assert_eq!(json["editable"], true);
        assert!(
            serde_json::to_value(&pipeline[1])
                .unwrap()
                .get("editable")
                .is_none()
        );
        let old: EnvVar = serde_json::from_str(r#"{"key":"A","value":"1"}"#).unwrap();
        assert!(!old.editable);
    }

    #[test]
    fn limita_conteudo_em_bytes() {
        let mut vars = [EnvVar {
            key: "CONFIG".into(),
            kind: EnvKind::File,
            value: "é".repeat(131_072),
            ..Default::default()
        }];
        assert!(normalize_env(&mut vars, &[], EnvScope::Project).is_ok());
        vars[0].value.push('x');
        assert!(normalize_env(&mut vars, &[], EnvScope::Project).is_err());

        let extra = 16_384 - KEY.len() - 1;
        vars[0].kind = EnvKind::SshKey;
        vars[0].value = format!("{}\n", KEY.replacen("AAAA", &"A".repeat(extra + 4), 1));
        assert_eq!(vars[0].value.len(), 16_384);
        assert!(normalize_env(&mut vars, &[], EnvScope::Project).is_ok());
        vars[0].value.push(' ');
        assert!(normalize_env(&mut vars, &[], EnvScope::Project).is_err());
    }
}
