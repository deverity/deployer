//! Variaveis entre acoes ($DEPLOYER_ENV_FILE) e os valores do run (aba Valores).
//!
//! Antes de cada passo o runner cria um arquivo vazio numa pasta temporaria do run e passa o caminho
//! em DEPLOYER_ENV_FILE. Depois do passo, as linhas `NOME=valor` (vazias e `#comentarios` ignoradas)
//! entram nas variaveis dos passos seguintes. Nomes DEPLOYER_* sao reservados. Nomes que mudam o
//! comportamento do shell, do carregador ou de interpretadores (`blocked_key`) so passam se o admin
//! cadastrou a variavel (global, projeto ou pipeline). A pasta e apagada no fim do run (Drop de `EnvDir`).

use crate::integrations::SECRET_MASK;
use crate::pipelines::{EnvKind, EnvVar, env::file_mode};
use crate::runs::{RunValue, RunVar};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(super) const ENV_FILE: &str = "DEPLOYER_ENV_FILE";
const FILE_LIMIT: usize = 1024 * 1024;
const VAR_LIMIT: usize = 200;
const VALUE_LIMIT: usize = 64 * 1024;

/// Pasta temporaria do run com um arquivo de variaveis por passo.
pub(super) struct EnvDir(PathBuf);

impl EnvDir {
    pub(super) fn new(run_id: crate::infra::Id) -> Result<Self> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let unique = hex::encode(random);
        let path = std::path::absolute(std::env::temp_dir())?
            .join(format!("deployer-run-{run_id}-{unique}"));
        create_private_dir(&path)?;
        Ok(Self(path))
    }

    /// Grava uma variavel em vars/ e devolve o caminho absoluto.
    pub(super) fn var_file(&self, name: &str, content: &[u8], mode: u32) -> Result<PathBuf> {
        let dir = self.0.join("vars");
        if !dir.is_dir() {
            create_private_dir(&dir)?;
        }
        let path = dir.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options.open(&path)?;
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(path)
    }

    /// Cria o arquivo do passo e devolve o caminho.
    pub(super) fn step_file(&self, step: usize) -> Result<PathBuf> {
        let path = self.0.join(format!("step-{step}.env"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
        }
        #[cfg(not(unix))]
        std::fs::File::create(&path)?;
        Ok(path)
    }

    /// Prepara um arquivo vazio para a nova tentativa.
    pub(super) fn reset_step_file(&self, step: usize) -> Result<()> {
        #[cfg(unix)]
        {
            match std::fs::remove_file(self.0.join(format!("step-{step}.env"))) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.step_file(step)?;
        Ok(())
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().mode(0o700).create(path)?;
        if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
            let _ = std::fs::remove_dir(path);
            return Err(error);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)
}

impl Drop for EnvDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Nomes (sem diferenciar maiusculas) que o $DEPLOYER_ENV_FILE nao pode definir, a menos que o admin
/// tenha cadastrado a variavel. O arquivo vem de qualquer acao, inclusive do servidor remoto da acao
/// SSH; o valor entra no ambiente dos passos locais seguintes. Cada nome aqui executa codigo, troca
/// o programa executado ou carrega codigo de outro lugar na maquina do deployer.
const BLOCKED_KEYS: &[&str] = &[
    // Busca de programas e shell padrao do sistema (Windows usa COMSPEC em `cmd /c` de npm, node...).
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "PSMODULEPATH",
    "SYSTEMROOT",
    "WINDIR",
    "SHELL",
    // bash/sh: BASH_ENV e ENV sao lidos (e expandidos, com $(...)) por todo shell nao interativo;
    // SHELLOPTS=xtrace + PS4='$(cmd)' executa comando; IFS, CDPATH e GLOBIGNORE mudam o script.
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "BASHOPTS",
    "PS4",
    "PROMPT_COMMAND",
    "IFS",
    "CDPATH",
    "GLOBIGNORE",
    // Pasta de configuracao do git, ssh, npm...: um .gitconfig com core.sshCommand ou core.fsmonitor.
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    // Comandos que ferramentas comuns executam (git commit sem -m, less, webbrowser do Python, ssh).
    "EDITOR",
    "VISUAL",
    "PAGER",
    "BROWSER",
    "LESSOPEN",
    "LESSCLOSE",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    // Interpretadores: opcoes de linha de comando e caminhos de modulos carregados na partida.
    "NODE_OPTIONS",
    "NODE_PATH",
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "PERL5DB",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PYTHONUSERBASE",
    "PYTHONWARNINGS",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "JAVA_OPTS",
    "MAVEN_OPTS",
    "GRADLE_OPTS",
    "CLASSPATH",
    "PHPRC",
    "PHP_INI_SCAN_DIR",
];

/// Prefixos bloqueados, pelo mesmo motivo de `BLOCKED_KEYS`.
const BLOCKED_PREFIXES: &[&str] = &[
    // Carregador dinamico (LD_PRELOAD, LD_LIBRARY_PATH, LD_AUDIT; DYLD_INSERT_LIBRARIES no macOS).
    "LD_",
    "DYLD_",
    // Funcoes exportadas do bash.
    "BASH_FUNC_",
    // GIT_SSH_COMMAND, GIT_CONFIG_COUNT/KEY/VALUE, GIT_EXEC_PATH, GIT_ASKPASS, GIT_DIR...
    "GIT_",
    // Configuracao do npm e do yarn (script-shell, node-options, yarnPath...).
    "NPM_CONFIG_",
    "YARN_",
    // .NET: startup hooks, profiler (CORECLR_PROFILER_PATH) e os ajustes do runtime (DOTNET_ e o nome
    // antigo COMPLUS_).
    "DOTNET_",
    "COMPLUS_",
    "CORECLR_",
];

/// Nome que o $DEPLOYER_ENV_FILE so pode definir se o admin cadastrou a variavel.
pub(super) fn blocked_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    BLOCKED_KEYS.contains(&upper.as_str())
        || BLOCKED_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// Resultado da leitura do arquivo de variaveis de um passo.
#[derive(Debug, Default, PartialEq)]
pub(super) struct EnvFile {
    /// Atribuicoes validas, na ordem do arquivo.
    pub(super) vars: Vec<(String, String)>,
    /// Nomes DEPLOYER_* ignorados.
    pub(super) reserved: Vec<String>,
    /// Nomes de `blocked_key` sem variavel cadastrada pelo admin, ignorados.
    pub(super) blocked: Vec<String>,
    /// Linhas que nao sao `NOME=valor` com nome valido.
    pub(super) invalid: usize,
    pub(super) file_truncated: bool,
    pub(super) vars_over_limit: usize,
    pub(super) values_over_limit: usize,
}

/// `allowed(nome)`: o admin cadastrou a variavel (libera os nomes de `blocked_key`).
pub(super) fn read_env_file(
    path: &Path,
    allowed: &dyn Fn(&str) -> bool,
) -> std::io::Result<EnvFile> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(EnvFile::default()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take((FILE_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > FILE_LIMIT;
    if truncated {
        let prefix = &bytes[..FILE_LIMIT];
        // Descarta a ultima linha parcial, considerando o alinhamento do UTF-16 LE.
        let end = if prefix.starts_with(&[0xFF, 0xFE]) {
            prefix
                .chunks_exact(2)
                .rposition(|pair| pair == [b'\n', 0])
                .map_or(0, |index| (index + 1) * 2)
        } else {
            prefix
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |index| index + 1)
        };
        bytes.truncate(end);
    }
    let mut parsed = parse_env_file(&bytes, allowed);
    parsed.file_truncated = truncated;
    Ok(parsed)
}

/// Aceita UTF-8 (com ou sem BOM) e UTF-16 LE com BOM (Out-File do Windows PowerShell 5).
pub(super) fn parse_env_file(bytes: &[u8], allowed: &dyn Fn(&str) -> bool) -> EnvFile {
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(
            &rest
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect::<Vec<_>>(),
        ),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    let mut parsed = EnvFile::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            parsed.invalid += 1;
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if !valid_key(key) {
            parsed.invalid += 1;
        } else if key
            .get(.."DEPLOYER_".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("DEPLOYER_"))
        {
            parsed.reserved.push(key.to_owned());
        } else if blocked_key(key) && !allowed(key) {
            parsed.blocked.push(key.to_owned());
        } else if value.len() > VALUE_LIMIT {
            parsed.values_over_limit += 1;
        } else if parsed.vars.len() == VAR_LIMIT {
            parsed.vars_over_limit += 1;
        } else {
            parsed.vars.push((key.to_owned(), value.to_owned()));
        }
    }
    parsed
}

/// [A-Za-z_][A-Za-z0-9_]*
fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Insere ou troca (mantendo a posicao da primeira definicao).
pub(super) fn set_var(vars: &mut Vec<(String, String)>, key: &str, value: &str) {
    match vars.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
        Some(entry) => *entry = (key.to_owned(), value.to_owned()),
        None => vars.push((key.to_owned(), value.to_owned())),
    }
}

/// Resolve a precedencia por nome, preservando a grafia da definicao efetiva.
pub(super) fn effective_env<'a>(
    global: &'a [EnvVar],
    project: &'a [EnvVar],
    pipeline: &'a [EnvVar],
) -> Vec<(&'static str, &'a EnvVar)> {
    let mut effective = BTreeMap::new();
    for (scope, vars) in [
        ("global", global),
        ("project", project),
        ("pipeline", pipeline),
    ] {
        for var in vars {
            effective.insert(var.key.to_ascii_uppercase(), (scope, var));
        }
    }
    effective.into_values().collect()
}

/// Atualiza as definicoes persistentes presentes na copia enfileirada.
pub(super) fn refresh_persistent(snapshot: &[EnvVar], current: &[EnvVar]) -> Vec<EnvVar> {
    snapshot
        .iter()
        .map(|snap| {
            if let Some(var) = current
                .iter()
                .find(|var| var.key == snap.key && (snap.persistent || var.persistent))
            {
                return EnvVar {
                    secret: snap.secret || var.secret,
                    ..var.clone()
                };
            }
            snap.clone()
        })
        .collect()
}

pub(super) fn configured_values(
    global: &[EnvVar],
    project: &[EnvVar],
    pipeline: &[EnvVar],
    run: &[RunVar],
) -> Vec<RunValue> {
    effective_env(global, project, pipeline)
        .into_iter()
        .map(|(scope, var)| {
            let (source, value) = if scope == "pipeline"
                && !var.secret
                && var.kind.is_text()
                && let Some(override_var) = run
                    .iter()
                    .find(|candidate| candidate.key.eq_ignore_ascii_case(&var.key))
            {
                ("run", &override_var.value)
            } else {
                (scope, &var.value)
            };
            RunValue {
                key: var.key.clone(),
                value: value.clone(),
                secret: var.secret,
                source: source.into(),
                kind: var.kind,
            }
        })
        .collect()
}

/// Grava os arquivos efetivos e substitui seu conteudo pelo caminho no ambiente.
pub(super) fn write_var_files(
    dir: &EnvDir,
    global: &[EnvVar],
    project: &[EnvVar],
    pipeline: &[EnvVar],
    configured: &mut [RunValue],
) -> Result<(), (String, anyhow::Error)> {
    let mut used = HashSet::new();
    for ((_, var), value) in effective_env(global, project, pipeline)
        .into_iter()
        .zip(configured)
    {
        if var.kind.is_text() {
            continue;
        }
        let name = var_file_name(&var.key, &mut used);
        if var.kind == EnvKind::SshKey && !value.value.is_empty() && !value.value.ends_with('\n') {
            value.value.push('\n');
        }
        let path = dir
            .var_file(&name, value.value.as_bytes(), file_mode(var))
            .map_err(|error| (var.key.clone(), error))?;
        value.value = path.into_os_string().into_string().map_err(|_| {
            (
                var.key.clone(),
                anyhow::anyhow!("Caminho do arquivo temporario nao esta em UTF-8"),
            )
        })?;
    }
    Ok(())
}

fn var_file_name(key: &str, used: &mut HashSet<String>) -> String {
    let mut name: String = key
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let upper = name.to_ascii_uppercase();
    if matches!(
        upper.as_bytes(),
        b"CON"
            | b"PRN"
            | b"AUX"
            | b"NUL"
            | [b'C', b'O', b'M', b'0'..=b'9']
            | [b'L', b'P', b'T', b'0'..=b'9']
    ) {
        name.push('_');
    }
    let mut candidate = name.clone();
    for suffix in 2.. {
        if used.insert(candidate.to_ascii_uppercase()) {
            break;
        }
        candidate = format!("{name}_{suffix}");
    }
    candidate
}

/// Aplica as alteracoes das acoes e mascara os valores antes de grava-los.
pub(super) fn run_values(
    configured: &[RunValue],
    env: &HashMap<String, String>,
    action_vars: &[(String, String)],
    secrets: &[String],
) -> Vec<RunValue> {
    let mask = |text: &str| {
        secrets
            .iter()
            .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
    };
    let mut values = configured.to_vec();
    for (key, value) in action_vars {
        if let Some(var) = values
            .iter_mut()
            .find(|var| var.key.eq_ignore_ascii_case(key))
        {
            var.value.clone_from(value);
            var.source = "action".into();
            var.kind = EnvKind::Text;
        } else {
            values.push(RunValue {
                key: key.clone(),
                value: value.clone(),
                secret: false,
                source: "action".into(),
                kind: EnvKind::Text,
            });
        }
    }
    for var in values.iter_mut().filter(|var| var.kind.is_text()) {
        var.value = if var.secret {
            SECRET_MASK.into()
        } else {
            mask(&var.value)
        };
    }
    let mut deployer: Vec<_> = env
        .iter()
        .filter(|(key, _)| key.starts_with("DEPLOYER_") && *key != ENV_FILE)
        .collect();
    deployer.sort();
    values.extend(deployer.into_iter().map(|(key, value)| RunValue {
        key: key.clone(),
        value: mask(value),
        secret: false,
        source: "deployer".into(),
        kind: EnvKind::Text,
    }));
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_persistent_reconcilia_com_o_banco() {
        let var = |key: &str, value: &str, secret, persistent| EnvVar {
            key: key.into(),
            value: value.into(),
            secret,
            persistent,
            ..Default::default()
        };
        let snapshot = [
            var("TOKEN", "a", false, true),
            var("SENHA", "s", true, true),
            var("CONTADOR", "1", false, true),
            var("PLAIN", "copia", false, false),
            var("NOVA", "x", false, false),
        ];
        let current = [
            var("ORFA", "so-no-banco", false, true),
            var("PLAIN", "banco", false, false),
            EnvVar {
                persist_rev: 4,
                persisted_at: Some("2026-01-02T03:04:05-03:00".into()),
                ..var("TOKEN", "b", true, true)
            },
            var("SENHA", "t", false, true),
            var("CONTADOR", "2", false, false),
            var("nova", "y", false, true),
        ];
        let refreshed = refresh_persistent(&snapshot, &current);
        assert_eq!(
            refreshed.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            ["TOKEN", "SENHA", "CONTADOR", "PLAIN", "NOVA"]
        );
        // Valor, sigilo e versao do banco.
        assert_eq!(refreshed[0], current[2]);
        assert_eq!(
            (
                refreshed[0].value.as_str(),
                refreshed[0].secret,
                refreshed[0].persist_rev
            ),
            ("b", true, 4)
        );
        // Sigilo nunca baixa.
        assert_eq!(
            (refreshed[1].value.as_str(), refreshed[1].secret),
            ("t", true)
        );
        // Desmarcada no banco: o run nao grava.
        assert_eq!(refreshed[2], current[4]);
        assert!(!refreshed[2].persistent);
        // Comum nos dois lados: fica a copia.
        assert_eq!(refreshed[3], snapshot[3]);
        // Chave com outra grafia nao casa (mesma chave exata).
        assert_eq!(refreshed[4], snapshot[4]);
    }

    #[test]
    fn nome_do_arquivo_da_variavel() {
        let mut used = HashSet::new();
        for (key, name) in [
            ("SERVER-PASS", "SERVER_PASS"),
            ("A-B", "A_B"),
            ("A_B", "A_B_2"),
            ("a_b", "a_b_3"),
            ("con", "con_"),
            ("COM1", "COM1_"),
            ("lpt0", "lpt0_"),
        ] {
            assert_eq!(var_file_name(key, &mut used), name);
        }
        assert_eq!(var_file_name(&"A".repeat(100), &mut used).len(), 64);
    }

    #[test]
    fn grava_arquivo_com_permissao() {
        let dir = EnvDir::new(1).unwrap();
        let root = dir.0.clone();
        for (name, mode) in [("CONFIG", 0o600), ("KEY", 0o400)] {
            let path = dir.var_file(name, b"conteudo\n", mode).unwrap();
            assert!(path.is_absolute());
            assert_eq!(std::fs::read(&path).unwrap(), b"conteudo\n");
            assert!(dir.var_file(name, b"outro", mode).is_err());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, mode);
                assert_eq!(
                    path.parent()
                        .unwrap()
                        .metadata()
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700
                );
            }
        }
        drop(dir);
        assert!(!root.exists());
    }

    #[test]
    fn valores_mostram_caminho_de_arquivo_secreto() {
        let configured = [RunValue {
            key: "CONFIG".into(),
            secret: true,
            kind: EnvKind::File,
            value: "vars/CONFIG".into(),
            source: "pipeline".into(),
        }];
        let env = HashMap::new();
        assert_eq!(run_values(&configured, &env, &[], &[]), configured);
        let vars = [("config".into(), "texto novo".into())];
        let values = run_values(&configured, &env, &vars, &[]);
        assert_eq!(values[0].kind, EnvKind::Text);
        assert_eq!(values[0].value, SECRET_MASK);
    }

    #[test]
    fn variavel_efetiva_texto_nao_vira_arquivo() {
        let dir = EnvDir::new(1).unwrap();
        let global = [EnvVar {
            key: "CONFIG".into(),
            kind: EnvKind::File,
            ..Default::default()
        }];
        let pipeline = [EnvVar {
            key: "config".into(),
            value: "texto".into(),
            ..Default::default()
        }];
        let mut configured = configured_values(&global, &[], &pipeline, &[]);
        write_var_files(&dir, &global, &[], &pipeline, &mut configured).unwrap();
        assert_eq!(configured[0].value, "texto");
        assert!(!dir.0.join("vars").exists());
    }

    #[test]
    fn preserva_conteudo_de_arquivo_e_chave_vazia() {
        let dir = EnvDir::new(1).unwrap();
        let pipeline = [
            EnvVar {
                key: "CONFIG".into(),
                value: "linha\r\n  ".into(),
                kind: EnvKind::File,
                ..Default::default()
            },
            EnvVar {
                key: "KEY".into(),
                secret: true,
                kind: EnvKind::SshKey,
                ..Default::default()
            },
        ];
        let overrides = [RunVar {
            key: "config".into(),
            value: "override".into(),
        }];
        let mut configured = configured_values(&[], &[], &pipeline, &overrides);
        write_var_files(&dir, &[], &[], &pipeline, &mut configured).unwrap();
        assert_eq!(std::fs::read(&configured[0].value).unwrap(), b"linha\r\n  ");
        assert!(std::fs::read(&configured[1].value).unwrap().is_empty());
    }

    #[test]
    fn ignora_variaveis_e_valores_acima_dos_limites() {
        use std::fmt::Write;

        let mut input = format!("GRANDE={}\n", "x".repeat(VALUE_LIMIT + 1));
        writeln!(input, "EXATO={}", "x".repeat(VALUE_LIMIT)).unwrap();
        for index in 1..=VAR_LIMIT {
            writeln!(input, "V{index}=ok").unwrap();
        }
        let parsed = parse_env_file(input.as_bytes(), &|_| false);
        assert_eq!(parsed.values_over_limit, 1);
        assert_eq!(parsed.vars_over_limit, 1);
        assert_eq!(parsed.vars.len(), VAR_LIMIT);
        assert_eq!(parsed.vars[0].1.len(), VALUE_LIMIT);
        assert_eq!(parsed.vars.last().unwrap().0, "V199");
    }

    #[test]
    fn ignora_excedente_do_arquivo_e_linha_parcial() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("step.env");
        let prefix = "OK=sim\n";
        let input = format!("{prefix}PARCIAL={}\nFORA=1\n", "x".repeat(FILE_LIMIT));
        std::fs::write(&path, input.as_bytes()).unwrap();
        let parsed = read_env_file(&path, &|_| false).unwrap();
        assert!(parsed.file_truncated);
        assert_eq!(parsed.vars, vec![("OK".into(), "sim".into())]);

        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(input.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        std::fs::write(&path, utf16).unwrap();
        assert_eq!(read_env_file(&path, &|_| false).unwrap(), parsed);
    }

    #[test]
    fn le_arquivo_de_variaveis() {
        let parsed = parse_env_file(
            "\u{feff}# comentario\r\nVERSAO=1.2.3\r\n\r\n  _X = a=b \r\nDEPLOYER_STATUS=ok\r\n1A=x\r\nsem igual\r\nVERSAO=2\n"
                .as_bytes(),
            &|_| false,
        );
        assert_eq!(
            parsed,
            EnvFile {
                vars: vec![
                    ("VERSAO".into(), "1.2.3".into()),
                    ("_X".into(), "a=b".into()),
                    ("VERSAO".into(), "2".into())
                ],
                reserved: vec!["DEPLOYER_STATUS".into()],
                invalid: 2,
                ..EnvFile::default()
            }
        );
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("A=b\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(
            parse_env_file(&utf16, &|_| false).vars,
            vec![("A".to_owned(), "b".to_owned())]
        );
    }

    #[test]
    fn bloqueia_nomes_perigosos_sem_cadastro_do_admin() {
        for key in [
            "PATH",
            "path",
            "Ps4",
            "SHELLOPTS",
            "BASH_ENV",
            "ENV",
            "LD_PRELOAD",
            "dyld_insert_libraries",
            "GIT_SSH_COMMAND",
            "GIT_CONFIG_COUNT",
            "NODE_OPTIONS",
            "npm_config_script_shell",
            "PERL5OPT",
            "PYTHONPATH",
            "RUBYOPT",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
            "DOTNET_STARTUP_HOOKS",
            "COMPlus_EnableDiagnostics",
            "CORECLR_PROFILER_PATH",
            "PHPRC",
            "ComSpec",
            "PSModulePath",
        ] {
            assert!(blocked_key(key), "{key}");
        }
        for key in [
            "VERSAO",
            "ENVIRONMENT",
            "APP_ENV",
            "PATH_APP",
            "MY_PATH",
            "GITHUB_SHA",
            "LDAP_HOST",
            "NODE_ENV",
        ] {
            assert!(!blocked_key(key), "{key}");
        }

        let input = "VERSAO=1\nPATH=/tmp/x\nld_preload=/tmp/x.so\nGIT_SSH_COMMAND=evil\nNODE_OPTIONS=--require x\n";
        let parsed = parse_env_file(input.as_bytes(), &|_| false);
        assert_eq!(parsed.vars, vec![("VERSAO".into(), "1".into())]);
        assert_eq!(
            parsed.blocked,
            ["PATH", "ld_preload", "GIT_SSH_COMMAND", "NODE_OPTIONS"]
        );
        // Variavel cadastrada pelo admin (qualquer escopo) passa.
        let parsed = parse_env_file(input.as_bytes(), &|key| {
            key.eq_ignore_ascii_case("node_options")
        });
        assert_eq!(parsed.blocked, ["PATH", "ld_preload", "GIT_SSH_COMMAND"]);
        assert_eq!(
            parsed.vars,
            vec![
                ("VERSAO".into(), "1".into()),
                ("NODE_OPTIONS".into(), "--require x".into())
            ]
        );
    }
}
