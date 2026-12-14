//! Infraestrutura compartilhada pelos dominios: banco, eventos em tempo real e HTTP.

pub mod db;
pub mod events;
pub mod http;
#[cfg(test)]
mod http_tests;
pub mod proxy;

pub type Id = i64;

pub fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Chave aleatoria de 128 bits em hex (32 caracteres) para URLs publicas (webhook, badge).
pub fn random_key() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow::anyhow!("gerando chave aleatoria: {error}"))?;
    Ok(hex::encode(bytes))
}

/// true se `key` tem o formato de `random_key` (32 caracteres 0-9a-f).
pub fn is_random_key(key: &str) -> bool {
    key.len() == 32
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_key_tem_32_hex_e_varia() {
        let a = random_key().unwrap();
        let b = random_key().unwrap();
        assert_ne!(a, b);
        assert!(is_random_key(&a) && is_random_key(&b));
        assert!(!is_random_key(&a.to_uppercase()));
        assert!(!is_random_key(&a[..31]));
        assert!(!is_random_key(&format!("{a}0")));
        assert!(!is_random_key(&"g".repeat(32)));
    }
}
