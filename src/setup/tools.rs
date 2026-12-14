use super::config;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::process::Command;

pub(super) struct Tool {
    pub id: &'static str,
    name: &'static str,
    purpose: &'static str,
    args: &'static [&'static str],
    packages: [Option<&'static str>; 4],
    known: Option<(&'static str, &'static str)>,
}

pub(super) const CATALOG: &[Tool] = &[
    Tool {
        id: "git",
        name: "Git",
        purpose: "Baixar o código e calcular as mudanças",
        args: &["--version"],
        packages: [Some("Git.Git"), Some("git"), Some("git"), Some("git")],
        known: Some(("ProgramFiles", r"Git\cmd\git.exe")),
    },
    Tool {
        id: "bash",
        name: "Bash",
        purpose: "Executar ações de shell",
        args: &["--version"],
        packages: [Some("Git.Git"), Some("bash"), Some("bash"), Some("bash")],
        known: Some(("ProgramFiles", r"Git\bin\bash.exe")),
    },
    Tool {
        id: "pwsh",
        name: "PowerShell 7",
        purpose: "Executar ações PowerShell",
        args: &[
            "-NoProfile",
            "-Command",
            "$PSVersionTable.PSVersion.ToString()",
        ],
        packages: [Some("Microsoft.PowerShell"), None, None, None],
        known: Some(("ProgramFiles", r"PowerShell\7\pwsh.exe")),
    },
    Tool {
        id: "node",
        name: "Node.js",
        purpose: "Executar scripts e builds JavaScript",
        args: &["--version"],
        packages: [
            Some("OpenJS.NodeJS.LTS"),
            Some("nodejs"),
            Some("nodejs"),
            Some("nodejs"),
        ],
        known: Some(("ProgramFiles", r"nodejs\node.exe")),
    },
    Tool {
        id: "php",
        name: "PHP",
        purpose: "Rodar composer e bin/cake (modelo Deploy CakePHP)",
        args: &["-r", "echo PHP_VERSION;"],
        packages: [None, Some("php-cli"), Some("php-cli"), Some("php84")],
        known: None,
    },
    Tool {
        id: "composer",
        name: "Composer",
        purpose: "Instalar dependências PHP",
        args: &["--version", "--no-ansi"],
        packages: [None, Some("composer"), Some("composer"), Some("composer")],
        known: Some(("ProgramData", r"ComposerSetup\bin\composer.bat")),
    },
];

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Manager {
    Winget,
    Apt,
    Dnf,
    Apk,
}

impl Manager {
    fn program(self) -> &'static str {
        match self {
            Self::Winget => "winget",
            Self::Apt => "apt-get",
            Self::Dnf => "dnf",
            Self::Apk => "apk",
        }
    }
}

pub(super) fn install_steps(
    tool: &Tool,
    manager: Manager,
    is_root: bool,
) -> Option<Vec<Vec<String>>> {
    let package = tool.packages[manager as usize]?;
    let step = |args: &[&str]| {
        let sudo = !is_root && !matches!(manager, Manager::Winget);
        ["sudo", "-n"]
            .into_iter()
            .take(if sudo { 2 } else { 0 })
            .chain([manager.program()])
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect()
    };
    Some(match manager {
        Manager::Winget => vec![step(&[
            "install",
            "--id",
            package,
            "-e",
            "--silent",
            "--accept-source-agreements",
            "--accept-package-agreements",
            "--disable-interactivity",
        ])],
        Manager::Apt => vec![step(&["update"]), step(&["install", "-y", package])],
        Manager::Dnf => vec![step(&["install", "-y", package])],
        Manager::Apk => vec![step(&["add", package])],
    })
}

pub(super) fn display_steps(steps: &[Vec<String>]) -> String {
    steps
        .iter()
        .map(|step| step.join(" "))
        .collect::<Vec<_>>()
        .join(" && ")
}

#[derive(Serialize)]
struct Install {
    available: bool,
    command: Option<String>,
    manual: Option<&'static str>,
}

#[derive(Serialize)]
pub(super) struct ToolInfo {
    id: &'static str,
    name: &'static str,
    purpose: &'static str,
    level: &'static str,
    found: bool,
    usable: bool,
    needs_path: bool,
    path: Option<PathBuf>,
    version: Option<String>,
    install: Install,
}

impl Tool {
    fn manual(&self) -> &'static str {
        match (self.id, cfg!(windows)) {
            ("pwsh", false) => {
                "https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-linux"
            }
            ("php", true) => {
                "https://windows.php.net/download/ (descompacte e adicione a pasta ao PATH)"
            }
            ("composer", _) => "https://getcomposer.org/download/",
            _ => "Instale a ferramenta manualmente e adicione a pasta ao PATH.",
        }
    }
}

pub(super) struct Host {
    pub manager: Option<Manager>,
    pub can_elevate: bool,
    pub is_root: bool,
}

impl Host {
    pub async fn detect(dirs: &[PathBuf]) -> Self {
        let windows = cfg!(windows);
        let managers: &[_] = if windows {
            &[Manager::Winget]
        } else {
            &[Manager::Apt, Manager::Dnf, Manager::Apk]
        };
        let manager = managers
            .iter()
            .copied()
            .find(|pm| find(pm.program(), dirs, windows, None, &Path::is_file).is_some());
        let (can_elevate, is_root) = if windows {
            let (identity, session) = tokio::join!(
                probe(windows_whoami(), &["/user", "/fo", "csv", "/nh"]),
                probe("net", &["session"]),
            );
            let ordinary_user = identity.is_some_and(|output| {
                windows_user_sid(&String::from_utf8_lossy(&output.stdout))
                    .is_some_and(|sid| sid != "S-1-5-18")
            });
            let system_user = std::env::var("USERNAME")
                .is_ok_and(|name| name.eq_ignore_ascii_case("SYSTEM") || name.ends_with('$'));
            (!system_user && ordinary_user && session.is_some(), false)
        } else {
            let is_root = probe("id", &["-u"])
                .await
                .is_some_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "0");
            (
                is_root || probe("sudo", &["-n", "true"]).await.is_some(),
                is_root,
            )
        };
        Self {
            manager,
            can_elevate,
            is_root,
        }
    }

    pub fn steps(&self, tool: &Tool) -> Option<Vec<Vec<String>>> {
        install_steps(tool, self.manager?, self.is_root)
    }
}

pub(super) fn process_dirs(extra: &[String]) -> Vec<PathBuf> {
    let original = config::original_path();
    extra
        .iter()
        .map(PathBuf::from)
        .chain(std::env::split_paths(&original))
        .collect()
}

fn normalized(dir: &Path) -> String {
    dir.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

fn find(
    name: &str,
    dirs: &[PathBuf],
    windows: bool,
    system32: Option<&Path>,
    is_file: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let bash = windows && matches!(name, "bash" | "sh");
    let system32 = system32.map(normalized);
    let extensions: &[_] = if windows {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    dirs.iter()
        .filter(|dir| {
            if !bash {
                return true;
            }
            let dir = normalized(dir);
            !dir.is_empty() && system32.as_ref() != Some(&dir) && !dir.contains("windowsapps")
        })
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
        })
        .find(|path| is_file(path))
}

pub(super) fn locate(
    name: &str,
    process: &[PathBuf],
    registry: &[PathBuf],
    known: Option<PathBuf>,
    windows: bool,
    system32: Option<&Path>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<(PathBuf, bool)> {
    find(name, process, windows, system32, &is_file)
        .map(|path| (path, true))
        .or_else(|| {
            if !windows {
                return None;
            }
            let known = known.filter(|path| is_file(path));
            if matches!(name, "bash" | "sh") && known.is_some() {
                return known.map(|path| (path, true));
            }
            find(name, registry, windows, system32, &is_file)
                .or(known)
                .map(|path| (path, false))
        })
}

fn system32() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32"))
}

pub(super) fn windows_whoami() -> PathBuf {
    system32().map_or_else(|| PathBuf::from("whoami.exe"), |dir| dir.join("whoami.exe"))
}

/// icacls da pasta do sistema, nao o primeiro do PATH (que inclui as pastas extras).
#[cfg(windows)]
pub(super) fn windows_icacls() -> PathBuf {
    system32().map_or_else(|| PathBuf::from("icacls.exe"), |dir| dir.join("icacls.exe"))
}

pub(super) fn windows_user_sid(output: &str) -> Option<&str> {
    let (_, sid) = output.trim().rsplit_once(',')?;
    let sid = sid.trim_matches('"');
    let numbers = sid.strip_prefix("S-")?;
    numbers
        .split('-')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .then_some(sid)
}

fn known_path(variable: &str, relative: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(|dir| PathBuf::from(dir).join(relative))
}

pub(crate) fn windows_shell(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = std::env::split_paths(&path).collect();
    let relative = format!(r"Git\bin\{name}.exe");
    locate(
        name,
        &dirs,
        &[],
        known_path("ProgramFiles", &relative),
        true,
        system32().as_deref(),
        Path::is_file,
    )
    .map(|(path, _)| path)
}

pub(super) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .env_remove("DEPLOYER_TOKEN");
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

async fn probe(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Option<Output> {
    tokio::time::timeout(Duration::from_secs(5), command(program).args(args).output())
        .await
        .ok()?
        .ok()
        .filter(|output| output.status.success())
}

fn version(text: &str) -> Option<&str> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .flat_map(|part| part.split(".."))
        .map(|part| part.trim_matches('.'))
        .find(|part| part.contains('.'))
}

async fn registry_path() -> Vec<PathBuf> {
    let Some(output) = probe(
        "powershell",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
         [Environment]::GetEnvironmentVariable('Path','Machine'); \
         [Environment]::GetEnvironmentVariable('Path','User')",
        ],
    )
    .await
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .flat_map(|line| std::env::split_paths(line).collect::<Vec<_>>())
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

pub(super) async fn detect(dirs: &[PathBuf]) -> Vec<ToolInfo> {
    let windows = cfg!(windows);
    let registry = async {
        if !windows {
            return Vec::new();
        }
        registry_path().await
    };
    let (host, registry) = tokio::join!(Host::detect(dirs), registry);
    let system = system32();
    futures::future::join_all(CATALOG.iter().map(|tool| {
        let known = tool
            .known
            .and_then(|(var, relative)| known_path(var, relative));
        let found = if windows && matches!(tool.id, "bash" | "sh") {
            crate::runs::runner::shell::resolve_program(tool.id)
                .map(|path| (path, true))
                .or_else(|| {
                    find(
                        tool.id,
                        &registry,
                        windows,
                        system.as_deref(),
                        &Path::is_file,
                    )
                    .map(|path| (path, false))
                })
        } else {
            locate(
                tool.id,
                dirs,
                &registry,
                known,
                windows,
                system.as_deref(),
                Path::is_file,
            )
        };
        let steps = host.steps(tool);
        let available = host.can_elevate && steps.is_some();
        async move {
            let (path, usable) = found.map_or((None, false), |(path, usable)| (Some(path), usable));
            let mut detected = None;
            if let Some(path) = &path
                && let Some(output) = probe(path, tool.args).await
            {
                detected = version(&String::from_utf8_lossy(&output.stdout))
                    .map(str::to_owned)
                    .or_else(|| {
                        version(&String::from_utf8_lossy(&output.stderr)).map(str::to_owned)
                    });
            }
            ToolInfo {
                id: tool.id,
                name: tool.name,
                purpose: tool.purpose,
                level: if matches!(tool.id, "git" | "bash") || (windows && tool.id == "pwsh") {
                    "required"
                } else {
                    "optional"
                },
                found: path.is_some(),
                usable,
                needs_path: path.is_some() && !usable,
                path,
                version: detected,
                install: Install {
                    available,
                    command: steps.as_deref().map(display_steps),
                    manual: steps.is_none().then(|| tool.manual()),
                },
            }
        }
    }))
    .await
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn extrai_primeira_versao() {
        assert_eq!(version("git version 2.47.0.windows.1"), Some("2.47.0"));
        assert_eq!(version("build 12..v3.1"), Some("3.1"));
        assert_eq!(version("Node 20."), None);
    }
}
