//! Reduce cross-client visibility in the existing Bubblewrap mount layout.
//! The checkout, toolchains and most of the host remain readable. Only known
//! account and Mark locations are masked. Never read or copy their contents.
use crate::harness::Provider;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    env, io,
    path::{Path, PathBuf},
};
use tokio::process::Command;

#[cfg(test)]
mod tests;

/// The provider sandbox has already replaced the active Mark state directory
/// with an empty tmpfs for its own session. Other sandboxes have no such mount.
fn private_paths(
    home: &Path,
    selected: Option<Provider>,
    configured: impl Fn(&str) -> Option<PathBuf>,
) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    if selected != Some(Provider::Codex) {
        paths.insert(home.join(".codex"));
    }
    if selected != Some(Provider::Claude) {
        for name in [".claude", ".claude.json", ".claude.json.backup"] {
            paths.insert(home.join(name));
        }
    }
    for (variable, fallback) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let default = home.join(fallback);
        let active = configured(variable)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| default.clone());
        // Client processes get a clean environment. Protect their conventional
        // locations as well as an owner's separate XDG locations.
        for base in [&default, &active] {
            if selected != Some(Provider::OpenCode) {
                paths.insert(base.join("opencode"));
            }
            if matches!(variable, "XDG_CACHE_HOME" | "XDG_STATE_HOME") {
                paths.insert(base.join("mark"));
            }
        }
    }
    if selected.is_some() {
        // A shared XDG state/cache root must stay available for the
        // provider's explicitly bound private session.
        let state = configured("XDG_STATE_HOME")
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"))
            .join("mark");
        paths.retain(|p| !p.starts_with(&state));
    }
    paths
}

/// Add masks after the read-only root and before binding the one permitted
/// checkout, scratch tree or output directory. Reserve its empty mount point
/// in tmpfs first when the parent is itself hidden (e.g. a verification tree
/// under Mark state). The mount never changes a file in the owner's home.
pub(crate) fn isolate(
    cmd: &mut Command,
    selected: Option<Provider>,
    exposed: Option<&Path>,
) -> Result<()> {
    let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?).canonicalize()?;
    let paths = private_paths(&home, selected, |v| env::var_os(v).map(PathBuf::from));
    mask(cmd, paths, exposed)
}

fn mask(cmd: &mut Command, paths: BTreeSet<PathBuf>, exposed: Option<&Path>) -> Result<()> {
    let mut targets = BTreeSet::new();
    for path in paths {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).context("Could not check a private client path"),
        };
        // Do not redirect an overlay through a symlink, which could hide a
        // system directory or leave the real files reachable at another name.
        ensure!(
            meta.is_file() || meta.is_dir(),
            "Private storage cannot be a symbolic link or special file: {}",
            path.display()
        );
        let target = path.canonicalize()?;
        ensure!(
            exposed.is_none_or(|p| !target.starts_with(p)),
            "The requested directory contains private client storage"
        );
        targets.insert((target, meta.is_dir()));
    }
    let mut hidden: Option<PathBuf> = None;
    for (path, directory) in targets {
        if hidden.as_ref().is_some_and(|p| path.starts_with(p)) {
            continue;
        }
        if directory {
            cmd.arg("--tmpfs").arg(&path);
            if let Some(p) = exposed.filter(|p| p.starts_with(&path)) {
                ensure!(
                    p.canonicalize()? == p && p.is_dir(),
                    "A private mount requires a real directory"
                );
                cmd.arg("--dir").arg(p);
            }
            cmd.arg("--remount-ro").arg(&path);
            hidden = Some(path);
        } else {
            // A device on a nodev mount may be unreadable. No client needs
            // to open another account's settings, even as an empty file.
            cmd.arg("--ro-bind").arg("/dev/null").arg(path);
        }
    }
    Ok(())
}

/// Playwright and its descendants inherit only the runtime paths, locale and
/// display settings needed by the native review window.
pub(crate) fn browser_environment(cmd: &mut Command) {
    cmd.env_clear();
    for name in [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_DATA_DIRS",
        "DBUS_SESSION_BUS_ADDRESS",
        "PLAYWRIGHT_BROWSERS_PATH",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
}
