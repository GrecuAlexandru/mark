//! Validation is driven only by the owner's profile. A check gets a disposable
//! tree, a fresh PID and network namespace, and no writable host paths outside it.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checks {
    pub focused: Vec<Vec<String>>,
    pub full: Vec<Vec<String>>,
    pub pnpm: bool,
}
impl Checks {
    pub fn configured(&self) -> bool {
        !self.focused.is_empty() && !self.full.is_empty()
    }
    pub fn validate(&self) -> Result<()> {
        for cmd in self.focused.iter().chain(&self.full) {
            ensure!(
                cmd.first().is_some_and(|s| !s.trim().is_empty()),
                "Empty check command"
            );
        }
        Ok(())
    }
}
fn home_path(key: &str, suffix: &str) -> Result<PathBuf> {
    Ok(std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(PathBuf::from(std::env::var_os("HOME").context("Missing HOME")?).join(suffix)))
}

async fn tail(mut pipe: impl AsyncRead + Unpin) -> Result<String> {
    let mut buffer = vec![0; 4096];
    let mut log = Vec::new();
    loop {
        let n = pipe.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        log.extend_from_slice(&buffer[..n]);
        if log.len() > 4096 {
            log.drain(..log.len() - 4096);
        }
    }
    let text = String::from_utf8_lossy(&log);
    Ok(text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect())
}

// A private PID namespace lets bwrap reap grandchildren when a check is cancelled.
pub(crate) fn isolated(cwd: &Path, network: bool) -> Result<Command> {
    let mut cmd = Command::new("bwrap");
    let cache = home_path("XDG_CACHE_HOME", ".cache")?;
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").context("Missing PATH")?)
        .env("HOME", "/tmp/home")
        .env("XDG_RUNTIME_DIR", "/tmp")
        .env("CI", "1")
        .env("NEXT_TELEMETRY_DISABLED", "1")
        .env("PLAYWRIGHT_BROWSERS_PATH", cache.join("ms-playwright"))
        .args([
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-ipc",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
        ]);
    crate::privacy::isolate(&mut cmd, None, Some(cwd))?;
    cmd.arg("--bind")
        .arg(cwd)
        .arg(cwd)
        .arg("--chdir")
        .arg(cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if !network {
        cmd.arg("--unshare-net");
    }
    Ok(cmd)
}

async fn checked(mut cmd: Command, description: &str) -> Result<()> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Starting {description} (requires bubblewrap for checks)"))?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let (result, out, err) = timeout(Duration::from_secs(1800), async {
        tokio::join!(child.wait(), tail(out), tail(err))
    })
    .await
    .with_context(|| format!("{description} timed out"))?;
    if !result?.success() {
        let log = format!("{}\n{}", out?, err?);
        let last = log
            .lines()
            .rev()
            .take(48)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        bail!("{description} failed\n{last}")
    }
    Ok(())
}

pub async fn dependencies(root: &Path) -> Result<()> {
    install(root).await.map(drop)
}

async fn install(root: &Path) -> Result<tempfile::TempDir> {
    let store = home_path("XDG_DATA_HOME", ".local/share")?.join("pnpm/store");
    ensure!(store.is_dir(), "Populate the offline pnpm store first");
    let slot = tempfile::Builder::new()
        .prefix("store-")
        .tempdir_in(root.parent().context("Missing parent")?)?;
    let store_copy = slot.path().join("packages");
    let mut copy = Command::new("cp");
    copy.kill_on_drop(true)
        .args(["--reflink=auto", "-r", "--"])
        .arg(store)
        .arg(&store_copy);
    checked(copy, "Copy offline package data").await?;
    let mut cmd = isolated(root, false)?;
    cmd.env("XDG_CACHE_HOME", home_path("XDG_CACHE_HOME", ".cache")?)
        .arg("--bind")
        .arg(&store_copy)
        .arg("/tmp/home/.local/share/pnpm/store")
        .args([
            "pnpm",
            "install",
            "--offline",
            "--frozen-lockfile",
            "--ignore-scripts",
            "--config.package-import-method=clone-or-copy",
            "--store-dir",
            "/tmp/home/.local/share/pnpm/store",
        ]);
    checked(cmd, "Install offline dependencies").await?;
    Ok(slot)
}

pub async fn run(
    checks: &Checks,
    root: &Path,
    slug: &str,
    full: bool,
    report: impl Fn(String),
) -> Result<()> {
    ensure!(
        checks.configured(),
        "Configure focused and full checks in the profile before running checks"
    );
    let label = if full { "Full" } else { "Focused" };
    let packages = if checks.pnpm {
        report(format!("{label} checks · preparing offline dependencies"));
        Some(install(root).await?)
    } else {
        None
    };
    let steps = if full { &checks.full } else { &checks.focused };
    for (i, args) in steps.iter().enumerate() {
        let argv = args
            .iter()
            .map(|arg| arg.replace("{slug}", slug))
            .collect::<Vec<_>>();
        let title = if argv.get(1).is_some_and(|arg| arg == "-e" || arg == "-c") {
            format!("{} · component verification", argv[0])
        } else {
            argv.iter()
                .map(|arg| {
                    let path = Path::new(arg);
                    if path.is_absolute() {
                        path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                    } else {
                        arg.as_str()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let detail = format!("{label} {}/{} · {title}", i + 1, steps.len());
        report(detail.clone());
        let mut cmd = isolated(root, false)?;
        // Full project checks sometimes perform nested package installations.
        // Reuse only the job's copy, under an otherwise empty home.
        if let Some(store) = &packages {
            cmd.env("XDG_CACHE_HOME", home_path("XDG_CACHE_HOME", ".cache")?)
                .env("pnpm_config_offline", "true")
                .arg("--bind")
                .arg(store.path().join("packages"))
                .arg("/tmp/home/.local/share/pnpm/store");
        }
        cmd.env("MARK_COMPONENT", slug).arg("--").args(&argv);
        let progress = checked(cmd, &detail);
        tokio::pin!(progress);
        let start = tokio::time::Instant::now();
        loop {
            tokio::select! {
                result = &mut progress => { result?; break; },
                _ = tokio::time::sleep(Duration::from_secs(15)) => {
                    let elapsed = start.elapsed().as_secs();
                    report(format!("{detail} · {}m {:02}s",elapsed/60,elapsed%60));
                }
            }
        }
    }
    Ok(())
}
