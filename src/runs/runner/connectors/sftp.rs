//! SFTP: envia arquivos para um servidor externo (integracao ssh).
//! Parametros comuns, registro por destino e log em transfer.rs.
//! Proprios do SFTP: chmod_files / chmod_dirs (octais) e recusa de links simbolicos no servidor.
//! Cada arquivo vai para um temporario e e publicado com posix-rename. Sem suporte a
//! posix-rename, o antigo vira uma copia .deployer-<hex>.tmp, o temporario entra no lugar e a
//! copia e apagada; se o novo nao entrar, a copia volta (o antigo nunca e apagado antes).

use super::ssh;
use super::transfer::{self, CHUNK, Listing, Options, RemoteDir, remote_ancestors, remote_parent};
use super::{ActionCtx, Integration};
use anyhow::Result;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, StatusCode};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

pub(super) async fn run(ctx: &ActionCtx<'_>) -> Result<Option<i32>> {
    let Some(integration) = ctx.require_integration()? else {
        return Ok(Some(1));
    };
    let started = Instant::now();
    let deadline = ssh::deadline(ctx);
    let (options, chmod) =
        match Options::read(ctx).and_then(|options| Ok((options, Chmod::read(ctx)?))) {
            Ok(parsed) => parsed,
            Err(message) => {
                ctx.log.write("err", &message)?;
                return Ok(Some(1));
            }
        };
    let dest = transfer::Destination::new("sftp", integration, endpoint(integration), &options);
    let mut stats = transfer::Stats::default();
    let plan = match transfer::guard_plan(ctx, deadline, &options, &dest, &mut stats).await? {
        Ok(Some(plan)) => plan,
        Ok(None) => return Ok(Some(1)),
        Err(stop) => return ssh::stopped(ctx, stop),
    };

    let session = match ssh::guard(ctx, deadline, ssh::open(ctx, integration)).await {
        Ok(opened) => match opened? {
            Some(session) => session,
            None => return Ok(Some(1)),
        },
        Err(stop) => return ssh::stopped(ctx, stop),
    };
    let sftp = match ssh::guard(ctx, deadline, open_sftp(&session)).await {
        Ok(Ok(sftp)) => Some(sftp),
        Ok(Err(message)) => {
            ctx.log
                .write("err", &format!("O servidor nao abriu o SFTP: {message}"))?;
            None
        }
        Err(stop) => {
            ssh::disconnect(&session).await;
            return ssh::stopped(ctx, stop);
        }
    };
    let mut pending_upload = None;
    let result = match &sftp {
        None => Ok(Ok(Some(1))),
        Some(sftp) => {
            let mut remote = Remote {
                sftp,
                options: &options,
                chmod: &chmod,
            };
            ssh::guard(
                ctx,
                deadline,
                transfer::run_plan(
                    ctx,
                    &options,
                    &mut remote,
                    &plan,
                    &mut stats,
                    &mut pending_upload,
                ),
            )
            .await
        }
    };
    if let Some(sftp) = &sftp {
        // O guard pode descartar a transferencia antes de ela publicar o arquivo.
        if let Some(temp) = pending_upload {
            let _ = tokio::time::timeout(Duration::from_secs(2), sftp.remove_file(temp)).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), sftp.close()).await;
    }
    ssh::disconnect(&session).await;

    transfer::finish(ctx, result, &stats, started, &plan).await
}

fn endpoint(integration: &Integration) -> serde_json::Value {
    serde_json::json!(["host", "port", "username"].map(|key| integration.settings.get(key)))
}

struct Chmod {
    files: Option<u32>,
    dirs: Option<u32>,
}

impl Chmod {
    fn read(ctx: &ActionCtx<'_>) -> Result<Self, String> {
        Ok(Self {
            files: transfer::mode(&ctx.param("chmod_files"), "chmod_files")?,
            dirs: transfer::mode(&ctx.param("chmod_dirs"), "chmod_dirs")?,
        })
    }
}

async fn open_sftp(session: &ssh::Session) -> Result<SftpSession, String> {
    let channel = session
        .channel_open_session()
        .await
        .map_err(|error| error.to_string())?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| error.to_string())?;
    SftpSession::new(channel.into_stream())
        .await
        .map_err(|error| error.to_string())
}

/// Lado remoto da transferencia.
struct Remote<'a> {
    sftp: &'a SftpSession,
    options: &'a Options,
    chmod: &'a Chmod,
}

fn not_found(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}

fn mode_attrs(mode: u32) -> FileAttributes {
    FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::empty()
    }
}

impl Remote<'_> {
    /// Troca sem posix-rename (o rename do SFTP v3 nao substitui um arquivo existente): o antigo
    /// vira uma copia .deployer-<hex>.tmp, o novo entra no lugar e so entao a copia e apagada.
    /// Se o novo nao entrar, a copia volta para o lugar; o antigo nunca e apagado antes. Durante
    /// a troca o temporario sai de `pending` (como no FTP): parar no meio pode deixar o antigo so
    /// na copia, e o temporario e o unico arquivo novo.
    async fn replace(
        &self,
        temp: &str,
        remote: &str,
        pending: &mut Option<String>,
    ) -> Result<(), String> {
        let backup = transfer::temp_name(remote)?;
        *pending = None;
        if let Err(error) = self.sftp.rename(remote, backup.as_str()).await {
            // O antigo continua no lugar: o temporario volta a ser descartavel.
            *pending = Some(temp.to_owned());
            return Err(format!("Falha ao publicar {remote}: {error}"));
        }
        let error = match self.sftp.rename(temp, remote).await {
            Ok(()) => {
                // Falhar aqui deixa so a copia .deployer-*.tmp (documentado no README).
                let _ = self.sftp.remove_file(backup.as_str()).await;
                return Ok(());
            }
            Err(error) => error,
        };
        // O novo nao entrou: devolve o antigo; o temporario e apagado como pendente.
        *pending = Some(temp.to_owned());
        match self.sftp.rename(backup.as_str(), remote).await {
            Ok(()) => Err(format!("Falha ao publicar {remote}: {error}")),
            Err(_) => Err(format!(
                "Falha ao publicar {remote}: {error} (o arquivo antigo ficou em {backup})"
            )),
        }
    }

    async fn inspect(&self, path: &str) -> Result<Option<FileAttributes>, String> {
        match self.sftp.symlink_metadata(path).await {
            Ok(attrs) if attrs.is_symlink() => {
                Err(format!("Recusado: {path} é link simbólico no servidor"))
            }
            Ok(attrs) => Ok(Some(attrs)),
            Err(error) if not_found(&error) => Ok(None),
            Err(error) => Err(format!("Falha ao inspecionar {path}: {error}")),
        }
    }
}

impl RemoteDir for Remote<'_> {
    /// Cria a pasta remota e as que faltam acima dela.
    async fn ensure_dir(&mut self, dir: &str) -> Result<(), String> {
        for path in remote_ancestors(dir) {
            if let Some(attrs) = self.inspect(path).await? {
                if attrs.permissions.is_some() && !attrs.is_dir() {
                    return Err(format!("{path} existe no servidor e não é uma pasta"));
                }
                continue;
            }
            if let Err(error) = self.sftp.create_dir(path).await {
                // Outra conexao pode ter criado no meio tempo.
                let exists = self
                    .inspect(path)
                    .await?
                    .is_some_and(|attrs| attrs.is_dir());
                if !exists {
                    return Err(format!("Falha ao criar a pasta {path}: {error}"));
                }
            } else if let Some(mode) = self.chmod.dirs {
                self.sftp
                    .set_metadata(path, mode_attrs(mode))
                    .await
                    .map_err(|error| format!("Falha no chmod da pasta {path}: {error}"))?;
            }
        }
        Ok(())
    }

    async fn upload(
        &mut self,
        rel: &str,
        local: &Path,
        pending_upload: &mut Option<String>,
    ) -> Result<(), String> {
        let remote = self.options.remote(rel);
        let mut input = tokio::fs::File::open(local)
            .await
            .map_err(|error| format!("Falha ao abrir {}: {error}", local.display()))?;
        if let Some(parent) = remote_parent(&remote) {
            self.ensure_dir(parent).await?;
        }
        self.inspect(&remote).await?;
        let temp = transfer::temp_name(&remote)?;
        *pending_upload = Some(temp.clone());
        let mut output = self
            .sftp
            .create(temp.as_str())
            .await
            .map_err(|error| format!("Falha ao criar {remote}: {error}"))?;
        let mut buffer = vec![0; CHUNK];
        loop {
            let read = input
                .read(&mut buffer)
                .await
                .map_err(|error| format!("Falha ao ler {}: {error}", local.display()))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read])
                .await
                .map_err(|error| format!("Falha ao gravar {remote}: {error}"))?;
        }
        output
            .shutdown()
            .await
            .map_err(|error| format!("Falha ao gravar {remote}: {error}"))?;
        if let Some(mode) = self.chmod.files {
            self.sftp
                .set_metadata(temp.as_str(), mode_attrs(mode))
                .await
                .map_err(|error| format!("Falha no chmod de {remote}: {error}"))?;
        }
        let existing = self.inspect(&remote).await?;
        // Uma pasta no lugar do arquivo nunca e substituida (a troca sem posix-rename a moveria).
        if existing.as_ref().is_some_and(|attrs| attrs.is_dir()) {
            return Err(format!(
                "Falha ao publicar {remote}: existe no servidor e é uma pasta"
            ));
        }
        if !self
            .sftp
            .posix_rename(temp.as_str(), remote.as_str())
            .await
            .map_err(|error| format!("Falha ao publicar {remote}: {error}"))?
        {
            match existing {
                // Nada a substituir: o rename simples basta.
                None => self
                    .sftp
                    .rename(temp.as_str(), remote.as_str())
                    .await
                    .map_err(|error| format!("Falha ao publicar {remote}: {error}"))?,
                Some(_) => self.replace(&temp, &remote, pending_upload).await?,
            }
        }
        *pending_upload = None;
        Ok(())
    }

    /// Apaga um arquivo; Ok(false) se ele ja nao existia.
    async fn delete(&mut self, rel: &str) -> Result<bool, String> {
        let remote = self.options.remote(rel);
        for path in remote_ancestors(&remote) {
            if self.inspect(path).await?.is_none() {
                return Ok(false);
            }
        }
        match self.sftp.remove_file(remote.as_str()).await {
            Ok(()) => Ok(true),
            Err(error) if not_found(&error) => Ok(false),
            Err(error) => Err(format!("Falha ao apagar {remote}: {error}")),
        }
    }

    /// Arquivos e pastas sob target (sem .git e sem os ignorados).
    async fn list(&mut self) -> Result<Listing, String> {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        let mut kept = 0;
        let mut ancestor = Some(self.options.target.as_str());
        while let Some(path) = ancestor {
            match self.sftp.symlink_metadata(path).await {
                Ok(meta) if meta.is_symlink() => {
                    return Ok(Listing {
                        files,
                        dirs,
                        kept: 1,
                    });
                }
                Ok(_) => {}
                Err(error) if not_found(&error) => {
                    return Ok(Listing {
                        files,
                        dirs,
                        kept: 0,
                    });
                }
                Err(error) => return Err(format!("Falha ao inspecionar {path}: {error}")),
            }
            ancestor = remote_parent(path);
        }
        let mut stack = vec![String::new()];
        while let Some(rel_dir) = stack.pop() {
            let path = self.options.remote(&rel_dir);
            let entries = match self.sftp.read_dir(path.as_str()).await {
                Ok(entries) => entries,
                // Target ainda nao existe: nada a apagar.
                Err(error) if rel_dir.is_empty() && not_found(&error) => break,
                Err(error) => return Err(format!("Falha ao listar {path}: {error}")),
            };
            for entry in entries {
                let name = entry.file_name().to_string();
                // Nome com separador nao e um item desta pasta: nunca vira caminho a apagar.
                if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                    continue;
                }
                let rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                if self.options.ignore.matches(&rel) {
                    continue;
                }
                if entry.file_type().is_symlink() {
                    kept += 1;
                } else if entry.file_type().is_dir() {
                    dirs.push(rel.clone());
                    stack.push(rel);
                } else {
                    files.push(rel);
                }
            }
        }
        files.sort();
        Ok(Listing { files, dirs, kept })
    }

    async fn remove_dir(&mut self, rel: &str) -> bool {
        self.sftp.remove_dir(self.options.remote(rel)).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::IntegrationKind;
    use std::path::PathBuf;

    #[test]
    fn chave_do_destino_sftp_nao_muda() {
        let mut integration = Integration {
            id: 7,
            project_id: None,
            kind: IntegrationKind::Ssh,
            name: "Servidor".into(),
            settings: [
                ("host".into(), "srv01".into()),
                ("port".into(), "22".into()),
                ("username".into(), "deploy".into()),
            ]
            .into(),
            secrets: Default::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let options = Options {
            source: PathBuf::from("/repo/public"),
            target: "/site".into(),
            changed_only: true,
            delete_removed: false,
            ignore: transfer::Ignore::new("").unwrap(),
        };
        let dest =
            transfer::Destination::new("sftp", &integration, endpoint(&integration), &options);
        assert_eq!(
            dest.key,
            r#"sftp|[7,["srv01","22","deploy"],"/repo/public","/site"]"#
        );
        assert_eq!(dest.label, "Servidor:/site");

        integration.settings.remove("port");
        let dest =
            transfer::Destination::new("sftp", &integration, endpoint(&integration), &options);
        assert_eq!(
            dest.key,
            r#"sftp|[7,["srv01",null,"deploy"],"/repo/public","/site"]"#
        );
    }

    struct SftpComLinks;

    impl russh_sftp::server::Handler for SftpComLinks {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn lstat(
            &mut self,
            id: u32,
            path: russh_sftp::protocol::SftpString,
        ) -> Result<russh_sftp::protocol::Attrs, Self::Error> {
            let mode = match path.to_string().as_str() {
                "/site" | "/site/sub" => 0o040755,
                "/site/arquivo" | "/site/sub/link" => 0o120777,
                _ => return Err(StatusCode::NoSuchFile),
            };
            Ok(russh_sftp::protocol::Attrs {
                id,
                attrs: mode_attrs(mode),
            })
        }
    }

    #[tokio::test]
    async fn sftp_recusa_links_remotos_em_upload_pasta_e_delete() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(russh_sftp::server::run(server, SftpComLinks));
        let sftp = SftpSession::new(client).await.unwrap();
        let local = tempfile::NamedTempFile::new().unwrap();
        let options = Options {
            source: local.path().parent().unwrap().to_owned(),
            target: "/site".into(),
            changed_only: true,
            delete_removed: false,
            ignore: transfer::Ignore::new("").unwrap(),
        };
        let chmod = Chmod {
            files: None,
            dirs: None,
        };
        let mut remote = Remote {
            sftp: &sftp,
            options: &options,
            chmod: &chmod,
        };

        for (result, link) in [
            (
                remote.upload("arquivo", local.path(), &mut None).await,
                "/site/arquivo",
            ),
            (
                remote
                    .upload("sub/link/nova/arquivo", local.path(), &mut None)
                    .await,
                "/site/sub/link",
            ),
            (
                remote.ensure_dir("/site/sub/link/nova").await,
                "/site/sub/link",
            ),
            (
                remote.delete("sub/link/arquivo").await.map(|_| ()),
                "/site/sub/link",
            ),
            (remote.delete("arquivo").await.map(|_| ()), "/site/arquivo"),
        ] {
            assert_eq!(
                result.unwrap_err(),
                format!("Recusado: {link} é link simbólico no servidor")
            );
        }
    }
}
