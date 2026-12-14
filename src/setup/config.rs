use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub(crate) const MASK: &str = "********";
const DEFAULT_ADDR: &str = "0.0.0.0:8099";
static CONFIG_WRITE: Mutex<()> = Mutex::new(());
static ORIGINAL_PATH: OnceLock<OsString> = OnceLock::new();

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct FileConfig {
    pub addr: Option<String>,
    pub public_url: Option<String>,
    pub token: Option<String>,
    pub extra_path: Option<Vec<String>>,
    pub trusted_proxies: Option<Vec<String>>,
    /// Repositorio `dono/nome` das releases do atualizador (update/); ausente = padrao.
    pub update_repo: Option<String>,
    /// Token do GitHub para ler releases de repositorio privado.
    pub update_token: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Env,
    File,
    Default,
}

#[derive(Serialize)]
pub(crate) struct Setting<T> {
    pub value: T,
    pub source: Source,
}

#[derive(Serialize)]
pub(crate) struct Effective {
    pub addr: Setting<String>,
    pub public_url: Setting<String>,
    pub token: Setting<String>,
    pub extra_path: Setting<Vec<String>>,
    /// IPs ou faixas CIDR dos proxies reversos cujo `X-Forwarded-For` e aceito.
    pub trusted_proxies: Setting<Vec<String>>,
}

impl Default for Effective {
    fn default() -> Self {
        resolve(&FileConfig::default(), &|_| None)
    }
}

impl Effective {
    pub(super) fn same_values(&self, other: &Self) -> bool {
        self.addr.value == other.addr.value
            && self.public_url.value == other.public_url.value
            && self.token.value == other.token.value
            && self.extra_path.value == other.extra_path.value
            && self.trusted_proxies.value == other.trusted_proxies.value
    }

    pub(super) fn mask_secrets(&mut self) {
        if !self.token.value.is_empty() {
            self.token.value = MASK.into();
        }
    }
}

fn setting<T>(env: Option<T>, file: Option<T>, default: T) -> Setting<T> {
    let (value, source) = match (env, file) {
        (Some(value), _) => (value, Source::Env),
        (None, Some(value)) => (value, Source::File),
        (None, None) => (default, Source::Default),
    };
    Setting { value, source }
}

/// Endereco base sem o `#/...` das rotas da interface nem barra no fim: quem copia da barra do
/// navegador traz `http://host:8099/#/`, e os links (`/#/runs/1`, `/hooks/<chave>`) quebrariam.
pub(crate) fn normalize_public_url(url: &str) -> String {
    let url = url.split('#').next().unwrap_or_default().trim();
    url.trim_end_matches('/').to_owned()
}

pub(crate) fn resolve(file: &FileConfig, env: &dyn Fn(&str) -> Option<String>) -> Effective {
    let env = |key| env(key).filter(|value| !value.is_empty());
    Effective {
        addr: setting(env("DEPLOYER_ADDR"), file.addr.clone(), DEFAULT_ADDR.into()),
        public_url: setting(
            env("DEPLOYER_PUBLIC_URL").map(|url| normalize_public_url(&url)),
            file.public_url.as_deref().map(normalize_public_url),
            String::new(),
        ),
        token: setting(env("DEPLOYER_TOKEN"), file.token.clone(), String::new()),
        extra_path: setting(None, file.extra_path.clone(), Vec::new()),
        trusted_proxies: setting(
            env("DEPLOYER_TRUSTED_PROXIES").map(|list| split_list(&list)),
            file.trusted_proxies.clone(),
            Vec::new(),
        ),
    }
}

/// Lista separada por virgula (variavel de ambiente), sem espacos nem itens vazios.
fn split_list(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

pub(crate) fn data_dir(
    mut args: impl Iterator<Item = OsString>,
    env: Option<OsString>,
) -> Result<PathBuf> {
    let mut data = env
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "data".into());
    while let Some(arg) = args.next() {
        anyhow::ensure!(
            arg == "--data",
            "argumento desconhecido: {}",
            arg.to_string_lossy()
        );
        data = args
            .next()
            .filter(|dir| !dir.is_empty() && dir != "--data")
            .context("--data exige um diretorio")?;
    }
    Ok(std::path::absolute(data)?)
}

pub(crate) fn remember_original_path(path: OsString) -> &'static OsStr {
    ORIGINAL_PATH.get_or_init(|| path)
}

pub(super) fn original_path() -> OsString {
    ORIGINAL_PATH
        .get()
        .cloned()
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default()
}

pub(crate) fn config_path(data: &Path) -> PathBuf {
    data.join("config.json")
}

pub(crate) fn load(data: &Path) -> Result<FileConfig> {
    let path = config_path(data);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FileConfig::default()),
        Err(error) => return Err(error).with_context(|| format!("lendo {}", path.display())),
    };
    serde_json::from_slice(&bytes).map_err(|error| {
        anyhow!(
            "configuracao invalida em {} (linha {}, coluna {})",
            path.display(),
            error.line(),
            error.column(),
        )
    })
}

pub(crate) fn update<E>(
    data: &Path,
    edit: impl FnOnce(FileConfig) -> Result<FileConfig, E>,
) -> Result<FileConfig, E>
where
    E: From<anyhow::Error>,
{
    let _guard = CONFIG_WRITE
        .lock()
        .map_err(|_| anyhow!("falha ao obter lock da configuracao"))?;
    let file = edit(load(data)?)?;
    let bytes = serde_json::to_vec_pretty(&file).map_err(anyhow::Error::from)?;
    write_private(&config_path(data), &bytes)?;
    Ok(file)
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let write = || -> Result<()> {
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("gerando nome temporario: {error}"))?;
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.tmp", hex::encode(random)));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut tmp = options.open(&name)?;
        let result = tmp.write_all(bytes).and_then(|()| tmp.sync_all());
        drop(tmp);
        let result = result.and_then(|()| fs::rename(&name, path));
        if result.is_err() {
            let _ = fs::remove_file(&name);
        }
        Ok(result?)
    };
    write().with_context(|| format!("gravando {}", path.display()))?;
    #[cfg(windows)]
    restrict_acl(path, false);
    Ok(())
}

/// Cria a pasta de dados e deixa so o usuario do processo entrar nela (0700 no Unix; no Windows,
/// ACL sem heranca para o usuario, SYSTEM e Administradores, herdada pelos arquivos novos).
/// Ela guarda o banco com senhas de integracao, chaves SSH e variaveis secretas em texto puro.
pub(crate) fn secure_data_dir(data: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(data)
            .with_context(|| format!("criando {}", data.display()))?;
        restrict_mode(data, 0o700);
    }
    #[cfg(not(unix))]
    fs::create_dir_all(data).with_context(|| format!("criando {}", data.display()))?;
    #[cfg(windows)]
    restrict_acl(data, true);
    Ok(())
}

/// Banco e arquivos auxiliares do SQLite (-wal, -shm, -journal) so para o usuario do processo
/// (0600). No Windows eles herdam a ACL da pasta de dados.
pub(crate) fn secure_db_files(db: &Path) {
    #[cfg(unix)]
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut path = db.as_os_str().to_owned();
        path.push(suffix);
        restrict_mode(Path::new(&path), 0o600);
    }
    #[cfg(not(unix))]
    let _ = db;
}

/// Tira as permissoes alem de `mode` e avisa no log quando estavam mais abertas.
#[cfg(unix)]
fn restrict_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let current = match fs::metadata(path) {
        Ok(metadata) => metadata.permissions().mode() & 0o7777,
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Falha ao ler as permissões");
            return;
        }
    };
    if current & !mode == 0 {
        return;
    }
    match fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        Ok(()) => tracing::warn!(
            path = %path.display(),
            "Permissões {current:o} abertas demais; ajustadas para {mode:o}"
        ),
        Err(error) => tracing::warn!(
            path = %path.display(),
            %error,
            "Permissões {current:o} abertas demais e não foi possível ajustar para {mode:o}"
        ),
    }
}

/// ACL so para o usuario do processo, SYSTEM e Administradores, sem heranca da pasta acima.
/// Em pasta (`inherit`), as permissoes passam para os arquivos que estao e que forem criados nela.
#[cfg(windows)]
fn restrict_acl(path: &Path, inherit: bool) {
    use std::os::windows::process::CommandExt;

    // O ambiente pode identificar uma conta diferente da que executa o processo.
    let identity = std::process::Command::new(super::tools::windows_whoami())
        .creation_flags(0x08000000)
        .args(["/user", "/fo", "csv", "/nh"])
        .output();
    let sid = identity
        .as_ref()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout));
    let sid = sid.as_deref().and_then(super::tools::windows_user_sid);
    let Some(sid) = sid else {
        tracing::warn!(path = %path.display(), "SID do usuário indisponível para ajustar a ACL");
        return;
    };
    let rights = if inherit { "(OI)(CI)F" } else { "F" };
    let result = std::process::Command::new(super::tools::windows_icacls())
        .creation_flags(0x08000000)
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .args(["S-1-5-18", "S-1-5-32-544", sid].map(|sid| format!("*{sid}:{rights}")))
        .output();
    match result {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            tracing::warn!(path = %path.display(), status = %output.status, "Falha do icacls")
        }
        Err(error) => tracing::warn!(path = %path.display(), %error, "Falha ao executar icacls"),
    }
}
