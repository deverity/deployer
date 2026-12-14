//! Compila a interface (ui/, Vue + Vite) e gera a tabela dos arquivos de ui/dist embutidos no binario.
//!
//! - Com npm no PATH: `npm ci` (se faltar node_modules) e `npm run build` sempre que algo em ui/ mudar.
//! - Sem npm: usa o ui/dist que ja existir (ex.: copiado de outra maquina) e avisa.
//! - `DEPLOYER_SKIP_UI_BUILD=1`: nao roda o npm, so embute o ui/dist atual.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    for p in [
        "ui/src",
        "ui/index.html",
        "ui/package.json",
        "ui/package-lock.json",
        "ui/vite.config.ts",
        "ui/tsconfig.json",
    ] {
        println!("cargo:rerun-if-changed={p}");
    }
    println!("cargo:rerun-if-env-changed=DEPLOYER_SKIP_UI_BUILD");
    embed_update_key();

    let ui = Path::new("ui");
    let dist = ui.join("dist");
    // Sem o npm aqui (build-release.bat ou ui/dist copiado), o ui/dist muda por fora: a tabela
    // precisa ser refeita quando ele muda, senao aponta para assets com hash antigo. Com o npm,
    // nao: o proprio build escreveria no ui/dist e o build.rs rodaria toda vez.
    if env::var_os("DEPLOYER_SKIP_UI_BUILD").is_some() {
        println!("cargo:rerun-if-changed=ui/dist");
    }
    if env::var_os("DEPLOYER_SKIP_UI_BUILD").is_none()
        && let Err(e) = build_ui(ui)
    {
        if dist.join("index.html").exists() {
            println!("cargo:warning=interface nao recompilada ({e}); usando o ui/dist existente");
        } else {
            panic!(
                "nao foi possivel compilar a interface: {e}\n\
                 Instale o Node.js 20+ (npm) ou copie um ui/dist pronto e use DEPLOYER_SKIP_UI_BUILD=1."
            );
        }
    }
    assert!(
        dist.join("index.html").exists(),
        "ui/dist/index.html nao existe: rode `npm ci && npm run build` em ui/"
    );

    let mut files = Vec::new();
    collect(&dist, &dist, &mut files);
    files.sort();
    let mut out =
        String::from("/// Arquivos de ui/dist: (caminho servido, content-type, bytes).\n");
    out.push_str("pub(crate) static UI_ASSETS: &[(&str, &str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        let abs = abs.canonicalize().unwrap_or_else(|_| abs.clone());
        let _ = writeln!(
            out,
            "    ({rel:?}, {:?}, include_bytes!({:?})),",
            content_type(rel),
            abs.to_string_lossy()
        );
    }
    out.push_str("];\n");
    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("ui_assets.rs");
    fs::write(dest, out).unwrap();
}

/// Chave publica do atualizador (src/update/verify.rs): a linha base64 do minisign.pub da raiz.
/// O arquivo existe sempre no repositorio; sem a linha da chave, o binario nao instala atualizacoes.
fn embed_update_key() {
    println!("cargo:rerun-if-changed=minisign.pub");
    let key = fs::read_to_string("minisign.pub")
        .ok()
        .and_then(|text| {
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if key.is_empty() {
        println!(
            "cargo:warning=minisign.pub sem chave: este binario nao instala atualizacoes pelo app"
        );
    }
    println!("cargo:rustc-env=DEPLOYER_UPDATE_PUBKEY={key}");
}

fn npm() -> &'static str {
    if cfg!(windows) { "npm.cmd" } else { "npm" }
}

fn build_ui(ui: &Path) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<(), String> {
        let status = Command::new(npm())
            .args(args)
            .current_dir(ui)
            .status()
            .map_err(|e| format!("npm indisponivel: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("`npm {}` falhou ({status})", args.join(" ")))
        }
    };
    if !ui.join("node_modules").exists() {
        run(&["ci", "--no-audit", "--no-fund"])?;
    }
    run(&["run", "build"])
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
