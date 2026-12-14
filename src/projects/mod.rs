//! Projetos: agrupam pipelines (ex.: Loja) e definem quem ve e executa.

pub mod api;
mod env;
pub mod store;

use crate::infra::Id;
use crate::pipelines::EnvVar;
use serde::{Deserialize, Serialize};

/// Um projeto agrupa pipelines (ex.: "Loja") e define quem (membro) ve e executa.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: Id,
    pub name: String,
    pub description: String,
    /// Repositorio no formato "dono/nome" (GitHub, Gitea) ou "grupo/projeto" (GitLab), ex.:
    /// "minha-org/loja". Se preenchido, o webhook so
    /// aceita pushes cujo `repository.full_name` seja igual (sem diferenciar maiusculas).
    /// Vazio/None = qualquer repositorio.
    pub repo: Option<String>,
    /// Ids dos usuarios membros. Admins veem todos os projetos sem precisar estar aqui.
    pub members: Vec<Id>,
    #[serde(default)]
    pub env: Vec<EnvVar>,
    /// Segredo do webhook do projeto. None = webhook desligado. Na API volta mascarado
    /// (`SECRET_MASK`).
    #[serde(default)]
    pub webhook_secret: Option<String>,
    /// Chave aleatoria da URL do webhook (`POST /hooks/{webhook_key}`), gerada pelo servidor.
    /// Na API so vai para administradores.
    #[serde(default)]
    pub webhook_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub members: Vec<Id>,
    /// None mantem o segredo guardado, "" apaga e outro valor substitui.
    #[serde(default)]
    pub webhook_secret: Option<String>,
}
