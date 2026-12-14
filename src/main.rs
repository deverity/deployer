//! deployer: pipelines de deploy com interface web interativa, num unico binario.
//!
//! Configuracao em config.json, com precedencia para variaveis de ambiente:
//!   DEPLOYER_ADDR            endereco de escuta (padrao 0.0.0.0:8099)
//!   DEPLOYER_DATA            pasta de dados (padrao ./data); --data tem precedencia
//!   DEPLOYER_TOKEN           token de automacao para a API (Bearer, age como admin); opcional
//!   DEPLOYER_PUBLIC_URL      endereco que a equipe acessa (links nas notificacoes)
//!   DEPLOYER_TRUSTED_PROXIES proxies reversos confiaveis (IPs ou CIDRs separados por virgula)
//!   No primeiro acesso, use o codigo de instalacao para criar o administrador.
//!   O webhook de push (GitHub, GitLab, Gitea) e configurado em cada projeto.

// Um modulo por dominio (modelo + banco + rotas + testes de cada assunto) e a infra compartilhada.
mod activity;
mod infra;
mod integrations;
mod pipelines;
mod projects;
mod runs;
mod setup;
mod users;

use crate::setup::config::{self, Effective};
use anyhow::Context;
use std::path::PathBuf;
use std::sync::Arc;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "deployer=info".into()),
        )
        .init();

    let data = config::data_dir(
        std::env::args_os().skip(1),
        std::env::var_os("DEPLOYER_DATA"),
    )?;
    // A pasta guarda segredos em texto puro (banco e config.json): so o usuario do processo entra.
    config::secure_data_dir(&data)?;
    let running = config::resolve(&config::load(&data)?, &config::process_env);
    let original = std::env::var_os("PATH");
    if !running.extra_path.value.is_empty() {
        let paths = running.extra_path.value.iter().map(PathBuf::from);
        let path =
            std::env::join_paths(paths.chain(original.iter().flat_map(std::env::split_paths)))
                .context("montando PATH com as pastas extras")?;
        // SAFETY: o boot ainda e single-thread; o runtime so e criado abaixo.
        unsafe { std::env::set_var("PATH", path) };
    }
    config::remember_original_path(original.unwrap_or_default());
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(data, running))
}

async fn run(data: PathBuf, running: Effective) -> anyhow::Result<()> {
    let addr = running.addr.value.clone();
    let nonempty = |value: &String| (!value.is_empty()).then(|| value.clone());
    let token = nonempty(&running.token.value);
    let secure_cookie = running.public_url.value.starts_with("https://");

    let (_, invalid) = infra::proxy::parse_list(&running.trusted_proxies.value);
    if !invalid.is_empty() {
        tracing::warn!(
            "trusted_proxies: entradas invalidas ignoradas: {}",
            invalid.join(", ")
        );
    }

    // Antes de abrir (arquivos de versoes anteriores) e depois (arquivos criados agora).
    let db_path = data.join("deployer.db");
    config::secure_db_files(&db_path);
    let db = infra::db::Db::open(&db_path)?;
    config::secure_db_files(&db_path);
    let setup_code = setup::boot_code(&data, db.count_users()? == 0)?;
    let interrompidas = db.fail_interrupted_runs()?;
    if interrompidas > 0 {
        tracing::warn!(
            "{interrompidas} execucao(oes) interrompida(s) marcada(s) como falha ou cancelada(s)"
        );
    }
    let events = infra::events::Events::new();
    let runner = runs::runner::Runner::new(db.clone(), events.clone())
        .with_public_url(nonempty(&running.public_url.value));
    runs::scheduler::spawn(db.clone(), runner.clone());
    let app = infra::http::router(infra::http::AppState {
        db,
        events,
        runner,
        token,
        data_dir: data,
        setup_code,
        running: Arc::new(running),
    })
    .layer(axum::Extension(users::session::SecureSessionCookie(
        secure_cookie,
    )));

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("escutando em {addr}"))?;
    tracing::info!("deployer em http://{addr}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
