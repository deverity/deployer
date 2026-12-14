//! Atualizacao do proprio deployer pelas releases do GitHub, com volta para a versao anterior.
//!
//! PROCESSOS: o `deployer` iniciado pelo servico (ou no console) e um supervisor pequeno
//! (supervisor.rs) que roda o servidor num processo filho, o mesmo executavel com a variavel
//! `DEPLOYER_WORKER`. Instalar ou voltar troca o binario no disco e encerra o filho com
//! `supervisor::RESTART_CODE`; o supervisor sobe o executavel de novo, agora a versao nova. Se a
//! versao nova cair antes de ficar `COMMIT_AFTER` no ar, o supervisor poe a anterior de volta e
//! restaura o banco de antes da troca (volta automatica).
//!
//! RELEASE (publicada pelo mantenedor, veja o README): tag `vX.Y.Z` com o binario de cada
//! plataforma (`asset_name`), `SHA256SUMS` e `SHA256SUMS.minisig`. A assinatura minisign do
//! SHA256SUMS precisa do comentario confiavel `deployer vX.Y.Z` e da chave publica embutida no
//! build (minisign.pub na raiz do repositorio, lida pelo build.rs). Sem a chave, nada e instalado.
//!
//! ARQUIVOS:
//! - `<dados>/updates/state.json`     troca pendente, versao anterior e historico (install.rs)
//! - `<dados>/updates/download/`      downloads em andamento
//! - `<dados>/updates/backups/<nome>/` copia do banco e do config.json antes de cada troca
//! - `<pasta do executavel>/<nome>.prev[.exe]` binario da versao anterior (volta manual/automatica)

pub(crate) mod api;
mod github;
pub(crate) mod install;
pub(crate) mod supervisor;
mod verify;

#[cfg(test)]
mod tests;

use crate::infra::db::Db;
use crate::infra::http::ApiError;
use crate::infra::now;
use crate::runs::runner::Runner;
use crate::setup::config::{self, FileConfig, MASK, Setting, Source};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::http::StatusCode;
use github::Release;
use install::{Entry, EntryKind, Kind, Layout, State};
use serde::Serialize;
use std::cmp::Ordering;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const DEFAULT_REPO: &str = "deverity/deployer";
const GITHUB_API: &str = "https://api.github.com";
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(12 * 3600);
/// A versao nova so vira definitiva depois deste tempo no ar; antes disso, se cair, o supervisor
/// volta para a anterior.
pub(crate) const COMMIT_AFTER: Duration = Duration::from_secs(30);
/// Tempo entre "reiniciando" aparecer na interface e o processo sair.
const RESTART_DELAY: Duration = Duration::from_millis(1500);

/// Versao `X.Y.Z` com pre-release opcional (`-rc.1`); metadados de build (`+...`) sao ignorados.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

impl Version {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_owned())),
            Some(_) => return None,
            None => (text, None),
        };
        let mut parts = core.split('.');
        let mut number = || -> Option<u64> {
            let part = parts.next()?;
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())?
        };
        let version = Version {
            major: number()?,
            minor: number()?,
            patch: number()?,
            pre,
        };
        parts.next().is_none().then_some(version)
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// Nome do binario desta plataforma nas releases (o mesmo do build-release.bat).
pub(crate) fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("deployer-windows-x64.exe"),
        ("linux", "x86_64") => Some("deployer-linux-x64"),
        _ => None,
    }
}

fn platform() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{}-{arch}", std::env::consts::OS)
}

/// Repositorio e token efetivos (variavel de ambiente > config.json > padrao).
pub(crate) struct Settings {
    pub repo: Setting<String>,
    pub token: Setting<String>,
}

pub(crate) fn settings(file: &FileConfig, env: &dyn Fn(&str) -> Option<String>) -> Settings {
    let pick = |key: &str, file: &Option<String>, default: &str| {
        let env = env(key).map(|value| value.trim().to_owned());
        let file = file.as_deref().map(str::trim);
        match (
            env.filter(|v| !v.is_empty()),
            file.filter(|v| !v.is_empty()),
        ) {
            (Some(value), _) => Setting {
                value,
                source: Source::Env,
            },
            (None, Some(value)) => Setting {
                value: value.to_owned(),
                source: Source::File,
            },
            (None, None) => Setting {
                value: default.to_owned(),
                source: Source::Default,
            },
        }
    };
    Settings {
        repo: pick("DEPLOYER_UPDATE_REPO", &file.update_repo, DEFAULT_REPO),
        token: pick("DEPLOYER_UPDATE_TOKEN", &file.update_token, ""),
    }
}

/// `dono/nome` como o GitHub aceita (letras, numeros, `-`, `_` e `.`).
pub(crate) fn valid_repo(repo: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JobKind {
    Install,
    Rollback,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Downloading,
    Verifying,
    Backup,
    Restarting,
    Failed,
}

/// Instalacao ou volta em andamento (ou a ultima que falhou) neste processo.
#[derive(Clone, Serialize)]
pub(crate) struct Job {
    kind: JobKind,
    version: String,
    phase: Phase,
    downloaded: u64,
    total: Option<u64>,
    error: Option<String>,
    started_at: String,
}

#[derive(Serialize)]
pub(crate) struct PreviousInfo {
    version: String,
    since: String,
    backup_at: Option<String>,
}

/// Resposta de GET /api/update (contrato em ui/src/api/types.ts, `UpdateInfo`).
#[derive(Serialize)]
pub(crate) struct Info {
    current: String,
    platform: String,
    process_started_at: String,
    asset: Option<&'static str>,
    repo: Setting<String>,
    token: Setting<String>,
    checked_at: Option<String>,
    check_error: Option<String>,
    checking: bool,
    latest: Option<String>,
    update_available: bool,
    releases: Vec<Release>,
    blockers: Vec<String>,
    active_runs: usize,
    job: Option<Job>,
    previous: Option<PreviousInfo>,
    history: Vec<Entry>,
}

#[derive(Default)]
struct Live {
    checked_at: Option<String>,
    check_error: Option<String>,
    checking: bool,
    releases: Vec<Release>,
    job: Option<Job>,
}

impl Live {
    fn busy(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.phase != Phase::Failed)
    }
}

type Probe = dyn Fn(&Path) -> Result<String> + Send + Sync;

/// O que muda entre o processo real e os testes.
pub(crate) struct Options {
    pub data: PathBuf,
    /// Executavel em uso, informado pelo supervisor. None = sem supervisor: nao instala nem volta.
    pub exe: Option<PathBuf>,
    pub db: Db,
    pub runner: Runner,
    pub current: String,
    pub api: String,
    pub key: Option<minisign_verify::PublicKey>,
    pub asset: Option<&'static str>,
    pub env: fn(&str) -> Option<String>,
    /// Encerra o processo para o supervisor subir o binario novo.
    pub restart: Box<dyn Fn() + Send + Sync>,
    /// Versao informada pelo binario baixado (`<binario> --version`).
    pub probe: Box<Probe>,
}

struct Inner {
    data: PathBuf,
    layout: Option<Layout>,
    db: Db,
    runner: Runner,
    current: Version,
    api: String,
    key: Option<minisign_verify::PublicKey>,
    asset: Option<&'static str>,
    env: fn(&str) -> Option<String>,
    restart: Box<dyn Fn() + Send + Sync>,
    probe: Box<Probe>,
    http: reqwest::Client,
    started_at: String,
    live: Mutex<Live>,
    /// Uma consulta ao GitHub por vez; quem chega junto espera e reaproveita o resultado.
    checking: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
pub(crate) struct Updater(Arc<Inner>);

impl Updater {
    /// Atualizador do processo real (servidor rodando sob o supervisor, ou sem ele).
    pub(crate) fn for_process(data: PathBuf, exe: Option<PathBuf>, db: Db, runner: Runner) -> Self {
        Self::new(Options {
            data,
            exe,
            db,
            runner,
            current: VERSION.to_owned(),
            // GitHub Enterprise: https://<servidor>/api/v3
            api: config::process_env("DEPLOYER_UPDATE_API")
                .filter(|api| !api.trim().is_empty())
                .unwrap_or_else(|| GITHUB_API.to_owned()),
            key: verify::embedded_key(),
            asset: asset_name(),
            env: config::process_env,
            restart: Box::new(|| {
                tracing::warn!("Reiniciando para trocar de versão");
                std::process::exit(supervisor::RESTART_CODE)
            }),
            probe: Box::new(supervisor::probe_version),
        })
    }

    pub(crate) fn new(options: Options) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(format!("deployer/{}", options.current))
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .expect("Falha ao criar cliente HTTP");
        let current = Version::parse(&options.current)
            .unwrap_or_else(|| panic!("versao invalida: {}", options.current));
        Updater(Arc::new(Inner {
            layout: options.exe.map(|exe| Layout::new(&options.data, &exe)),
            data: options.data,
            db: options.db,
            runner: options.runner,
            current,
            api: options.api.trim_end_matches('/').to_owned(),
            key: options.key,
            asset: options.asset,
            env: options.env,
            restart: options.restart,
            probe: options.probe,
            http,
            started_at: now(),
            live: Mutex::default(),
            checking: tokio::sync::Mutex::new(()),
        }))
    }

    fn settings(&self) -> Result<Settings> {
        Ok(settings(&config::load(&self.0.data)?, &self.0.env))
    }

    fn state(&self) -> State {
        let Some(layout) = &self.0.layout else {
            return State::default();
        };
        State::load(layout).unwrap_or_else(|error| {
            tracing::warn!("Estado das atualizações ilegível: {error:#}");
            State::default()
        })
    }

    /// No inicio do servidor: registra a volta manual que acabou de subir, descarta pendencias
    /// de outra versao e limpa sobras de trocas anteriores.
    pub(crate) fn boot(&self) {
        let Some(layout) = &self.0.layout else {
            return;
        };
        layout.cleanup();
        let mut state = match State::load(layout) {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!("Estado das atualizações ilegível: {error:#}");
                return;
            }
        };
        let Some(pending) = state.pending.clone() else {
            return;
        };
        let current = self.0.current.to_string();
        let entry = if pending.to != current {
            Entry::new(
                pending.kind.into(),
                &pending.from,
                &pending.to,
                false,
                Some(format!(
                    "Subiu a versão {current} em vez da {} esperada.",
                    pending.to
                )),
            )
        } else if pending.kind == Kind::Rollback {
            Entry::new(
                EntryKind::Rollback,
                &pending.from,
                &pending.to,
                true,
                pending.db_note(),
            )
        } else {
            // Atualizacao em teste: confirma depois de COMMIT_AFTER no ar (after_bind).
            return;
        };
        state.pending = None;
        state.record(entry);
        if let Err(error) = state.save(layout) {
            tracing::warn!("Falha ao gravar o estado das atualizações: {error:#}");
        }
    }

    /// Depois de abrir a porta: a atualizacao em teste vira definitiva se o servidor seguir no
    /// ar por COMMIT_AFTER. Se cair antes, o supervisor volta para a versao anterior.
    pub(crate) fn after_bind(&self) {
        let pending = self.state().pending;
        let current = self.0.current.to_string();
        if !pending.is_some_and(|p| p.kind == Kind::Update && p.to == current) {
            return;
        }
        let updater = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(COMMIT_AFTER).await;
            if let Err(error) = updater.commit_trial() {
                tracing::warn!("Falha ao confirmar a atualização: {error:#}");
            }
        });
    }

    pub(crate) fn commit_trial(&self) -> Result<()> {
        let layout = self.layout()?;
        let mut state = State::load(layout)?;
        let current = self.0.current.to_string();
        let Some(pending) = state
            .pending
            .take()
            .filter(|p| p.kind == Kind::Update && p.to == current)
        else {
            return Ok(());
        };
        state.record(Entry::new(
            EntryKind::Update,
            &pending.from,
            &pending.to,
            true,
            None,
        ));
        state.save(layout)?;
        tracing::info!("Atualização para a versão {current} confirmada");
        Ok(())
    }

    /// Consulta o GitHub a cada CHECK_EVERY (a primeira um minuto depois de subir).
    pub(crate) fn spawn_checker(&self) {
        let updater = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FIRST_CHECK).await;
            loop {
                if let Err(error) = updater.check().await {
                    tracing::info!("Consulta de atualizações falhou: {error:#}");
                }
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }

    /// Busca as releases agora. O erro tambem fica em `check_error` para a interface.
    pub(crate) async fn check(&self) -> Result<()> {
        let started = now();
        let _turn = self.0.checking.lock().await;
        {
            let mut live = self.0.live.lock().unwrap();
            // Outra consulta terminou enquanto esta esperava a vez: reaproveita.
            if live.checked_at.as_ref().is_some_and(|at| *at >= started) {
                return match &live.check_error {
                    Some(error) => Err(anyhow!("{error}")),
                    None => Ok(()),
                };
            }
            live.checking = true;
        }
        let result = async {
            let settings = self.settings()?;
            github::list(
                &self.0.http,
                &self.0.api,
                &settings.repo.value,
                &settings.token.value,
                self.0.asset,
            )
            .await
        }
        .await;
        let mut live = self.0.live.lock().unwrap();
        live.checking = false;
        live.checked_at = Some(now());
        match result {
            Ok(releases) => {
                live.releases = releases;
                live.check_error = None;
                Ok(())
            }
            Err(error) => {
                live.check_error = Some(format!("{error:#}"));
                Err(error)
            }
        }
    }

    fn layout(&self) -> Result<&Layout> {
        self.0
            .layout
            .as_ref()
            .ok_or_else(|| anyhow!("o deployer está rodando sem o supervisor"))
    }

    /// Motivos que impedem instalar ou voltar agora, em texto para a interface.
    fn blockers(&self, state: &State, active_runs: usize, install: bool) -> Vec<String> {
        let mut blockers = Vec::new();
        match &self.0.layout {
            None => blockers.push(
                "O deployer está rodando sem o supervisor (DEPLOYER_NO_SUPERVISOR). Atualize trocando o executável à mão."
                    .into(),
            ),
            Some(layout) => {
                if let Err(error) = layout.check_writable() {
                    blockers.push(format!(
                        "A conta que roda o deployer não consegue gravar na pasta do executável ({}): {error}.",
                        layout.exe_dir().display()
                    ));
                }
            }
        }
        if install && self.0.key.is_none() {
            blockers.push(
                "Este executável foi gerado sem a chave pública de atualização (minisign.pub). Gere-o com o build-release.bat."
                    .into(),
            );
        }
        if install && self.0.asset.is_none() {
            blockers.push(format!(
                "Não há binário publicado para esta plataforma ({}).",
                platform()
            ));
        }
        if active_runs > 0 {
            blockers.push(if active_runs == 1 {
                "Há 1 execução em andamento. Espere terminar ou cancele.".into()
            } else {
                format!("Há {active_runs} execuções em andamento. Espere terminarem ou cancele.")
            });
        }
        if state.pending.is_some() {
            blockers.push(format!(
                "A versão atual ainda está em teste (até {} s depois de subir).",
                COMMIT_AFTER.as_secs()
            ));
        }
        blockers
    }

    pub(crate) fn info(&self) -> Result<Info> {
        let settings = self.settings()?;
        let state = self.state();
        let active_runs = self.0.runner.active_runs();
        let mut blockers = self.blockers(&state, active_runs, true);
        let live = self.0.live.lock().unwrap();
        if live.busy() {
            blockers.push("Já há uma troca de versão em andamento.".into());
        }
        let latest = live
            .releases
            .iter()
            .filter(|r| r.installable && !r.prerelease)
            .map(|r| &r.parsed)
            .max()
            .cloned();
        let previous = state
            .previous
            .as_ref()
            .zip(self.0.layout.as_ref())
            .filter(|(_, layout)| layout.prev().is_file())
            .map(|(p, _)| PreviousInfo {
                version: p.version.clone(),
                since: p.since.clone(),
                backup_at: p.backup.as_ref().and(p.backup_at.clone()),
            });
        let mut token = settings.token;
        if !token.value.is_empty() {
            token.value = MASK.into();
        }
        Ok(Info {
            current: self.0.current.to_string(),
            platform: platform(),
            process_started_at: self.0.started_at.clone(),
            asset: self.0.asset,
            repo: settings.repo,
            token,
            checked_at: live.checked_at.clone(),
            check_error: live.check_error.clone(),
            checking: live.checking,
            update_available: latest.as_ref().is_some_and(|l| *l > self.0.current),
            latest: latest.map(|l| l.to_string()),
            releases: live.releases.clone(),
            blockers,
            active_runs,
            job: live.job.clone(),
            previous,
            history: state.history.iter().rev().cloned().collect(),
        })
    }

    /// PUT /api/update/settings: repositorio e token (MASK mantem; vazio volta ao padrao/apaga).
    pub(crate) fn save_settings(&self, repo: &str, token: &str) -> Result<(), ApiError> {
        let repo = repo.trim();
        let token = token.trim();
        let current = self.settings()?;
        if current.repo.source == Source::Env && repo != current.repo.value {
            return Err(ApiError::field(
                "repo",
                "definido pela variável de ambiente DEPLOYER_UPDATE_REPO",
            ));
        }
        if current.token.source == Source::Env && token != MASK && token != current.token.value {
            return Err(ApiError::field(
                "token",
                "definido pela variável de ambiente DEPLOYER_UPDATE_TOKEN",
            ));
        }
        if !repo.is_empty() && !valid_repo(repo) {
            return Err(ApiError::field(
                "repo",
                "use o formato dono/repositorio (ex.: deverity/deployer)",
            ));
        }
        if token.len() > 255 || token.chars().any(char::is_whitespace) {
            return Err(ApiError::field("token", "token inválido"));
        }
        config::update(&self.0.data, |mut file| {
            if current.repo.source != Source::Env {
                file.update_repo = (!repo.is_empty() && repo != DEFAULT_REPO).then(|| repo.into());
            }
            if current.token.source != Source::Env && token != MASK {
                file.update_token = (!token.is_empty()).then(|| token.into());
            }
            Ok::<_, ApiError>(file)
        })?;
        // Releases de outro repositorio nao valem mais.
        let mut live = self.0.live.lock().unwrap();
        live.releases.clear();
        live.checked_at = None;
        live.check_error = None;
        Ok(())
    }

    fn conflict(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::CONFLICT, message.into())
    }

    /// Reserva o job (um por vez) depois de conferir os bloqueios.
    fn begin(&self, kind: JobKind, version: &str, install: bool) -> Result<(), ApiError> {
        let state = self.state();
        let blockers = self.blockers(&state, self.0.runner.active_runs(), install);
        let mut live = self.0.live.lock().unwrap();
        if live.busy() {
            return Err(Self::conflict("Já há uma troca de versão em andamento."));
        }
        if let Some(first) = blockers.into_iter().next() {
            return Err(Self::conflict(first));
        }
        live.job = Some(Job {
            kind,
            version: version.to_owned(),
            phase: if install {
                Phase::Downloading
            } else {
                Phase::Backup
            },
            downloaded: 0,
            total: None,
            error: None,
            started_at: now(),
        });
        Ok(())
    }

    fn set_job(&self, edit: impl FnOnce(&mut Job)) {
        if let Some(job) = self.0.live.lock().unwrap().job.as_mut() {
            edit(job);
        }
    }

    fn fail_job(&self, error: &anyhow::Error) {
        tracing::warn!("Troca de versão falhou: {error:#}");
        self.set_job(|job| {
            job.phase = Phase::Failed;
            job.error = Some(format!("{error:#}"));
        });
    }

    /// POST /api/update/install: confere e dispara a instalacao em segundo plano.
    pub(crate) async fn start_install(&self, version: &str) -> Result<(), ApiError> {
        let wanted =
            Version::parse(version).ok_or_else(|| ApiError::field("version", "versão inválida"))?;
        if self.0.live.lock().unwrap().releases.is_empty() {
            // Primeiro acesso depois de subir: a lista ainda nao foi buscada.
            self.check().await.map_err(|error| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!("Não foi possível consultar as releases: {error:#}"),
                )
            })?;
        }
        let release = self
            .0
            .live
            .lock()
            .unwrap()
            .releases
            .iter()
            .find(|r| r.parsed == wanted)
            .cloned()
            .ok_or_else(|| ApiError::field("version", "versão não encontrada nas releases"))?;
        if !release.installable {
            let reason = release.reason.as_deref().unwrap_or("release incompleta");
            return Err(ApiError::field(
                "version",
                format!("não dá para instalar: {reason}"),
            ));
        }
        if wanted == self.0.current {
            return Err(Self::conflict("Esta já é a versão em uso."));
        }
        self.begin(JobKind::Install, &release.version, true)?;
        let updater = self.clone();
        tokio::spawn(async move {
            match updater.install(&release).await {
                Ok(()) => updater.restart().await,
                Err(error) => updater.fail_job(&error),
            }
        });
        Ok(())
    }

    async fn restart(&self) {
        self.set_job(|job| job.phase = Phase::Restarting);
        tokio::time::sleep(RESTART_DELAY).await;
        (self.0.restart)();
    }

    async fn install(&self, release: &Release) -> Result<()> {
        let layout = self.layout()?.clone();
        let key = self
            .0
            .key
            .as_ref()
            .context("executável sem a chave pública de atualização")?;
        let (Some(binary), Some(sums), Some(signature)) =
            (&release.binary, &release.sums, &release.signature)
        else {
            bail!("release sem o binário, o SHA256SUMS ou a assinatura");
        };
        let token = self.settings()?.token.value;
        let http = &self.0.http;

        let sums = github::fetch_small(http, sums, &token).await?;
        let signature = github::fetch_small(http, signature, &token).await?;
        self.set_job(|job| job.phase = Phase::Verifying);
        verify::check_signature(key, &sums, &signature, &release.parsed)?;
        let expected = verify::expected_hash(&sums, &binary.name)?;

        self.set_job(|job| {
            job.phase = Phase::Downloading;
            job.total = Some(binary.size);
        });
        let dir = layout.download_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("criando {}", dir.display()))?;
        let file = dir.join(format!("{}.{}", binary.name, release.version));
        let result = async {
            github::download(http, binary, &token, &file, |downloaded| {
                self.set_job(|job| job.downloaded = downloaded);
            })
            .await?;
            self.set_job(|job| job.phase = Phase::Verifying);
            let actual = {
                let file = file.clone();
                tokio::task::spawn_blocking(move || verify::sha256_file(&file)).await??
            };
            ensure!(
                actual == expected,
                "o binário baixado não confere com o SHA256SUMS assinado"
            );
            layout.stage(&file)
        }
        .await;
        let _ = std::fs::remove_file(&file);
        result?;

        let staged = layout.staged();
        let reported = {
            let updater = self.clone();
            let staged = staged.clone();
            tokio::task::spawn_blocking(move || (updater.0.probe)(&staged)).await?
        };
        let reported = match reported {
            Ok(reported) => reported,
            Err(error) => {
                layout.discard_staged();
                return Err(error.context(
                    "o binário novo não rodou nesta máquina (versões sem o atualizador não podem ser instaladas pelo app)",
                ));
            }
        };
        if Version::parse(&reported).as_ref() != Some(&release.parsed) {
            layout.discard_staged();
            bail!(
                "o binário baixado diz ser a versão {:?}, não a {}",
                reported.trim(),
                release.version
            );
        }

        self.set_job(|job| job.phase = Phase::Backup);
        self.swap(&layout, |state, backup| {
            install::apply_update(
                &layout,
                state,
                &self.0.current.to_string(),
                &release.version,
                backup,
            )
        })
        .inspect_err(|_| layout.discard_staged())
    }

    /// Para as execucoes novas, copia o banco e troca o binario; se algo falhar, libera as
    /// execucoes de novo.
    fn swap(
        &self,
        layout: &Layout,
        apply: impl FnOnce(&mut State, install::Backup) -> Result<()>,
    ) -> Result<()> {
        if let Err(active) = self.0.runner.pause_for_update() {
            bail!(
                "{active} execução(ões) começaram durante o download; tente de novo quando terminarem"
            );
        }
        let result = (|| {
            let mut state = State::load(layout)?;
            ensure!(
                state.pending.is_none(),
                "a versão atual ainda está em teste"
            );
            let backup = install::backup(layout, &self.0.db, &self.0.current.to_string(), &state)?;
            apply(&mut state, backup)
        })();
        if result.is_err() {
            self.0.runner.resume_after_update();
        }
        result
    }

    /// POST /api/update/rollback: volta para o binario anterior guardado.
    pub(crate) fn start_rollback(&self, restore_db: bool) -> Result<(), ApiError> {
        let layout = self.layout()?.clone();
        let state = self.state();
        let previous = state
            .previous
            .clone()
            .filter(|_| layout.prev().is_file())
            .ok_or_else(|| Self::conflict("Não há versão anterior guardada."))?;
        if restore_db && previous.backup.is_none() {
            return Err(Self::conflict(
                "Não há cópia do banco da versão anterior para restaurar.",
            ));
        }
        self.begin(JobKind::Rollback, &previous.version, false)?;
        let updater = self.clone();
        tokio::spawn(async move {
            let result = updater.swap(&layout, |state, backup| {
                install::apply_rollback(
                    &layout,
                    state,
                    &updater.0.current.to_string(),
                    restore_db,
                    backup,
                )
            });
            match result {
                Ok(()) => updater.restart().await,
                Err(error) => updater.fail_job(&error),
            }
        });
        Ok(())
    }
}

impl From<Kind> for EntryKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Update => EntryKind::Update,
            Kind::Rollback => EntryKind::Rollback,
        }
    }
}
