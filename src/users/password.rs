//! Senhas e tokens de sessao. Funcoes puras: quem guarda usuarios e sessoes e o `users::store`, quem le o cookie e o `users::session`.
//!
//! - Senha: Argon2id em string PHC (`$argon2id$v=19$...`), salt aleatorio.
//! - Sessao: token aleatorio de 32 bytes (hex) vai no cookie `deployer_session`; no banco fica so o
//!   SHA-256 do token (quem ler o banco nao consegue usar as sessoes).

use anyhow::{Result, anyhow};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use sha2::{Digest, Sha256};

/// Nome do cookie de sessao (HttpOnly; SameSite=Lax; Path=/).
pub const SESSION_COOKIE: &str = "deployer_session";
/// Validade da sessao.
pub const SESSION_DAYS: i64 = 30;
/// Tamanho minimo de senha.
pub const MIN_PASSWORD: usize = 8;

pub fn hash_password(password: &str) -> Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("gerando hash da senha: {e}"))?
        .to_string())
}

/// false para senha errada ou hash invalido.
pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false)
}

/// Token novo para o cookie de sessao.
pub fn new_session_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("gerando token: {e}"))?;
    Ok(hex::encode(bytes))
}

/// O que se guarda no banco para um token de sessao.
pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Mensagem de erro em portugues, ou Ok.
pub fn validate_password(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!(
            "A senha precisa ter pelo menos {MIN_PASSWORD} caracteres."
        ));
    }
    Ok(())
}

/// Login: 2 a 40 caracteres, letras/numeros/ponto/hifen/sublinhado. Guardado em minusculas.
pub fn normalize_username(username: &str) -> Result<String, String> {
    let u = username.trim().to_lowercase();
    let ok = (2..=40).contains(&u.chars().count())
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok {
        Ok(u)
    } else {
        Err("Usuario invalido: use de 2 a 40 letras, numeros, '.', '-' ou '_'.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn senha_confere_e_errada_nao() {
        let hash = hash_password("segredo-forte").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("segredo-forte", &hash));
        assert!(!verify_password("outra-senha", &hash));
        assert!(!verify_password("segredo-forte", "lixo"));
    }

    #[test]
    fn tokens_aleatorios_e_hash_estavel() {
        let a = new_session_token().unwrap();
        let b = new_session_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert_eq!(token_hash(&a), token_hash(&a));
        assert_ne!(token_hash(&a), a);
    }

    #[test]
    fn valida_usuario_e_senha() {
        assert_eq!(normalize_username(" Maria.Silva ").unwrap(), "maria.silva");
        assert!(normalize_username("a").is_err());
        assert!(normalize_username("com espaco").is_err());
        assert!(validate_password("1234567").is_err());
        assert!(validate_password("12345678").is_ok());
    }
}
