//! Releases do GitHub (API REST) e download dos arquivos delas.
//!
//! Os arquivos vem pela URL da API do asset com `Accept: application/octet-stream`, que funciona
//! em repositorio publico e privado (com token). O GitHub redireciona para outro host; o reqwest
//! nao repassa o `Authorization` no redirecionamento para outro host.

use super::Version;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, RequestBuilder, StatusCode, header};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub(super) const SUMS: &str = "SHA256SUMS";
pub(super) const SIGNATURE: &str = "SHA256SUMS.minisig";
const MAX_RELEASES: usize = 20;
const MAX_NOTES: usize = 20_000;
const MAX_SMALL: u64 = 64 * 1024;
const MAX_BINARY: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Release como a interface ve (`UpdateRelease`), com os arquivos para a instalacao.
#[derive(Clone, Serialize)]
pub(crate) struct Release {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub published_at: Option<String>,
    pub prerelease: bool,
    pub url: String,
    pub installable: bool,
    pub reason: Option<String>,
    #[serde(skip)]
    pub(super) parsed: Version,
    #[serde(skip)]
    pub(super) binary: Option<Asset>,
    #[serde(skip)]
    pub(super) sums: Option<Asset>,
    #[serde(skip)]
    pub(super) signature: Option<Asset>,
}

fn request(http: &Client, url: &str, token: &str, accept: &str) -> RequestBuilder {
    let request = http
        .get(url)
        .header(header::ACCEPT, accept)
        .header("X-GitHub-Api-Version", "2022-11-28");
    if token.is_empty() {
        request
    } else {
        request.bearer_auth(token)
    }
}

fn checked(response: reqwest::Response, what: &str) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let exhausted = response
        .headers()
        .get("x-ratelimit-remaining")
        .is_some_and(|value| value.as_bytes() == b"0");
    match status {
        StatusCode::NOT_FOUND => bail!(
            "{what} não encontrado no GitHub (se o repositório for privado, informe um token)"
        ),
        StatusCode::UNAUTHORIZED => bail!("o GitHub recusou o token"),
        StatusCode::TOO_MANY_REQUESTS => {
            bail!("limite de consultas ao GitHub atingido; tente mais tarde ou informe um token")
        }
        StatusCode::FORBIDDEN if exhausted => {
            bail!("limite de consultas ao GitHub atingido; tente mais tarde ou informe um token")
        }
        _ => bail!("o GitHub respondeu {status} para {what}"),
    }
}

/// Releases publicadas (sem rascunhos nem tags fora do formato vX.Y.Z), mais nova primeiro.
pub(super) async fn list(
    http: &Client,
    api: &str,
    repo: &str,
    token: &str,
    asset: Option<&str>,
) -> Result<Vec<Release>> {
    let url = format!("{api}/repos/{repo}/releases?per_page=30");
    let response = request(http, &url, token, "application/vnd.github+json")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .context("consultando o GitHub")?;
    let response = checked(response, &format!("o repositório {repo}"))?;
    let releases: Vec<GhRelease> = response
        .json()
        .await
        .context("resposta inesperada do GitHub")?;
    let mut out: Vec<Release> = releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| convert(release, asset))
        .collect();
    out.sort_by(|a, b| b.parsed.cmp(&a.parsed));
    out.dedup_by(|a, b| a.parsed == b.parsed);
    out.truncate(MAX_RELEASES);
    Ok(out)
}

fn convert(release: GhRelease, asset: Option<&str>) -> Option<Release> {
    let parsed = Version::parse(&release.tag_name)?;
    let find = |name: &str| release.assets.iter().find(|a| a.name == name).cloned();
    let binary = asset.and_then(find);
    let sums = find(SUMS);
    let signature = find(SIGNATURE);
    let reason = match (asset, &binary, &sums, &signature) {
        (None, ..) => Some("não há binário para esta plataforma".to_owned()),
        (Some(name), None, ..) => Some(format!("a release não tem o arquivo {name}")),
        (_, _, None, _) => Some(format!("a release não tem o {SUMS}")),
        (_, _, _, None) => Some(format!("a release não tem a assinatura {SIGNATURE}")),
        _ => None,
    };
    let mut notes = release.body.unwrap_or_default();
    if notes.len() > MAX_NOTES {
        let mut end = MAX_NOTES;
        while !notes.is_char_boundary(end) {
            end -= 1;
        }
        notes.truncate(end);
        notes.push('…');
    }
    let name = release
        .name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| release.tag_name.clone());
    Some(Release {
        version: parsed.to_string(),
        tag: release.tag_name,
        name,
        notes,
        published_at: release.published_at,
        prerelease: release.prerelease || parsed.pre.is_some(),
        url: release.html_url,
        installable: reason.is_none(),
        reason,
        parsed,
        binary,
        sums,
        signature,
    })
}

/// Arquivo pequeno da release (SHA256SUMS, assinatura) em memoria.
pub(super) async fn fetch_small(http: &Client, asset: &Asset, token: &str) -> Result<Vec<u8>> {
    ensure!(asset.size <= MAX_SMALL, "{} grande demais", asset.name);
    let response = request(http, &asset.url, token, "application/octet-stream")
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .with_context(|| format!("baixando {}", asset.name))?;
    let mut response = checked(response, &asset.name)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("baixando {}", asset.name))?
    {
        bytes.extend_from_slice(&chunk);
        ensure!(
            bytes.len() as u64 <= MAX_SMALL,
            "{} grande demais",
            asset.name
        );
    }
    Ok(bytes)
}

/// Baixa o binario para `dest`, avisando os bytes recebidos.
pub(super) async fn download(
    http: &Client,
    asset: &Asset,
    token: &str,
    dest: &Path,
    mut progress: impl FnMut(u64),
) -> Result<()> {
    ensure!(asset.size <= MAX_BINARY, "{} grande demais", asset.name);
    let response = request(http, &asset.url, token, "application/octet-stream")
        .timeout(Duration::from_secs(30 * 60))
        .send()
        .await
        .with_context(|| format!("baixando {}", asset.name))?;
    let mut response = checked(response, &asset.name)?;
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| format!("criando {}", dest.display()))?;
    let mut downloaded = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("baixando {}", asset.name))?
    {
        downloaded += chunk.len() as u64;
        ensure!(
            downloaded <= asset.size,
            "{} veio maior que o tamanho anunciado pelo GitHub",
            asset.name
        );
        file.write_all(&chunk).await?;
        progress(downloaded);
    }
    file.sync_all().await?;
    ensure!(
        downloaded == asset.size,
        "download de {} incompleto ({downloaded} de {} bytes)",
        asset.name,
        asset.size
    );
    Ok(())
}
