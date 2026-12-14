//! Configuracao persistida e primeiro acesso do deployer.

pub(crate) mod api;
pub(crate) mod config;
mod jobs;
mod service;
pub(crate) mod tools;

#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub(crate) fn code_path(data: &Path) -> PathBuf {
    data.join("setup-code.txt")
}

pub(crate) fn remove_code_file(data: &Path) {
    let _ = std::fs::remove_file(code_path(data));
}

pub(crate) fn boot_code(data: &Path, needs_setup: bool) -> Result<Option<Arc<str>>> {
    if !needs_setup {
        remove_code_file(data);
        return Ok(None);
    }

    let mut random = [0; 12];
    getrandom::fill(&mut random)
        .map_err(|error| anyhow!("gerando codigo de instalacao: {error}"))?;
    let code: String = random
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect();
    let path = code_path(data);
    if let Err(error) = config::write_private(&path, code.as_bytes()) {
        tracing::warn!("Falha ao salvar codigo de instalacao: {error:#}");
    }
    let path = path.display();
    tracing::warn!("Codigo de instalacao: {code} (tambem em {path})");
    Ok(Some(code.into()))
}
