use super::{boot_code, code_path, config::*};
use crate::infra::{
    db::Db,
    events::Events,
    http::{AppState, router},
};
use crate::runs::runner::Runner;
use crate::users::{Role, UserInput, password::token_hash};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[cfg(windows)]
#[test]
fn arquivos_privados_continuam_legiveis() {
    let temp = tempfile::tempdir().unwrap();
    for path in [config_path(temp.path()), code_path(temp.path())] {
        write_private(&path, b"teste").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"teste");
    }
}

#[cfg(unix)]
#[test]
fn pasta_de_dados_e_banco_ficam_privados() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let temp = tempfile::tempdir().unwrap();
    let nova = temp.path().join("nova").join("data");
    secure_data_dir(&nova).unwrap();
    assert_eq!(mode(&nova), 0o700);

    let aberta = temp.path().join("aberta");
    fs::create_dir(&aberta).unwrap();
    fs::set_permissions(&aberta, fs::Permissions::from_mode(0o755)).unwrap();
    secure_data_dir(&aberta).unwrap();
    assert_eq!(mode(&aberta), 0o700);

    let db = aberta.join("deployer.db");
    for name in ["deployer.db", "deployer.db-wal", "deployer.db-shm"] {
        let path = aberta.join(name);
        fs::write(&path, "x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let fechado = aberta.join("deployer.db-journal");
    fs::write(&fechado, "x").unwrap();
    fs::set_permissions(&fechado, fs::Permissions::from_mode(0o400)).unwrap();
    secure_db_files(&db);
    for name in ["deployer.db", "deployer.db-wal", "deployer.db-shm"] {
        assert_eq!(mode(&aberta.join(name)), 0o600, "{name}");
    }
    // Mais fechado que 0600 continua como estava; arquivo ausente nao e erro.
    assert_eq!(mode(&fechado), 0o400);
    secure_db_files(&temp.path().join("inexistente.db"));
}

#[cfg(windows)]
#[test]
fn pasta_de_dados_restrita_continua_acessivel_ao_usuario() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let antigo = data.join("deployer.db");
    fs::write(&antigo, "antigo").unwrap();
    secure_data_dir(&data).unwrap();
    secure_data_dir(&data).unwrap();
    // Arquivo que ja existia e arquivo novo (herda a ACL da pasta) seguem legiveis e gravaveis.
    fs::write(&antigo, "atualizado").unwrap();
    assert_eq!(fs::read(&antigo).unwrap(), b"atualizado");
    let novo = data.join("deployer.db-wal");
    fs::write(&novo, "novo").unwrap();
    assert_eq!(fs::read(&novo).unwrap(), b"novo");
    write_private(&config_path(&data), b"{}").unwrap();
    assert_eq!(load(&data).unwrap().addr, None);
    secure_db_files(&antigo);
    secure_data_dir(&temp.path().join("nova").join("data")).unwrap();
}

const CODE: &str = "ABCDEFGH2345";
const ADMIN_BODY: &str = r#"{"username":"admin","name":"Admin","password":"senha-segura"}"#;

#[test]
fn deteccao_respeita_path_registro_e_git_bash() {
    use super::tools::locate;
    let temp = tempfile::tempdir().unwrap();
    let system = temp.path().join("System32");
    let apps = temp.path().join("WindowsApps");
    let process = temp.path().join("process");
    let registry = temp.path().join("registry");
    let known = temp.path().join("Git").join("bin");
    for dir in [&system, &apps, &process, &registry, &known] {
        fs::create_dir_all(dir).unwrap();
    }
    for dir in [&system, &apps, &registry, &known] {
        fs::write(dir.join("bash.exe"), "").unwrap();
    }
    let path = [system.clone(), apps, process.clone()];
    let known = known.join("bash.exe");
    let search = |registry: &[std::path::PathBuf]| {
        locate(
            "bash",
            &path,
            registry,
            Some(known.clone()),
            true,
            Some(&system),
            Path::is_file,
        )
    };
    assert_eq!(
        search(std::slice::from_ref(&registry)),
        Some((known.clone(), true))
    );
    assert_eq!(search(&[]), Some((known.clone(), true)));
    fs::remove_file(&known).unwrap();
    assert_eq!(
        search(std::slice::from_ref(&registry)),
        Some((registry.join("bash.exe"), false))
    );
    fs::write(process.join("bash.exe"), "").unwrap();
    assert_eq!(search(&[registry]), Some((process.join("bash.exe"), true)));
    fs::write(process.join("git"), "").unwrap();
    assert_eq!(
        locate("git", &path, &[], None, false, None, Path::is_file),
        Some((process.join("git"), true))
    );
    fs::write(process.join("composer.bat"), "").unwrap();
    assert_eq!(
        locate("composer", &path, &[], None, true, None, Path::is_file),
        Some((process.join("composer.bat"), true))
    );
    assert_eq!(
        locate("node", &path, &[], None, true, None, Path::is_file),
        None
    );
}

#[test]
fn comandos_de_instalacao_por_gerenciador() {
    use super::tools::{CATALOG, Manager::*, install_steps};
    let git = &CATALOG[0];
    let php = CATALOG.iter().find(|tool| tool.id == "php").unwrap();
    assert_eq!(
        install_steps(git, Apt, true).unwrap(),
        [
            vec!["apt-get", "update"],
            vec!["apt-get", "install", "-y", "git"],
        ]
    );
    assert_eq!(
        install_steps(git, Apt, false).unwrap(),
        [
            vec!["sudo", "-n", "apt-get", "update"],
            vec!["sudo", "-n", "apt-get", "install", "-y", "git"],
        ]
    );
    assert_eq!(
        install_steps(php, Dnf, false).unwrap(),
        [vec!["sudo", "-n", "dnf", "install", "-y", "php-cli"]]
    );
    assert_eq!(
        install_steps(php, Apk, true).unwrap(),
        [vec!["apk", "add", "php84"]]
    );
    let winget = vec![
        "winget",
        "install",
        "--id",
        "Git.Git",
        "-e",
        "--silent",
        "--accept-source-agreements",
        "--accept-package-agreements",
        "--disable-interactivity",
    ];
    assert_eq!(install_steps(git, Winget, false).unwrap(), [winget]);
    assert!(install_steps(php, Winget, true).is_none());
}

#[tokio::test]
async fn jobs_sucesso_falha_timeout_e_concorrencia() {
    use super::jobs::Jobs;
    use std::time::Duration;

    fn step(windows: &str, unix: &str) -> Vec<String> {
        let args = if cfg!(windows) {
            ["cmd", "/c", windows]
        } else {
            ["sh", "-c", unix]
        };
        args.into_iter().map(str::to_owned).collect()
    }

    async fn wait(jobs: &Jobs, id: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let job = serde_json::to_value(jobs.get(id).unwrap()).unwrap();
                if job["status"] != "running" {
                    return job;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    let jobs = Jobs::default();
    let ordinary = Duration::from_secs(5);
    let success = step("echo pronto", "echo pronto");
    let id = jobs
        .start(
            "git",
            vec![success.clone(), success.clone()],
            false,
            ordinary,
        )
        .unwrap();
    let result = wait(&jobs, &id).await;
    assert_eq!(result["status"], "success");
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["log"], json!(["pronto", "pronto"]));
    let first_id = id;

    let fail = step(
        "echo sudo: a password is required 1>&2 & exit /b 7",
        "echo 'sudo: a password is required' >&2; exit 7",
    );
    let id = jobs
        .start("git", vec![fail, success.clone()], false, ordinary)
        .unwrap();
    let result = wait(&jobs, &id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["log"].as_array().unwrap().len(), 1);
    assert!(
        result["hint"]
            .as_str()
            .unwrap()
            .starts_with("Rode no terminal do servidor:")
    );

    let slow = step("ping -n 30 127.0.0.1 >nul", "sleep 30 & wait");
    let id = jobs
        .start("git", vec![slow], false, Duration::from_millis(200))
        .unwrap();
    let error = jobs
        .start("git", vec![success.clone()], false, ordinary)
        .err()
        .unwrap();
    assert_eq!(error.0, StatusCode::CONFLICT);
    let result = wait(&jobs, &id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["exit_code"], Value::Null);
    assert_eq!(
        result["log"].as_array().unwrap().last().unwrap(),
        "Tempo limite de 15 min"
    );

    for _ in 0..18 {
        let id = jobs
            .start("git", vec![success.clone()], false, ordinary)
            .unwrap();
        assert_eq!(wait(&jobs, &id).await["status"], "success");
    }
    assert!(jobs.get(&first_id).is_none());
}

#[tokio::test]
async fn rotas_b2_exigem_codigo_ou_admin() {
    let server = TestServer::new(Some(CODE)).await;
    let paths = ["/setup/tools", "/setup/jobs/inexistente", "/setup/service"];
    let install = "/setup/tools/inexistente/install";
    for path in paths {
        check(server.get(path), StatusCode::FORBIDDEN).await;
        check(
            server.get(path).header("X-Setup-Code", "errado"),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    check(server.post(install).json(&json!({})), StatusCode::FORBIDDEN).await;
    check(
        server.post(install).header("X-Setup-Code", CODE),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
    )
    .await;
    check(
        server
            .post(install)
            .header("X-Setup-Code", CODE)
            .json(&json!({})),
        StatusCode::NOT_FOUND,
    )
    .await;
    check(
        server.get(paths[1]).header("X-Setup-Code", CODE),
        StatusCode::NOT_FOUND,
    )
    .await;
    let catalog = check(
        server.get(paths[0]).header("X-Setup-Code", CODE),
        StatusCode::OK,
    )
    .await;
    assert_eq!(catalog.as_array().unwrap().len(), 6);
    let service = check(
        server.get(paths[2]).header("X-Setup-Code", CODE),
        StatusCode::OK,
    )
    .await;
    assert!(service["content"].as_str().unwrap().contains("--data"));

    let member = server.create_session("membro", Role::Member, true);
    let admin = server.create_session("admin", Role::Admin, true);
    for path in paths {
        check(
            server.get(path).header("X-Setup-Code", CODE),
            StatusCode::UNAUTHORIZED,
        )
        .await;
        check(
            server.get(path).header("Cookie", &member),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    check(
        server
            .post(install)
            .header("Cookie", member)
            .json(&json!({})),
        StatusCode::FORBIDDEN,
    )
    .await;
    check(server.get(paths[2]).header("Cookie", admin), StatusCode::OK).await;
    check(
        server
            .post(install)
            .bearer_auth("token-de-automacao")
            .json(&json!({})),
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[test]
fn servicos_escapam_caminhos_especiais() {
    use super::service::{systemd, windows_task};
    let data = r#"C:\Dados d'Equipe \"teste" 100%\"#;
    let cwd = r#"/srv/d'Equipe "time" 100%"#;
    let unit = systemd(
        r#"/opt/teste d'Equipe "app" \%"#,
        cwd,
        data,
        "root",
        "linux",
    );
    assert!(
        unit.content
            .contains(r#"WorkingDirectory=/srv/d'Equipe "time" 100%%"#)
    );
    assert!(unit.content.contains(r#"ExecStart="/opt/teste d'Equipe \"app\" \\%%" --data "C:\\Dados d'Equipe \\\"teste\" 100%%\\""#));
    let script = windows_task(
        r#"C:\App d'Equipe\deployer.exe"#,
        cwd,
        data,
        r"DOMAIN\d'Equipe",
    )
    .content;
    assert!(script.contains(r#"-Execute 'C:\App d''Equipe\deployer.exe'"#));
    assert!(script.contains(r#"-Argument '--data "C:\Dados d''Equipe \\\"teste\" 100%\\"'"#));
    assert!(script.contains(r#"-WorkingDirectory '/srv/d''Equipe "time" 100%'"#));
    assert!(script.contains(r"Get-Credential -UserName 'DOMAIN\d''Equipe'"));
    assert!(script.contains("-RunLevel Limited"));
    assert!(!script.contains("S4U") && !script.contains("-RunLevel Highest"));
}

#[cfg(windows)]
#[test]
fn powershell_aceita_sintaxe_do_script_sem_executar() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let input = super::service::windows_task(
        r"C:\Pasta d'Equipe\deployer.exe",
        r#"C:\Pasta "time""#,
        r"C:\Dados d'Equipe\",
        r"DOMINIO\d'Equipe",
    )
    .content;
    let mut parser = match Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$tokens=$null; $errors=$null; [System.Management.Automation.Language.Parser]::ParseInput([Console]::In.ReadToEnd(), [ref]$tokens, [ref]$errors) | Out-Null; if ($errors.Count) { $errors | Out-String | Write-Error; exit 1 }"])
        .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn()
    {
        Ok(parser) => parser,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => panic!("{error}"),
    };
    parser
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = parser.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn config_precedencia_e_data_dir() {
    let dir = tempfile::tempdir().unwrap();
    let empty = load(dir.path()).unwrap();
    assert!(empty.addr.is_none());
    let defaults = resolve(&empty, &|_| None);
    assert_eq!(defaults.addr.value, "0.0.0.0:8099");
    assert!(defaults.public_url.value.is_empty());

    assert!(defaults.trusted_proxies.value.is_empty());

    let file = FileConfig {
        addr: Some("127.0.0.1:9000".into()),
        token: Some(String::new()),
        extra_path: Some(vec!["bin".into()]),
        trusted_proxies: Some(vec!["10.0.0.1".into()]),
        ..FileConfig::default()
    };
    assert_eq!(
        serde_json::to_value(resolve(&file, &|_| None).trusted_proxies).unwrap(),
        json!({"value":["10.0.0.1"],"source":"file"})
    );
    let effective = resolve(&file, &|key| match key {
        "DEPLOYER_ADDR" => Some(String::new()),
        "DEPLOYER_PUBLIC_URL" => Some("https://example.org".into()),
        "DEPLOYER_TRUSTED_PROXIES" => Some(" 127.0.0.1 , ,fd00::/8,".into()),
        _ => None,
    });
    let body = serde_json::to_value(effective).unwrap();
    assert_eq!(
        body["addr"],
        json!({"value":"127.0.0.1:9000","source":"file"})
    );
    assert_eq!(body["token"], json!({"value":"","source":"file"}));
    assert_eq!(
        body["public_url"],
        json!({"value":"https://example.org","source":"env"})
    );
    assert_eq!(body["extra_path"], json!({"value":["bin"],"source":"file"}));
    assert_eq!(
        body["trusted_proxies"],
        json!({"value":["127.0.0.1","fd00::/8"],"source":"env"})
    );

    // URL copiada da barra do navegador: sem o `#/` da interface e sem barra no fim.
    for raw in [
        "http://127.0.0.1:8099/#/",
        "http://127.0.0.1:8099/#/projects/1",
        "http://127.0.0.1:8099/",
    ] {
        assert_eq!(normalize_public_url(raw), "http://127.0.0.1:8099");
    }
    let copied = FileConfig {
        public_url: Some("https://deploy.example/ci/#/".into()),
        ..FileConfig::default()
    };
    assert_eq!(
        resolve(&copied, &|_| None).public_url.value,
        "https://deploy.example/ci"
    );

    assert_eq!(
        data_dir(
            ["--data".into(), "cli dir".into()].into_iter(),
            Some("env".into())
        )
        .unwrap(),
        std::env::current_dir().unwrap().join("cli dir"),
    );
    assert_eq!(
        data_dir(std::iter::empty(), Some("env dir".into())).unwrap(),
        std::env::current_dir().unwrap().join("env dir"),
    );
    assert!(data_dir(["--data".into()].into_iter(), None).is_err());
}

#[test]
fn config_round_trip_e_json_invalido() {
    let dir = tempfile::tempdir().unwrap();
    let path = config_path(dir.path());
    for token in ["token-salvo-abcdef", ""] {
        update(dir.path(), |file| {
            Ok::<_, anyhow::Error>(FileConfig {
                token: Some(token.into()),
                ..file
            })
        })
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().token.as_deref(), Some(token));
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fs::write(&path, "{ invalid").unwrap();
    let error = load(dir.path()).err().unwrap().to_string();
    assert!(error.contains("configuracao invalida"));
    assert!(error.contains(&path.display().to_string()));
}

#[test]
fn boot_gera_codigo_e_remove_se_ja_tem_usuario() {
    let data = tempfile::tempdir().unwrap();
    let path = code_path(data.path());
    fs::write(&path, "codigo antigo").unwrap();
    let code = boot_code(data.path(), true).unwrap().unwrap();
    assert_eq!(code.len(), 12);
    assert!(
        code.bytes()
            .all(|byte| super::CODE_ALPHABET.contains(&byte))
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), &*code);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(boot_code(data.path(), false).unwrap().is_none());
    assert!(!path.exists());
    assert!(boot_code(&path, true).unwrap().is_some());
}

struct TestServer {
    data: TempDir,
    db: Db,
    base: String,
    http: Client,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn new(code: Option<&str>) -> Self {
        let data = tempfile::tempdir().unwrap();
        let db = Db::open(Path::new(":memory:")).unwrap();
        let events = Events::new();
        let app = router(AppState {
            db: db.clone(),
            runner: Runner::new(db.clone(), events.clone()),
            events,
            token: Some("token-de-automacao".into()),
            data_dir: data.path().to_owned(),
            setup_code: code.map(Into::into),
            running: resolve(&FileConfig::default(), &process_env).into(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            data,
            db,
            base,
            http: Client::new(),
            task,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.http.get(format!("{}{path}", self.base))
    }

    fn put(&self) -> RequestBuilder {
        self.http
            .put(format!("{}/setup/config", self.base))
            .header("X-Setup-Code", CODE)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.http.post(format!("{}{path}", self.base))
    }

    fn create_session(&self, username: &str, role: Role, active: bool) -> String {
        let user = self
            .db
            .create_user(
                &UserInput {
                    username: username.into(),
                    name: username.into(),
                    role,
                    active,
                    password: None,
                },
                "hash",
            )
            .unwrap();
        self.db
            .create_session(user.id, &token_hash(username), "2999-01-01T00:00:00Z")
            .unwrap();
        format!("deployer_session={username}")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn check(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn acesso_antes_e_depois_do_primeiro_usuario() {
    let server = TestServer::new(Some(CODE)).await;
    let config = || server.get("/setup/config");
    let status = || server.get("/setup/status");
    assert_eq!(
        check(status(), StatusCode::OK).await,
        json!({"needs_setup":true}),
    );
    let invalid = json!({"error":"codigo de instalacao invalido","field":"setup_code"});
    for request in [
        config(),
        config().header("X-Setup-Code", "errado"),
        config().bearer_auth("token-de-automacao"),
    ] {
        assert_eq!(check(request, StatusCode::FORBIDDEN).await, invalid);
    }
    check(
        config().header("X-Setup-Code", "abcd-efgh 2345"),
        StatusCode::OK,
    )
    .await;
    let details = check(status().header("X-Setup-Code", CODE), StatusCode::OK).await;
    assert_eq!(details["platform"], std::env::consts::OS);
    assert!(
        details["package_manager"].is_null()
            || matches!(
                details["package_manager"].as_str(),
                Some("winget" | "apt" | "dnf" | "apk")
            )
    );
    assert!(details["can_elevate"].is_boolean());
    assert_eq!(details["data_dir"], json!(server.data.path()));
    assert_eq!(
        details["config_path"],
        json!(config_path(server.data.path()))
    );
    assert_eq!(details["version"], env!("CARGO_PKG_VERSION"));

    let member = server.create_session("member", Role::Member, true);
    let admin = server.create_session("admin", Role::Admin, true);
    let inactive = server.create_session("inactive", Role::Admin, false);
    for request in [
        config(),
        config().header("X-Setup-Code", CODE),
        config().header("Cookie", inactive),
        config().bearer_auth("token-incorreto"),
    ] {
        check(request, StatusCode::UNAUTHORIZED).await;
    }
    assert_eq!(
        check(config().header("Cookie", &member), StatusCode::FORBIDDEN).await,
        json!({"error":"Sem permissao"}),
    );
    assert_eq!(
        check(status().header("Cookie", &member), StatusCode::OK).await,
        json!({"needs_setup":false}),
    );
    check(config().header("Cookie", &admin), StatusCode::OK).await;
    check(config().bearer_auth("token-de-automacao"), StatusCode::OK).await;
    check(
        config()
            .header("Cookie", &member)
            .bearer_auth("token-de-automacao"),
        StatusCode::OK,
    )
    .await;
    let details = check(status().header("Cookie", &admin), StatusCode::OK).await;
    assert_eq!(details["needs_setup"], false);
    assert!(details.get("code_file").is_none());
    assert_eq!(
        details["config_path"],
        json!(config_path(server.data.path()))
    );

    let closed = TestServer::new(None).await;
    assert_eq!(
        check(
            closed.get("/setup/config").header("X-Setup-Code", CODE),
            StatusCode::FORBIDDEN
        )
        .await,
        invalid,
    );
}

#[tokio::test]
async fn config_http_valida_mascara_mantem_e_limpa() {
    let server = TestServer::new(Some(CODE)).await;
    let config = || server.get("/setup/config").header("X-Setup-Code", CODE);
    let defaults = check(config(), StatusCode::OK).await;
    assert_eq!(defaults["restart_needed"], false);
    assert_eq!(
        defaults["file"],
        json!({
            "addr": "0.0.0.0:8099", "public_url": "", "token": "", "extra_path": [],
            "trusted_proxies": [],
        })
    );
    for request in [
        server.put().body("{}"),
        server
            .put()
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("{}"),
        server
            .post("/setup/config")
            .header("X-Setup-Code", CODE)
            .body("{}"),
    ] {
        check(request, StatusCode::UNSUPPORTED_MEDIA_TYPE).await;
    }

    for (key, value, field) in [
        ("addr", json!("localhost:9000"), "addr"),
        ("public_url", json!("https://example.org/a b"), "public_url"),
        ("public_url", json!("https://"), "public_url"),
        ("public_url", json!("ftp://example.org"), "public_url"),
        ("token", json!("curto"), "token"),
        (
            "trusted_proxies",
            json!(["", "10.0.0.0/33"]),
            "trusted_proxies.1",
        ),
        (
            "trusted_proxies",
            json!(["proxy.local"]),
            "trusted_proxies.0",
        ),
        (
            "extra_path",
            json!(["", server.data.path().join("missing")]),
            "extra_path.1",
        ),
    ] {
        let mut form = defaults["file"].clone();
        form[key] = value;
        assert_eq!(
            check(server.put().json(&form), StatusCode::BAD_REQUEST).await["field"],
            field
        );
    }
    let invalid = server
        .data
        .path()
        .join(if cfg!(windows) { "a;b" } else { "a:b" });
    fs::create_dir(&invalid).unwrap();
    let mut form = defaults["file"].clone();
    form["extra_path"] = json!(["", invalid]);
    let response = check(server.put().json(&form), StatusCode::BAD_REQUEST).await;
    assert_eq!(response["field"], "extra_path.1");
    assert_eq!(
        response["error"],
        "pasta com separador de PATH nao suportada"
    );

    assert!(!config_path(server.data.path()).exists());
    let dir = server.data.path().to_string_lossy();
    let form = json!({
        "addr": "0.0.0.0:8099", "public_url": "https://example.org", "token": "token-salvo-abcdef",
        "extra_path": [format!(" {dir} "), "", dir],
    });
    let saved = check(server.put().json(&form), StatusCode::OK).await;
    assert_eq!(saved, check(config(), StatusCode::OK).await);
    let mut copied = form.clone();
    copied["public_url"] = json!("https://example.org/#/");
    let copied = check(server.put().json(&copied), StatusCode::OK).await;
    assert_eq!(copied["file"]["public_url"], "https://example.org");
    assert_eq!(
        load(server.data.path()).unwrap().public_url.as_deref(),
        Some("https://example.org")
    );
    assert_eq!(saved["restart_needed"], true);
    assert_eq!(saved["file"]["token"], MASK);
    assert_eq!(saved["effective"]["token"]["value"], MASK);
    assert_eq!(saved["file"]["extra_path"], json!([dir]));
    check(server.put().json(&saved["file"]), StatusCode::OK).await;
    let stored = load(server.data.path()).unwrap();
    assert_eq!(stored.token.as_deref(), Some("token-salvo-abcdef"));
    assert_eq!(stored.trusted_proxies, Some(Vec::new()));

    let mut proxies = saved["file"].clone();
    proxies["trusted_proxies"] = json!([" 127.0.0.1 ", "", "127.0.0.1", "10.0.0.0/8", "::1"]);
    let response = check(server.put().json(&proxies), StatusCode::OK).await;
    assert_eq!(
        response["file"]["trusted_proxies"],
        json!(["127.0.0.1", "10.0.0.0/8", "::1"])
    );
    assert_eq!(response["effective"]["trusted_proxies"]["source"], "file");
    // Cliente que nao conhece o campo mantem o valor salvo.
    let mut old_client = saved["file"].clone();
    old_client
        .as_object_mut()
        .unwrap()
        .remove("trusted_proxies");
    let response = check(server.put().json(&old_client), StatusCode::OK).await;
    assert_eq!(
        response["file"]["trusted_proxies"],
        json!(["127.0.0.1", "10.0.0.0/8", "::1"])
    );

    check(server.put().json(&defaults["file"]), StatusCode::OK).await;
    let cleared = check(config(), StatusCode::OK).await;
    assert_eq!(cleared["file"], defaults["file"]);
    assert_eq!(cleared["restart_needed"], false);
    assert_eq!(load(server.data.path()).unwrap().token.as_deref(), Some(""));
}

#[tokio::test]
async fn auth_setup_exige_codigo_e_apaga_arquivo() {
    let server = TestServer::new(Some(CODE)).await;
    let path = code_path(server.data.path());
    fs::write(&path, CODE).unwrap();
    let post = || {
        server
            .post("/auth/setup")
            .header("Content-Type", "application/json")
            .body(ADMIN_BODY)
    };
    for request in [post(), post().header("X-Setup-Code", "errado")] {
        let response = check(request, StatusCode::FORBIDDEN).await;
        assert_eq!(response["field"], "setup_code");
        assert!(path.exists());
        assert_eq!(server.db.count_users().unwrap(), 0);
    }
    let response = post().header("X-Setup-Code", CODE).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert!(response.headers().contains_key("set-cookie"));
    assert!(!path.exists());
    check(post(), StatusCode::CONFLICT).await;
}
