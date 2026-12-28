//! Trusted, project-scoped extension inventory. Nothing from a checkout is
//! registered just because it exists. Only the current dispatch owns a selection.
use crate::harness::{NativeOperation, Provider, Turn};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};
use tokio::process::Command;

mod inventory;
mod payload;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub skills: Vec<PathBuf>,
    pub plugins: Vec<PathBuf>,
    pub mcp: Vec<Server>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub name: String,
    pub command: PathBuf,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub title: String,
    pub detail: String,
    pub kind: String,
    pub selection: Option<Selection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selection {
    root: PathBuf,
    provider: Provider,
    source: Option<String>,
    target: Target,
    fingerprint: blake3::Hash,
    snapshot: Option<payload::Snapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Target {
    Skill {
        name: String,
        path: PathBuf,
    },
    Mcp {
        server: String,
        tool: String,
        command: PathBuf,
    },
}

impl Entry {
    pub fn description(&self, interactive: bool) -> String {
        if let Some(Target::Mcp { .. }) = self.selection.as_ref().map(|s| &s.target) {
            let policy = if interactive {
                "One offline call with your approval"
            } else {
                "Sending allows one offline call"
            };
            format!("{policy} · {}", self.detail)
        } else {
            self.detail.clone()
        }
    }
}

impl Selection {
    pub fn title(&self) -> String {
        let title = match &self.target {
            Target::Skill { name, .. } => format!("${name}"),
            Target::Mcp { server, tool, .. } => format!("{server} · {tool}"),
        };
        match &self.source {
            Some(plugin) => format!("{plugin} / {title}"),
            None => title,
        }
    }
}

impl Config {
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.plugins.is_empty() && self.mcp.is_empty()
    }
}

pub fn discover(root: &Path, provider: Provider, config: &Config) -> Result<Vec<Entry>> {
    ensure!(
        root.is_dir() && root.canonicalize()? == root,
        "Choose a canonical local project"
    );
    if provider != Provider::Codex || config.is_empty() {
        return Ok(vec![Entry {
            title: format!("{provider:?} extensions"),
            detail: if provider == Provider::Codex {
                "No extensions allowed by this project's trusted profile.".into()
            } else {
                "Disabled in Mark's isolated client. Select Codex for approved local skills and MCP tools.".into()
            },
            kind: "Unavailable".into(),
            selection: None,
        }]);
    }
    inventory::read(root, config)
}

pub fn prepare(turn: &mut Turn, selection: &Selection, config: &Config) -> Result<()> {
    ensure!(
        !turn.options.read_only
            && matches!(turn.options.operation, NativeOperation::Message)
            && turn.provider == selection.provider
            && turn.cwd == selection.root
            && turn.options.skill.is_none()
            && turn.options.mcp.is_none(),
        "Select this extension for a message in its original project and provider"
    );
    ensure!(
        discover(&turn.cwd, turn.provider, config)?
            .iter()
            .any(|entry| entry.selection.as_ref() == Some(selection)),
        "This extension changed or is no longer allowed. Refresh and select it again."
    );
    let snapshot = payload::Snapshot::prepare(selection)?;
    match &selection.target {
        Target::Skill { name, .. } => {
            turn.options.skill = Some((name.clone(), snapshot.path().join("SKILL.md")))
        }
        Target::Mcp { server, tool, .. } => {
            turn.options.mcp = Some((server.clone(), tool.clone()));
            let approval = if turn.options.full_access() {
                "One call is authorized."
            } else {
                "One call is available with explicit approval."
            };
            turn.prompt.push_str(&format!(
                "\n\nFor this message, use the local MCP tool `{tool}` from server `{server}`. {approval}"
            ));
        }
    }
    turn.options.extension = Some(Selection {
        snapshot: Some(snapshot),
        ..selection.clone()
    });
    Ok(())
}

pub fn configure(cmd: &mut Command, turn: &Turn) -> Result<()> {
    let Some(selection) = turn.options.extension.as_ref() else {
        ensure!(
            turn.options.mcp.is_none() && turn.options.skill.is_none(),
            "Select a trusted extension first"
        );
        return Ok(());
    };
    ensure!(
        turn.cwd == selection.root
            && turn.provider == Provider::Codex
            && matches!(turn.options.operation, NativeOperation::Message),
        "Extension does not belong to this message"
    );
    let snapshot = selection
        .snapshot
        .as_ref()
        .context("Confirm the extension for this message")?;
    match &selection.target {
        Target::Skill { name, .. } => {
            let path = snapshot.path().join("SKILL.md");
            ensure!(
                turn.options.mcp.is_none()
                    && turn
                        .options
                        .skill
                        .as_ref()
                        .is_some_and(|(n, p)| n == name && *p == path)
                    && payload::skill(&path, None)? == selection.fingerprint,
                "Skill changed during startup"
            );
            // Codex 0.172.0 also uses this flag to build the host catalog
            // for explicit skill input. Verify the isolated catalog before
            // opening any thread. Keep it off for all other messages.
            cmd.args(["-c", "skills.include_instructions=true"]);
        }
        Target::Mcp { server, tool, .. } => {
            let path = snapshot.path().join("server");
            ensure!(
                turn.options.skill.is_none()
                    && turn
                        .options
                        .mcp
                        .as_ref()
                        .is_some_and(|(s, t)| s == server && t == tool)
                    && payload::executable(&path, None)? == selection.fingerprint,
                "MCP server changed during startup"
            );
            // The client's own sandbox allows repository access and sign-in.
            // The nested server gets only its executable, a runtime and pipes.
            let args = [
                "--die-with-parent",
                "--unshare-all",
                "--new-session",
                "--clearenv",
                "--setenv",
                "PATH",
                "/usr/bin",
                "--setenv",
                "HOME",
                "/tmp",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/lib64",
                "/lib64",
                "--symlink",
                "usr/lib",
                "/lib",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
                "--ro-bind",
                path.to_str().context("Expected a UTF-8 snapshot path")?,
                "/tool",
                "--chdir",
                "/tmp",
                "--",
                "/tool",
            ];
            let args = serde_json::to_string(&args)?;
            // Server and tool are validated ASCII identifiers, never paths or
            // arbitrary text. No command line is interpreted by a shell.
            cmd.arg("-c").arg(format!(
                r#"mcp_servers={{{server}={{command="/usr/bin/bwrap",args={args},enabled_tools=["{tool}"],default_tools_approval_mode="prompt",startup_timeout_sec=6,tool_timeout_sec=30}}}}"#
            ));
        }
    };
    Ok(())
}

/// Codex recursively merges TOML tables. An empty command-line table
/// cannot erase a system-level server or its arguments. Decline that
/// combination instead of hiding a machine's managed policy.
fn check_system_servers(path: &Path) -> Result<()> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => anyhow::bail!("Cannot verify system Codex settings at {}", path.display()),
    };
    const LIMIT: u64 = 2 * 1024 * 1024;
    let message = || format!("Cannot verify system Codex settings at {}", path.display());
    let mut raw = String::new();
    ensure!(file.metadata()?.is_file(), "{}", message());
    let read = file
        .take(LIMIT + 1)
        .read_to_string(&mut raw)
        .map_err(|_| anyhow::anyhow!(message()))?;
    ensure!((read as u64) <= LIMIT, "{}", message());
    // TOML diagnostics can include private lines. Return only the file path.
    let config: toml::Table = toml::from_str(&raw).map_err(|_| anyhow::anyhow!(message()))?;
    let has_servers = |entry: &toml::Table| {
        entry
            .get("mcp_servers")
            .is_some_and(|spec| spec.as_table().is_none_or(|servers| !servers.is_empty()))
    };
    let inherited = has_servers(&config)
        || config
            .get("profiles")
            .and_then(toml::Value::as_table)
            .is_some_and(|profiles| {
                profiles
                    .values()
                    .filter_map(toml::Value::as_table)
                    .any(has_servers)
            });
    ensure!(
        !inherited,
        "System MCP servers in {} cannot be isolated for this project. Check the managed configuration with your administrator.",
        path.display()
    );
    Ok(())
}

/// Invoked while Bubblewrap options are still being built. Host discovery
/// consults .agents even for otherwise untrusted repositories.
pub fn isolate(
    cmd: &mut Command,
    cwd: &Path,
    home: &Path,
    state: &Path,
    extension: Option<&Selection>,
) -> Result<()> {
    for system in ["/etc/codex/config.toml", "/etc/codex/managed_config.toml"] {
        check_system_servers(Path::new(system))?;
    }
    for base in [
        home.join(".agents"),
        cwd.join(".agents"),
        cwd.join(".codex"),
        state.to_owned(),
    ] {
        for child in ["skills", "plugins"] {
            let path = base.join(child);
            if path.try_exists()? {
                ensure!(
                    path.canonicalize()? == path && path.is_dir(),
                    "Extension directories must be real local directories"
                );
                cmd.arg("--tmpfs").arg(&path).arg("--remount-ro").arg(path);
            }
        }
    }
    for path in [cwd.join(".codex/config.toml"), state.join("config.toml")] {
        if path.try_exists()? {
            ensure!(
                path.canonicalize()? == path && path.is_file(),
                "Codex configuration cannot be a symbolic link"
            );
            // A direct /dev/null bind is unreadable on a nodev mount. Let
            // Bubblewrap materialize an empty regular file instead. No
            // placeholder is written into the checkout or provider state.
            let empty = File::open("/dev/null")?;
            let fd = empty.as_raw_fd();
            ensure!(fd > 2, "Missing standard streams for Codex isolation");
            cmd.arg("--ro-bind-data").arg(fd.to_string()).arg(path);
            // SAFETY: the command owns this descriptor until spawn. Clear
            // close-on-exec only in its child using async-signal-safe fcntl.
            // Bubblewrap consumes a separate read-only descriptor per file.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(empty.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
    if let Some(selected) = extension {
        ensure!(
            selected.provider == Provider::Codex && selected.root == cwd,
            "Extension belongs to another workspace"
        );
        let mount = selected
            .snapshot
            .as_ref()
            .context("Confirm the extension for this message")?
            .path();
        cmd.arg("--ro-bind").arg(mount).arg(mount);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
