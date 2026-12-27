//! Trusted, project-scoped extension inventory. Nothing from a checkout is
//! registered just because it exists. Only the current dispatch owns a selection.
use crate::harness::{NativeOperation, Provider, Turn};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};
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
        matches!(turn.options.operation, NativeOperation::Message)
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
            turn.prompt.push_str(&format!(
                "\n\nFor this message, use the local MCP tool `{tool}` from server `{server}`. Its call requires approval."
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

/// Invoked while Bubblewrap options are still being built. Host discovery
/// consults .agents even for otherwise untrusted repositories.
pub fn isolate(
    cmd: &mut Command,
    cwd: &Path,
    home: &Path,
    state: &Path,
    extension: Option<&Selection>,
) -> Result<()> {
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
            cmd.args(["--ro-bind", "/dev/null"]).arg(path);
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
