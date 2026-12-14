//! Testes do atualizador: versoes, assinatura, nomes dos binarios e o fluxo completo (instalar,
//! volta automatica, confirmacao, volta manual com o banco) contra um GitHub falso local.

use super::install::{self, EntryKind, Kind, Layout, State};
use super::*;
use crate::infra::events::Events;
use crate::infra::http::{AppState, router};
use axum::Router;
use axum::extract::Path as RoutePath;
use axum::response::IntoResponse;
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2b512, Digest as _};
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const ASSET: &str = "deployer-test";

/// Par de chaves no formato do minisign.
struct Key {
    signing: SigningKey,
    id: [u8; 8],
}

impl Key {
    fn new(seed: u8) -> Self {
        Key {
            signing: SigningKey::from_bytes(&[seed; 32]),
            id: [seed; 8],
        }
    }

    fn public(&self) -> minisign_verify::PublicKey {
        let mut bin = b"Ed".to_vec();
        bin.extend(self.id);
        bin.extend(self.signing.verifying_key().to_bytes());
        minisign_verify::PublicKey::from_base64(&STANDARD.encode(bin)).unwrap()
    }

    /// Como `minisign -S -t <trusted>` (Ed25519 sobre o BLAKE2b-512 do arquivo).
    fn sign(&self, data: &[u8], trusted: &str) -> String {
        let hash = Blake2b512::digest(data);
        let signature = self.signing.sign(&hash[..]).to_bytes();
        let mut bin = b"ED".to_vec();
        bin.extend(self.id);
        bin.extend(signature);
        let global = self
            .signing
            .sign(&[&signature[..], trusted.as_bytes()].concat())
            .to_bytes();
        format!(
            "untrusted comment: teste\n{}\ntrusted comment: {trusted}\n{}\n",
            STANDARD.encode(bin),
            STANDARD.encode(global)
        )
    }
}

type Files = Vec<(String, Vec<u8>)>;

/// Arquivos de uma release: binario, SHA256SUMS de `listed` e a assinatura para `signed_for`.
fn release(key: &Key, binary: &[u8], listed: &[u8], signed_for: &str) -> Files {
    let sums = format!("{}  {ASSET}\n", hex::encode(Sha256::digest(listed)));
    let signature = key.sign(sums.as_bytes(), &format!("deployer v{signed_for}"));
    vec![
        (ASSET.into(), binary.to_vec()),
        ("SHA256SUMS".into(), sums.into_bytes()),
        ("SHA256SUMS.minisig".into(), signature.into_bytes()),
    ]
}

fn good_release(key: &Key, version: &str) -> Files {
    let binary = format!("deployer {version}");
    release(key, binary.as_bytes(), binary.as_bytes(), version)
}

/// GitHub falso: GET /repos/dono/repo/releases e os arquivos em /assets/<tag>/<nome>.
async fn github(releases: Vec<(&str, Files)>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut assets = HashMap::new();
    let mut list = Vec::new();
    for (tag, files) in releases {
        let items: Vec<Value> = files
            .into_iter()
            .map(|(name, bytes)| {
                let item = json!({
                    "name": name,
                    "size": bytes.len(),
                    "url": format!("{base}/assets/{tag}/{name}"),
                });
                assets.insert(format!("{tag}/{name}"), bytes);
                item
            })
            .collect();
        list.push(json!({
            "tag_name": tag,
            "name": format!("Versão {tag}"),
            "body": "- novidade",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-01T10:00:00Z",
            "html_url": format!("{base}/releases/{tag}"),
            "assets": items,
        }));
    }
    list.push(json!({"tag_name": "v9.9.9", "draft": true, "assets": []}));
    list.push(json!({"tag_name": "nightly", "assets": []}));
    let assets = Arc::new(assets);
    let app = Router::new()
        .route(
            "/repos/dono/repo/releases",
            get(move || {
                let list = list.clone();
                async move { axum::Json(Value::Array(list)) }
            }),
        )
        .route(
            "/assets/{tag}/{name}",
            get(move |RoutePath((tag, name)): RoutePath<(String, String)>| {
                let assets = assets.clone();
                async move {
                    match assets.get(&format!("{tag}/{name}")) {
                        Some(bytes) => bytes.clone().into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, server)
}

fn test_env(key: &str) -> Option<String> {
    (key == "DEPLOYER_UPDATE_REPO").then(|| "dono/repo".to_owned())
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// Pasta de dados, executavel falso ("deployer <versao>") e contador de reinicios.
struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    exe: PathBuf,
    restarts: Arc<AtomicUsize>,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("dados");
        let bin = dir.path().join("bin");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("deployer.exe");
        fs::write(&exe, "deployer 0.1.0").unwrap();
        Env {
            _dir: dir,
            data,
            exe,
            restarts: Arc::default(),
        }
    }

    fn layout(&self) -> Layout {
        Layout::new(&self.data, &self.exe)
    }

    fn db(&self) -> Db {
        Db::open(&self.data.join("deployer.db")).unwrap()
    }

    fn options(
        &self,
        db: &Db,
        current: &str,
        api: &str,
        key: Option<minisign_verify::PublicKey>,
    ) -> Options {
        let restarts = self.restarts.clone();
        Options {
            data: self.data.clone(),
            exe: Some(self.exe.clone()),
            db: db.clone(),
            runner: Runner::new(db.clone(), Events::new()),
            current: current.into(),
            api: api.into(),
            key,
            asset: Some(ASSET),
            env: test_env,
            restart: Box::new(move || {
                restarts.fetch_add(1, SeqCst);
            }),
            probe: Box::new(|path| {
                let text = fs::read_to_string(path)?;
                Ok(text.trim().trim_start_matches("deployer ").to_owned())
            }),
        }
    }

    fn updater(&self, db: &Db, current: &str, api: &str, key: &Key) -> Updater {
        Updater::new(self.options(db, current, api, Some(key.public())))
    }

    fn state(&self) -> State {
        State::load(&self.layout()).unwrap()
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn mark(db: &Db, value: &str) {
    db.lock()
        .unwrap()
        .execute(
            "INSERT INTO settings (key, value) VALUES ('marca', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [value],
        )
        .unwrap();
}

fn marker(db: &Db) -> String {
    db.lock()
        .unwrap()
        .query_row(
            "SELECT value FROM settings WHERE key = 'marca'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("tempo esgotado esperando: {what}");
}

/// O processo antigo "sai": a tarefa da troca termina e larga o banco.
async fn process_exit(updater: Updater, db: Db) {
    drop(updater);
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(db);
}

#[test]
fn versao_compara_e_formata() {
    let v = |text| Version::parse(text).unwrap();
    assert_eq!(v("v1.2.3").to_string(), "1.2.3");
    assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
    assert!(v("0.10.0") > v("0.9.9"));
    assert!(v("1.0.0") > v("1.0.0-rc.1"));
    assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
    assert_eq!(v("1.2.3+build.5"), v("1.2.3"));
    for bad in [
        "", "v", "1.2", "1.2.3.4", "a.b.c", "1.2.-3", "1.2.3-", "1..3",
    ] {
        assert!(Version::parse(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn repositorio_valido() {
    assert!(valid_repo("deverity/deployer"));
    assert!(valid_repo("a-b_c.d/x.y"));
    for bad in [
        "", "deployer", "a/b/c", "/b", "a/", "../x", "a/..", "a b/c", "a/c?x",
    ] {
        assert!(!valid_repo(bad), "{bad:?}");
    }
}

#[test]
fn sha256sums_acha_o_arquivo() {
    let hash = "ab".repeat(32);
    let sums = format!(
        "{}  outro\n{hash}  deployer-linux-x64\r\n{} *deployer-windows-x64.exe\n",
        "00".repeat(32),
        hash.to_uppercase()
    );
    let sums = sums.as_bytes();
    assert_eq!(
        verify::expected_hash(sums, "deployer-linux-x64").unwrap(),
        [0xab; 32]
    );
    assert_eq!(
        verify::expected_hash(sums, "deployer-windows-x64.exe").unwrap(),
        [0xab; 32]
    );
    assert!(verify::expected_hash(sums, "deployer").is_err());
    assert!(verify::expected_hash(b"zz  deployer\n", "deployer").is_err());
}

#[test]
fn assinatura_confere_chave_conteudo_e_versao() {
    let key = Key::new(7);
    let v = |text| Version::parse(text).unwrap();
    let sums = b"abc  deployer\n";
    let signature = key.sign(sums, "deployer v1.2.0");
    verify::check_signature(&key.public(), sums, signature.as_bytes(), &v("1.2.0")).unwrap();
    // Conteudo alterado depois de assinado.
    assert!(
        verify::check_signature(
            &key.public(),
            b"abd  deployer\n",
            signature.as_bytes(),
            &v("1.2.0")
        )
        .is_err()
    );
    // Assinado por outra chave.
    assert!(
        verify::check_signature(
            &Key::new(8).public(),
            sums,
            signature.as_bytes(),
            &v("1.2.0")
        )
        .is_err()
    );
    // Release antiga republicada com tag nova.
    let error = verify::check_signature(&key.public(), sums, signature.as_bytes(), &v("1.3.0"))
        .unwrap_err();
    assert!(error.to_string().contains("outra versão"), "{error:#}");
    // Comentario confiavel trocado sem assinar de novo.
    let forged = signature.replace("deployer v1.2.0", "deployer v1.3.0");
    assert!(verify::check_signature(&key.public(), sums, forged.as_bytes(), &v("1.3.0")).is_err());
}

#[test]
fn nomes_ao_lado_do_executavel() {
    let layout = Layout::new(Path::new("dados"), Path::new("bin/deployer.exe"));
    assert_eq!(layout.prev(), Path::new("bin/deployer.prev.exe"));
    assert_eq!(layout.staged(), Path::new("bin/deployer.new.exe"));
    let layout = Layout::new(Path::new("dados"), Path::new("bin/deployer-linux-x64"));
    assert_eq!(layout.prev(), Path::new("bin/deployer-linux-x64.prev"));
}

#[tokio::test]
async fn atualiza_volta_sozinho_confirma_e_volta_com_o_banco() {
    let key = Key::new(3);
    let (api, server) = github(vec![
        ("v0.1.0", good_release(&key, "0.1.0")),
        ("v0.2.0", good_release(&key, "0.2.0")),
    ])
    .await;
    let env = Env::new();
    let db = env.db();
    mark(&db, "antes");
    let updater = env.updater(&db, "0.1.0", &api, &key);
    updater.check().await.unwrap();
    let info = updater.info().unwrap();
    assert_eq!(info.latest.as_deref(), Some("0.2.0"));
    assert!(info.update_available);
    assert!(info.blockers.is_empty(), "{:?}", info.blockers);
    // Rascunho e tag fora do formato ficam de fora; mais nova primeiro.
    let versions: Vec<&str> = info.releases.iter().map(|r| r.version.as_str()).collect();
    assert_eq!(versions, ["0.2.0", "0.1.0"]);
    assert!(info.releases.iter().all(|r| r.installable));
    assert_eq!(
        updater.start_install("0.1.0").await.unwrap_err().0,
        StatusCode::CONFLICT
    );

    // 1. Atualiza para a 0.2.0.
    updater.start_install("v0.2.0").await.unwrap();
    assert_eq!(
        updater.start_install("0.2.0").await.unwrap_err().0,
        StatusCode::CONFLICT
    );
    wait_for("reinicio", || env.restarts.load(SeqCst) == 1).await;
    assert_eq!(read(&env.exe), "deployer 0.2.0");
    assert_eq!(read(&env.layout().prev()), "deployer 0.1.0");
    let state = env.state();
    let pending = state.pending.clone().unwrap();
    assert_eq!(
        (pending.kind, pending.from.as_str(), pending.to.as_str()),
        (Kind::Update, "0.1.0", "0.2.0")
    );
    assert_eq!(state.previous.as_ref().unwrap().version, "0.1.0");
    // O processo antigo nao aceita execucoes ate sair.
    assert_eq!(updater.0.runner.pause_for_update(), Ok(()));
    process_exit(updater, db).await;

    // 2. A 0.2.0 grava no banco e cai antes de confirmar: o supervisor volta para a 0.1.0.
    mark(&env.db(), "gravado pela 0.2.0");
    assert!(install::auto_rollback(&env.layout(), "código 101").unwrap());
    assert_eq!(read(&env.exe), "deployer 0.1.0");
    assert!(!env.layout().prev().exists());
    let db = env.db();
    assert_eq!(marker(&db), "antes");
    let state = env.state();
    assert!(state.pending.is_none() && state.previous.is_none());
    let last = state.history.last().unwrap();
    assert_eq!(last.kind, EntryKind::AutoRollback);
    assert!(last.message.as_deref().unwrap().contains("código 101"));
    // Sem nada pendente, a proxima queda nao mexe em nada.
    assert!(!install::auto_rollback(&env.layout(), "código 1").unwrap());

    // 3. Atualiza de novo; desta vez a 0.2.0 fica no ar e confirma.
    let updater = env.updater(&db, "0.1.0", &api, &key);
    updater.start_install("0.2.0").await.unwrap();
    wait_for("reinicio", || env.restarts.load(SeqCst) == 2).await;
    process_exit(updater, db).await;
    let db = env.db();
    mark(&db, "gravado pela 0.2.0");
    let updater = env.updater(&db, "0.2.0", &api, &key);
    updater.boot();
    assert!(env.state().pending.is_some());
    let blockers = updater.info().unwrap().blockers;
    assert!(
        blockers.iter().any(|b| b.contains("em teste")),
        "{blockers:?}"
    );
    updater.commit_trial().unwrap();
    let state = env.state();
    assert!(state.pending.is_none());
    let last = state.history.last().unwrap();
    assert_eq!(
        (last.kind, last.ok, last.from.as_str(), last.to.as_str()),
        (EntryKind::Update, true, "0.1.0", "0.2.0")
    );
    let info = updater.info().unwrap();
    assert!(info.blockers.is_empty(), "{:?}", info.blockers);
    assert!(!info.update_available);
    let previous = info.previous.unwrap();
    assert_eq!(previous.version, "0.1.0");
    assert!(previous.backup_at.is_some());

    // 4. Volta manual para a 0.1.0 restaurando o banco de antes da atualizacao.
    updater.start_rollback(true).unwrap();
    wait_for("reinicio", || env.restarts.load(SeqCst) == 3).await;
    assert_eq!(read(&env.exe), "deployer 0.1.0");
    assert_eq!(read(&env.layout().prev()), "deployer 0.2.0");
    process_exit(updater, db).await;
    install::before_start(&env.layout()).unwrap();
    let db = env.db();
    assert_eq!(marker(&db), "antes");
    let updater = env.updater(&db, "0.1.0", &api, &key);
    updater.boot();
    let info = updater.info().unwrap();
    assert!(env.state().pending.is_none());
    let last = &info.history[0];
    assert_eq!(
        (last.kind, last.ok, last.from.as_str(), last.to.as_str()),
        (EntryKind::Rollback, true, "0.2.0", "0.1.0")
    );
    assert!(
        last.message
            .as_deref()
            .unwrap()
            .contains("Banco restaurado")
    );
    // A 0.2.0 virou a anterior, com a copia do banco de quando saiu dela.
    assert_eq!(info.previous.unwrap().version, "0.2.0");
    server.abort();
}

#[tokio::test]
async fn release_com_problema_nao_troca_nada() {
    let key = Key::new(3);
    let other = Key::new(4);
    let (api, server) = github(vec![
        ("v0.2.0", good_release(&other, "0.2.0")),
        (
            "v0.3.0",
            release(
                &key,
                b"deployer 0.3.0 adulterado",
                b"deployer 0.3.0",
                "0.3.0",
            ),
        ),
        (
            "v0.4.0",
            release(&key, b"deployer 0.4.0", b"deployer 0.4.0", "0.3.9"),
        ),
        (
            "v0.5.0",
            release(&key, b"deployer 0.6.0", b"deployer 0.6.0", "0.5.0"),
        ),
        (
            "v0.7.0",
            good_release(&key, "0.7.0")
                .into_iter()
                .filter(|(name, _)| name != "SHA256SUMS.minisig")
                .collect(),
        ),
    ])
    .await;
    let env = Env::new();
    let db = env.db();
    let updater = env.updater(&db, "0.1.0", &api, &key);
    updater.check().await.unwrap();
    let info = updater.info().unwrap();
    // Sem assinatura nao entra como instalavel nem como "nova versao".
    let incomplete = info.releases.iter().find(|r| r.version == "0.7.0").unwrap();
    assert!(!incomplete.installable);
    assert!(incomplete.reason.as_deref().unwrap().contains("assinatura"));
    assert_eq!(info.latest.as_deref(), Some("0.5.0"));
    assert_eq!(
        updater.start_install("0.7.0").await.unwrap_err().0,
        StatusCode::BAD_REQUEST
    );

    for (version, expected) in [
        ("0.2.0", "não foi assinada pela chave"),
        ("0.3.0", "não confere com o SHA256SUMS"),
        ("0.4.0", "outra versão"),
        ("0.5.0", "diz ser a versão"),
    ] {
        updater.start_install(version).await.unwrap();
        wait_for(version, || {
            updater
                .info()
                .unwrap()
                .job
                .is_some_and(|job| job.phase == Phase::Failed)
        })
        .await;
        let info = updater.info().unwrap();
        let error = info.job.unwrap().error.unwrap();
        assert!(error.contains(expected), "{version}: {error}");
        // Falha nao trava a proxima tentativa nem deixa nada para tras.
        assert!(info.blockers.is_empty(), "{:?}", info.blockers);
        assert_eq!(read(&env.exe), "deployer 0.1.0");
        assert!(!env.layout().prev().exists());
        assert!(!env.layout().staged().exists());
        assert!(env.state().pending.is_none());
    }
    assert_eq!(env.restarts.load(SeqCst), 0);
    assert_eq!(updater.0.runner.pause_for_update(), Ok(()));
    server.abort();
}

#[tokio::test]
async fn sem_chave_ou_sem_supervisor_nao_instala() {
    let env = Env::new();
    let db = env.db();
    let updater = Updater::new(env.options(&db, "0.1.0", "http://127.0.0.1:9", None));
    let info = updater.info().unwrap();
    assert!(
        info.blockers.iter().any(|b| b.contains("chave pública")),
        "{:?}",
        info.blockers
    );
    let mut options = env.options(
        &db,
        "0.1.0",
        "http://127.0.0.1:9",
        Some(Key::new(1).public()),
    );
    options.exe = None;
    let updater = Updater::new(options);
    let info = updater.info().unwrap();
    assert!(
        info.blockers.iter().any(|b| b.contains("sem o supervisor")),
        "{:?}",
        info.blockers
    );
    assert_eq!(
        updater.start_rollback(false).unwrap_err().0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[tokio::test]
async fn rotas_exigem_admin_e_salvam_a_origem() {
    let env = Env::new();
    let db = env.db();
    let mut options = env.options(
        &db,
        "0.1.0",
        "http://127.0.0.1:9",
        Some(Key::new(1).public()),
    );
    options.env = no_env;
    let updater = Updater::new(options);
    let events = Events::new();
    let app = router(AppState {
        runner: Runner::new(db.clone(), events.clone()),
        db: db.clone(),
        events,
        token: Some("segredo".into()),
        data_dir: env.data.clone(),
        setup_code: None,
        running: Default::default(),
    })
    .layer(axum::Extension(updater));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/update", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let http = reqwest::Client::new();
    let anonymous = http.get(&base).send().await.unwrap();
    assert_eq!(anonymous.status(), 401);

    let call = |method: reqwest::Method, path: &str, body: Option<Value>| {
        let mut request = http
            .request(method, format!("{base}{path}"))
            .bearer_auth("segredo");
        if let Some(body) = body {
            request = request.json(&body);
        }
        async move {
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status, response.json::<Value>().await.unwrap())
        }
    };
    let (status, body) = call(reqwest::Method::GET, "", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["current"], "0.1.0");
    assert_eq!(
        body["repo"],
        json!({"value": DEFAULT_REPO, "source": "default"})
    );
    assert_eq!(body["token"], json!({"value": "", "source": "default"}));

    let settings = |repo: &str, token: &str| Some(json!({"repo": repo, "token": token}));
    let (status, body) = call(reqwest::Method::PUT, "/settings", settings("invalido", "")).await;
    assert_eq!((status, body["field"].as_str()), (400, Some("repo")));
    let (status, body) = call(
        reqwest::Method::PUT,
        "/settings",
        settings("outro/repo", "ghp_abc"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        body["repo"],
        json!({"value": "outro/repo", "source": "file"})
    );
    assert_eq!(body["token"], json!({"value": MASK, "source": "file"}));
    // Mascara mantem o token salvo.
    call(
        reqwest::Method::PUT,
        "/settings",
        settings("outro/repo", MASK),
    )
    .await;
    let file = config::load(&env.data).unwrap();
    assert_eq!(file.update_token.as_deref(), Some("ghp_abc"));
    // Vazio volta ao padrao e apaga o token.
    let (_, body) = call(reqwest::Method::PUT, "/settings", settings("", "")).await;
    assert_eq!(body["repo"]["source"], "default");
    let file = config::load(&env.data).unwrap();
    assert!(file.update_repo.is_none() && file.update_token.is_none());

    let (status, body) = call(
        reqwest::Method::POST,
        "/rollback",
        Some(json!({"restore_db": false})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    server.abort();
}
