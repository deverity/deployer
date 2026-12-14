//! Conectores: o que cada tipo de acao faz fora do shell local.
//!
//! Contrato de `run` (todos os conectores):
//! - `Ok(Some(0))` = sucesso; `Ok(Some(n))` = falhou (n != 0; erros de rede/autenticacao/validacao
//!   viram `Some(1)` com a explicacao no log, nunca `Err`); `Ok(None)` = interrompido pelo `signal`
//!   (cancelamento), sem escrever "Cancelado" (o runner escreve).
//! - `Err` so para falha do proprio deployer (ex.: banco), e derruba o run.
//! - Log: `ctx.log.write("sys", ...)` para mensagens do deployer, `write("out"|"err", ...)` para saida.
//!   O log ja mascara os segredos do pipeline e da integracao; nao escreva segredos de proposito.
//! - Valores de `script`, `url`, `workdir` e `params` aceitam ${VAR}: use `ctx.expand(...)`. Em
//!   caminhos (source, target, workdir remoto) e URLs use `ctx.expand_required`/`param_required`:
//!   variavel inexistente ou vazia faz o passo falhar em vez de mudar o alvo em silencio.
//! - Respeite `ctx.action.timeout_secs` (None = padrao do conector) e o `ctx.signal`
//!   (`tokio::select!` com `signal.notified()` em toda espera longa).
//!
//! Contrato de `test` (botao "Testar conexao" da integracao): `Ok(TestResult)` com `ok`/`message`
//! em portugues (ex.: "Conectado em srv01 como deploy"); `Err` so para falha interna.

mod chat;
mod copy;
mod email;
mod ftp;
#[cfg(test)]
mod ftp_tests;
mod sftp;
mod ssh;
#[cfg(test)]
mod ssh_tests;
mod transfer;
mod webhook;

#[cfg(test)]
mod tests;

use super::{Runner, StepLog};
use crate::infra::Id;
use crate::integrations::{Integration, IntegrationKind, TestResult};
use crate::pipelines::{Action, ActionKind, Pipeline};
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::Notify;

/// Tudo que um conector recebe para rodar uma acao.
pub(super) struct ActionCtx<'a> {
    pub(super) runner: &'a Runner,
    pub(super) run_id: Id,
    pub(super) pipeline: &'a Pipeline,
    pub(super) action: &'a Action,
    /// Variaveis do pipeline + DEPLOYER_* (ja com changeset e valores das acoes anteriores).
    pub(super) env: &'a HashMap<String, String>,
    pub(super) log: &'a StepLog<'a>,
    pub(super) signal: &'a Notify,
    /// Integracao da acao, ja conferida (tipo certo e projeto do pipeline ou global).
    pub(super) integration: Option<&'a Integration>,
}

impl ActionCtx<'_> {
    /// Troca ${VAR} pelas variaveis do run.
    pub(super) fn expand(&self, text: &str) -> String {
        super::notify::expand(text, self.env)
    }

    /// Parametro da acao ja expandido ("" se ausente).
    pub(super) fn param(&self, key: &str) -> String {
        self.expand(self.raw_param(key))
    }

    fn raw_param(&self, key: &str) -> &str {
        self.action
            .params
            .get(key)
            .map(String::as_str)
            .unwrap_or("")
    }

    /// Como `expand`, para caminhos e URLs: ${VAR} inexistente ou vazia e erro (mensagem pronta
    /// para o log, citando `field`), nunca some do texto.
    pub(super) fn expand_required(&self, text: &str, field: &str) -> Result<String, String> {
        super::notify::expand_required(text, self.env, field)
    }

    /// Parametro de caminho ja expandido, com a regra de `expand_required`.
    pub(super) fn param_required(&self, key: &str) -> Result<String, String> {
        self.expand_required(self.raw_param(key), key)
    }

    /// Tempo limite da acao ou o padrao do conector.
    pub(super) fn timeout(&self, default_secs: u64) -> Duration {
        Duration::from_secs(self.action.timeout_secs.unwrap_or(default_secs))
    }

    /// Cliente HTTP compartilhado (sem seguir redirecionamentos).
    pub(super) fn http(&self) -> &reqwest::Client {
        &self.runner.http
    }

    /// Integracao obrigatoria: escreve o erro no log e devolve None se faltar.
    pub(super) fn require_integration(&self) -> Result<Option<&Integration>> {
        match self.integration {
            Some(i) => Ok(Some(i)),
            None => {
                self.log
                    .write("err", "Escolha uma integracao para esta acao.")?;
                Ok(None)
            }
        }
    }
}

impl Runner {
    /// Roda uma acao que nao e shell local nem Teams/Telegram (essas continuam em shell.rs/notify.rs).
    pub(super) async fn run_connector(&self, ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
        match ctx.action.kind {
            ActionKind::Ssh => ssh::run(ctx).await,
            ActionKind::Sftp => sftp::run(ctx).await,
            ActionKind::Ftp => ftp::run(ctx).await,
            ActionKind::Copy => copy::run(ctx).await,
            ActionKind::Email => email::run(ctx).await,
            ActionKind::Webhook => webhook::run(ctx).await,
            ActionKind::Discord | ActionKind::Slack => chat::run(ctx).await,
            kind => bail!("acao {kind:?} nao e de conector"),
        }
    }

    /// "Testar conexao" de uma integracao (com segredos reais).
    pub(crate) async fn test_integration(&self, integration: &Integration) -> Result<TestResult> {
        let mut result = match integration.kind {
            IntegrationKind::Ssh => ssh::test(integration).await,
            IntegrationKind::Ftp => ftp::test(integration).await,
            IntegrationKind::Smtp => email::test(integration).await,
            IntegrationKind::Webhook => webhook::test(&self.http, integration).await,
            IntegrationKind::Teams
            | IntegrationKind::Telegram
            | IntegrationKind::Discord
            | IntegrationKind::Slack => chat::test(&self.http, integration).await,
        }?;
        let mut secrets = Vec::new();
        for value in integration
            .secrets
            .values()
            .filter(|value| !value.is_empty())
        {
            secrets.push(value.as_str());
            if value.contains('\n') {
                secrets.extend(value.lines().filter(|line| line.chars().count() >= 16));
            }
        }
        secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
        for secret in secrets {
            result.message = result.message.replace(secret, "***");
        }
        Ok(result)
    }
}

/// Resposta padrao enquanto um conector nao esta pronto.
#[allow(dead_code)]
fn not_ready(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    ctx.log
        .write("err", "Este tipo de acao ainda nao esta disponivel.")?;
    Ok(Some(1))
}
