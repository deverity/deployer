//! Usuarios, login e sessoes. Papeis: administrador (tudo) e membro (so os projetos dele).

pub mod api;
pub mod password;
pub mod session;
pub mod store;

use crate::infra::Id;
use serde::{Deserialize, Serialize};

/// Papel do usuario.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Gerencia usuarios, projetos e pipelines; ve e executa tudo.
    Admin,
    /// Ve e executa (executar, cancelar, executar novamente) os pipelines dos projetos de que e membro.
    #[default]
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        Some(match s {
            "admin" => Role::Admin,
            "member" => Role::Member,
            _ => return None,
        })
    }
}

/// Usuario (nunca inclui a senha nem o hash).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub id: Id,
    /// Login, minusculo e unico (ver `auth::normalize_username`).
    pub username: String,
    /// Nome para exibir (vai em `Run.triggered_by` nas execucoes manuais).
    pub name: String,
    pub role: Role,
    /// Usuario inativo nao consegue entrar e perde as sessoes.
    pub active: bool,
    pub created_at: String,
}

/// Criar/editar usuario. `password`: obrigatoria ao criar; vazia/None ao editar mantem a atual.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserInput {
    pub username: String,
    pub name: String,
    #[serde(default)]
    pub role: Role,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub password: Option<String>,
}

fn default_true() -> bool {
    true
}
