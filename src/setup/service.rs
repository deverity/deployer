use super::tools;
use anyhow::{Context, Result, anyhow, ensure};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

#[derive(Serialize)]
pub(super) struct Service {
    platform: &'static str,
    kind: &'static str,
    filename: &'static str,
    pub(super) content: String,
    instructions: &'static str,
    warnings: Vec<String>,
}

fn windows_user() -> Option<String> {
    let domain = std::env::var("USERDOMAIN").ok()?;
    let username = std::env::var("USERNAME").ok()?;
    if domain.is_empty() || username.is_empty() {
        return None;
    }
    Some(format!(r"{domain}\{username}"))
}

async fn service_user(windows: bool) -> Result<String> {
    if windows && let Some(user) = windows_user() {
        return Ok(user);
    }
    let (program, args): (_, &[_]) = if windows {
        (tools::windows_whoami(), &[])
    } else {
        ("id".into(), &["-un"])
    };
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tools::command(program).args(args).output(),
    )
    .await??;
    ensure!(
        output.status.success(),
        "nao foi possivel identificar o usuario do servico"
    );
    let user = String::from_utf8_lossy(&output.stdout);
    let user = user.trim();
    ensure!(!user.is_empty(), "usuario do servico vazio");
    Ok(user.to_owned())
}

pub(super) async fn generate(data: &Path) -> Result<Service> {
    let windows = cfg!(windows);
    let user = service_user(windows).await?;
    let exe = std::env::current_exe().context("localizando o executavel atual")?;
    let cwd = std::env::current_dir().context("localizando o diretorio de trabalho")?;
    let path = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("caminho do servico nao e UTF-8: {}", path.display()))
    };
    let (exe, cwd, data) = (path(&exe)?, path(&cwd)?, path(data)?);
    if windows {
        return Ok(windows_task(&exe, &cwd, &data, &user));
    }
    ensure!(
        !cwd.contains(['\n', '\r']) && cwd.trim_end() == cwd,
        "diretorio de trabalho incompativel com systemd"
    );
    Ok(systemd(&exe, &cwd, &data, &user, std::env::consts::OS))
}

fn systemd_arg(value: &str) -> String {
    format!(
        r#""{}""#,
        value
            .replace('\\', r"\\")
            .replace('"', r#"\""#)
            .replace('%', "%%")
            .replace('\n', r"\n")
            .replace('\r', r"\r")
    )
}

pub(super) fn systemd(
    exe: &str,
    cwd: &str,
    data: &str,
    user: &str,
    platform: &'static str,
) -> Service {
    let mut warnings = vec![format!(
        "O servico roda como o usuario '{user}'; as acoes usam as chaves SSH e credenciais git dele."
    )];
    if user == "root" {
        warnings
            .push("Configure um usuario dedicado no campo User= em vez de rodar como root.".into());
    }
    if platform != "linux" {
        warnings.push("Esta unit requer um host com systemd.".into());
    }
    // WorkingDirectory= recebe um caminho literal; ExecStart= tem regras proprias de argumentos.
    let cwd = cwd.replace('%', "%%");
    let exe = systemd_arg(exe);
    let data = systemd_arg(&data.replace('$', "$$"));
    Service {
        platform,
        kind: "systemd",
        filename: "deployer.service",
        content: format!(
            "[Unit]\nDescription=Deployer\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nUser={user}\nWorkingDirectory={cwd}\nExecStart={exe} --data {data}\nRestart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n"
        ),
        instructions: "sudo cp deployer.service /etc/systemd/system/ && sudo systemctl daemon-reload && sudo systemctl enable --now deployer",
        warnings,
    }
}

fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn windows_arg(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        let count = if ch == '"' {
            2 * backslashes + 1
        } else {
            backslashes
        };
        quoted.extend(std::iter::repeat_n('\\', count));
        quoted.push(ch);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', 2 * backslashes));
    quoted.push('"');
    quoted
}

pub(super) fn windows_task(exe: &str, cwd: &str, data: &str, user: &str) -> Service {
    let exe = ps_literal(exe);
    let cwd = ps_literal(cwd);
    let args = ps_literal(&format!("--data {}", windows_arg(data)));
    let user = ps_literal(user);
    Service {
        platform: "windows",
        kind: "windows-task",
        filename: "instalar-servico.ps1",
        content: format!(
            concat!(
                "$ErrorActionPreference = 'Stop'\n",
                "# Login com senha guardada: a tarefa enxerga o Gerenciador de Credenciais do Windows\n",
                "# (git por HTTPS) e pastas de rede. A senha fica guardada pelo Agendador de Tarefas.\n",
                "$credential = Get-Credential -UserName {user} -Message 'Senha da conta que vai rodar o Deployer'\n",
                "if (-not $credential) {{ throw 'Instalacao cancelada.' }}\n",
                "$action = New-ScheduledTaskAction -Execute {exe} -Argument {args} -WorkingDirectory {cwd}\n",
                "$trigger = New-ScheduledTaskTrigger -AtStartup\n",
                "$settings = New-ScheduledTaskSettingsSet -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)\n",
                "# Sem elevacao: as acoes rodam com as permissoes normais da conta.\n",
                "# Se alguma acao precisar de administrador, troque Limited por Highest.\n",
                "Register-ScheduledTask -TaskName 'Deployer' -Action $action -Trigger $trigger -Settings $settings -User $credential.UserName -Password $credential.GetNetworkCredential().Password -RunLevel Limited -Force | Out-Null\n",
                "Start-ScheduledTask -TaskName 'Deployer'\n",
            ),
            exe = exe,
            args = args,
            cwd = cwd,
            user = user
        ),
        instructions: "Execute num PowerShell como administrador: powershell -ExecutionPolicy Bypass -File instalar-servico.ps1",
        warnings: vec![
            "Pare o deployer aberto agora antes de iniciar a tarefa (mesma porta).".into(),
            "O script pede a senha da conta. Se a senha mudar, rode o script de novo.".into(),
            "A tarefa roda sem elevacao; troque Limited por Highest no script so se alguma acao exigir administrador.".into(),
        ],
    }
}
