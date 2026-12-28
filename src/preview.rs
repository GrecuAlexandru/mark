//! Run preview tools in disposable copies. The project is trusted local code.
use crate::{
    history,
    http::Server,
    project::{Item, Profile},
    snapshot,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Child,
    time::{sleep, timeout},
};
use uuid::Uuid;

pub struct Preview {
    pub ids: [String; 2],
    pub urls: [String; 2],
    pub controller: Server,
    _fixtures: Vec<Server>,
    processes: Vec<Group>,
    _root: Option<TempDir>,
}
impl Preview {
    pub async fn prepare(
        profile: Option<&Profile>,
        item: &Item,
        base: &str,
        pair: Option<&crate::engine::Pair>,
        progress: impl Fn(&str),
    ) -> Result<Self> {
        let mut fixtures = Vec::new();
        let mut processes = Vec::new();
        let mut root = None;
        let (urls, ids) = if let Some(profile) = profile {
            let cache = history::private_dir("XDG_CACHE_HOME", ".cache")?;
            progress("Capturing two source trees");
            let original = profile.root.clone();
            let candidate = profile
                .candidate
                .clone()
                .unwrap_or_else(|| original.clone());
            let pair = pair.cloned();
            let base = base.to_owned();
            // The blocking operation owns its temporary directory. If stop
            // wins the race, it can finish and clean up without launching a
            // preview process or racing the caller's directory removal.
            let (dir, a, b, ids) = tokio::task::spawn_blocking(move || {
                let dir = tempfile::Builder::new()
                    .prefix("review-")
                    .tempdir_in(cache)?;
                let a = dir.path().join("a");
                let b = dir.path().join("b");
                let ids = if let Some(p) = pair {
                    p.store.materialize(&p.ids[0], &a)?;
                    p.store.materialize(&p.ids[1], &b)?;
                    p.ids
                } else {
                    [
                        snapshot::capture(&original, Some(&base), &a)?,
                        snapshot::capture(&candidate, None, &b)?,
                    ]
                };
                Ok::<_, anyhow::Error>((dir, a, b, ids))
            })
            .await??;
            root = Some(dir);
            if profile.standalone_html {
                let route = profile.path(item);
                let name = route.strip_prefix('/').context("Expected an HTML path")?;
                ensure!(
                    name.ends_with(".html") && snapshot::allowed(name),
                    "Invalid standalone HTML file"
                );
                let left = Server::standalone(fs::read_to_string(a.join(name))?).await?;
                let right = Server::standalone(fs::read_to_string(b.join(name))?).await?;
                let urls = [left.url.clone(), right.url.clone()];
                fixtures.extend([left, right]);
                (urls, ids)
            } else {
                progress("Preparing offline dependencies");
                tokio::try_join!(install(&a), install(&b))?;
                progress("Starting preview servers");
                let ((pa, origin_a), (pb, origin_b)) =
                    tokio::try_join!(start_server(&a), start_server(&b))?;
                processes.extend([pa, pb]);
                let path = profile.path(item);
                (
                    [format!("{origin_a}{path}"), format!("{origin_b}{path}")],
                    ids,
                )
            }
        } else {
            let (a, aid) = Server::fixture(false).await?;
            let (b, bid) = Server::fixture(true).await?;
            let urls = [a.url.clone(), b.url.clone()];
            fixtures.extend([a, b]);
            (urls, [aid, bid])
        };
        let controller = Server::controller(&urls).await?;
        Ok(Self {
            urls,
            ids,
            controller,
            _fixtures: fixtures,
            processes,
            _root: root,
        })
    }
    pub fn check(&mut self) -> Result<()> {
        for server in &mut self.processes {
            if let Some(status) = server.child.try_wait()? {
                bail!("A preview server exited ({status}). Reopen the review.");
            }
        }
        Ok(())
    }
}

// Give each tool its own group so Next workers die with the parent.
struct Group {
    child: Child,
    log: PathBuf,
}
impl Group {
    fn launch(root: &Path, program: &str, args: &[&str], name: &str) -> Result<Self> {
        let log = root.parent().unwrap().join(format!(
            "{name}-{}.log",
            root.file_name().unwrap().to_string_lossy()
        ));
        let out = fs::File::create(&log)?;
        let child = crate::checks::isolated(root, true)?
            .arg("--")
            .arg(program)
            .args(args)
            .env("NEXT_TELEMETRY_DISABLED", "1")
            .env("CI", "1")
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("Start {program}"))?;
        Ok(Self { child, log })
    }
    fn error(&self) -> String {
        let text = fs::read_to_string(&self.log).unwrap_or_default();
        text.lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(750)
            .collect()
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        // try_wait can have reaped a failed server. Its old process group
        // number is then reusable and must never be signalled by Mark.
        if let Some(id) = self.child.id() {
            // SAFETY: this unreaped child was started as its own group leader.
            unsafe {
                libc::kill(-(id as i32), libc::SIGKILL);
            }
        }
    }
}
async fn install(dir: &Path) -> Result<()> {
    timeout(Duration::from_secs(180), crate::checks::dependencies(dir))
        .await
        .context("Preparing dependencies timed out")?
}
async fn start_server(dir: &Path) -> Result<(Group, String)> {
    let identity = Uuid::new_v4().simple().to_string();
    fs::create_dir_all(dir.join("public"))?;
    let file = format!("mark-{identity}.txt");
    fs::write(dir.join("public").join(&file), &identity)?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut group = Group::launch(
        dir,
        "node",
        &[
            "node_modules/next/dist/bin/next",
            "dev",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ],
        "next",
    )?;
    for _ in 0..100 {
        if group.child.try_wait()?.is_some() {
            bail!("Server startup failed. {}", group.error());
        }
        let probe = async {
            let mut socket = TcpStream::connect(("127.0.0.1", port)).await?;
            socket.write_all(format!("GET /{file} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
            let mut data = String::new();
            socket.take(4096).read_to_string(&mut data).await?;
            Ok::<_, anyhow::Error>(data.starts_with("HTTP/1.1 200 ") && data.ends_with(&identity))
        };
        if let Ok(Ok(true)) = timeout(Duration::from_secs(2), probe).await {
            return Ok((group, format!("http://127.0.0.1:{port}")));
        }
        sleep(Duration::from_millis(150)).await;
    }
    bail!("Could not verify preview identity. {}", group.error())
}
