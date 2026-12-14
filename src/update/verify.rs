//! Conferencia da release: assinatura minisign do SHA256SUMS e hash do binario baixado.

use super::Version;
use anyhow::{Context, Result, anyhow, ensure};
use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// Linha base64 do minisign.pub da raiz do repositorio, embutida pelo build.rs (vazia = sem chave).
const EMBEDDED_KEY: &str = env!("DEPLOYER_UPDATE_PUBKEY");

pub(super) fn embedded_key() -> Option<PublicKey> {
    let key = EMBEDDED_KEY.trim();
    if key.is_empty() {
        return None;
    }
    match PublicKey::from_base64(key) {
        Ok(key) => Some(key),
        Err(error) => {
            tracing::error!("Chave pública de atualização inválida no build: {error}");
            None
        }
    }
}

/// Comentario confiavel que o build-release.bat poe na assinatura: amarra o SHA256SUMS a uma
/// versao (uma release antiga assinada nao passa por outra mais nova).
pub(super) fn trusted_comment(version: &Version) -> String {
    format!("deployer v{version}")
}

pub(super) fn check_signature(
    key: &PublicKey,
    sums: &[u8],
    signature: &[u8],
    version: &Version,
) -> Result<()> {
    let text = std::str::from_utf8(signature).context("assinatura ilegível")?;
    let signature =
        Signature::decode(text).map_err(|error| anyhow!("assinatura ilegível: {error}"))?;
    key.verify(sums, &signature, false).map_err(|error| {
        anyhow!("assinatura do SHA256SUMS inválida ({error}): a release não foi assinada pela chave deste deployer")
    })?;
    let expected = trusted_comment(version);
    ensure!(
        signature.trusted_comment() == expected,
        "a assinatura é de outra versão ({:?}; esperado {expected:?})",
        signature.trusted_comment()
    );
    Ok(())
}

/// Hash de `name` no SHA256SUMS (formato do sha256sum: `<hex>  <nome>` ou `<hex> *<nome>`).
pub(super) fn expected_hash(sums: &[u8], name: &str) -> Result<[u8; 32]> {
    let text = std::str::from_utf8(sums).context("SHA256SUMS ilegível")?;
    for line in text.lines() {
        let Some((hash, file)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let file = file.trim_start();
        let file = file.strip_prefix('*').unwrap_or(file);
        if file != name {
            continue;
        }
        let mut out = [0; 32];
        hex::decode_to_slice(hash.to_ascii_lowercase(), &mut out)
            .with_context(|| format!("hash inválido para {name} no SHA256SUMS"))?;
        return Ok(out);
    }
    Err(anyhow!("o SHA256SUMS não tem o arquivo {name}"))
}

pub(super) fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("abrindo {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}
