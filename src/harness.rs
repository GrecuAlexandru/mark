//! Official local coding clients over private pipes. Only an explicit run sends user input.
//! Subscription checks can dispatch Claude Code's verified built-in /usage command.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc::{self, UnboundedReceiver},
    time::timeout,
};
use uuid::Uuid;

mod claude;
mod codex;
pub mod login;
mod opencode;
#[cfg(test)]
mod tests;
mod usage;
pub use usage::{Limit, Usage};

#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum Provider {
    Codex,
    Claude,
    OpenCode,
}
impl Provider {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::OpenCode];
    /// Position in `ALL`, for state kept per account.
    pub fn slot(self) -> usize {
        self as usize
    }
    fn program(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
        }
    }
}

/// Why an account cannot be used. The first two have a remedy that the
/// desktop can offer, so they stay distinct from a client's own errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing(Provider),
    SignedOut(String),
    Other(String),
}
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(p) => write!(f, "The {} client is not installed", p.program()),
            Self::SignedOut(s) | Self::Other(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Problem {}
impl From<anyhow::Error> for Problem {
    fn from(error: anyhow::Error) -> Self {
        error
            .downcast_ref::<Self>()
            .cloned()
            .unwrap_or_else(|| Self::Other(format!("{error:#}")))
    }
}

pub struct Turn {
    pub provider: Provider,
    pub cwd: PathBuf,
    pub prompt: String,
    pub session: Option<String>,
    pub model: String,
    pub effort: String,
    pub images: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct Activity {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub agent: String,
    pub status: String,
    pub append: bool,
    pub cwd: String,
}

#[derive(Debug)]
pub enum Signal {
    Activity(Activity),
    Usage(Box<Usage>),
    Limits(Vec<Limit>),
    Session(String),
    Steerable,
    Text(String),
    Status(String),
    Approval(String, String),
    Withdrawn,
}

pub enum Control {
    Stop,
    Steer(String),
    Decide(String, bool),
}

type Sink<'a> = &'a (dyn Fn(Signal) + Send + Sync);
type Controls = UnboundedReceiver<Control>;

// Multiple native tools can ask at once. The desktop presents one actionable request
// per attempt, so retain FIFO order, keep draining the pipes and reject stale keys.
struct Approvals<T> {
    pending: VecDeque<(String, String, T)>,
    seen: HashSet<String>,
}
impl<T> Approvals<T> {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    fn show(&self, emit: Sink<'_>) {
        if let Some((key, question, _)) = self.pending.front() {
            emit(Signal::Approval(key.clone(), question.clone()));
        }
    }

    fn ask(&mut self, id: String, question: String, request: T, emit: Sink<'_>) -> Result<()> {
        ensure!(self.pending.len() < 32, "Too many pending permissions");
        ensure!(self.seen.insert(id), "Repeated provider approval ID");
        self.pending
            .push_back((Uuid::new_v4().to_string(), question, request));
        if self.pending.len() == 1 {
            self.show(emit)
        }
        Ok(())
    }

    fn resolve(&mut self, key: &str, emit: Sink<'_>) -> Option<T> {
        if self.pending.front()?.0 != key {
            return None;
        }
        let (_, _, request) = self.pending.pop_front()?;
        self.show(emit);
        Some(request)
    }

    fn cancel(&mut self, matches: impl Fn(&T) -> bool, emit: Sink<'_>) {
        let first = self.pending.front().is_some_and(|entry| matches(&entry.2));
        self.pending.retain(|entry| !matches(&entry.2));
        if first {
            emit(Signal::Withdrawn);
            emit(Signal::Status(
                "Provider withdrew a permission request".into(),
            ));
            self.show(emit);
        }
    }
}

/// One model as its own client describes it. Missing details stay empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub note: String,
    pub efforts: Vec<String>,
    pub images: bool,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub source: String,
    pub models: Vec<Model>,
}
impl Catalog {
    fn verify(&self, turn: &Turn) -> Result<()> {
        let Some(model) = self.models.iter().find(|m| m.id == turn.model) else {
            bail!("Model {} is not in this account's catalog", turn.model)
        };
        ensure!(
            model.efforts.contains(&turn.effort),
            "{} did not advertise effort {}",
            turn.model,
            turn.effort
        );
        ensure!(
            turn.images.is_empty() || model.images,
            "This model does not advertise image support"
        );
        Ok(())
    }

    fn summary(&self) -> String {
        let options: Vec<_> = self
            .models
            .iter()
            .take(6)
            .map(|m| format!("{} ({})", m.id, m.efforts.join("/")))
            .collect();
        format!("{} · {}", self.source, options.join(" · "))
    }
}

fn label(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(350)
        .collect()
}

pub(crate) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 150
        && !s.starts_with('-')
        && s.bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
}

/// OpenCode names a model after its provider, such as `opencode-go/kimi-k3`.
pub(crate) fn model_id(provider: Provider, s: &str) -> bool {
    match provider {
        Provider::OpenCode => s
            .split_once('/')
            .is_some_and(|(source, name)| identifier(source) && identifier(name)),
        _ => identifier(s),
    }
}

/// Folders that hold the clients. A desktop launcher often starts without
/// the ones an installer added to the shell's own PATH.
fn client_path() -> Vec<PathBuf> {
    let mut path: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        for extra in [".local/bin", ".opencode/bin", ".bun/bin", ".npm-global/bin"] {
            let extra = home.join(extra);
            if !path.contains(&extra) && extra.is_dir() {
                path.push(extra);
            }
        }
    }
    path
}
fn find(provider: Provider) -> Result<PathBuf> {
    client_path()
        .into_iter()
        .map(|dir| dir.join(provider.program()))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| Problem::Missing(provider).into())
}
/// Whether the official client is installed. Nothing is started.
pub fn installed(provider: Provider) -> bool {
    find(provider).is_ok()
}

fn read_images(turn: &Turn) -> Result<Vec<String>> {
    ensure!(turn.images.len() <= 2, "Attach up to two PNG captures");
    turn.images
        .iter()
        .map(|path| {
            ensure!(
                path.is_absolute() && path.symlink_metadata()?.is_file(),
                "Expected an absolute PNG capture path"
            );
            let mut bytes = Vec::new();
            const MAX: u64 = 5_000_000;
            fs::File::open(path)?
                .take(MAX + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= MAX as usize && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "Each capture must be a PNG no larger than 5 MB"
            );
            Ok(STANDARD.encode(bytes))
        })
        .collect()
}

/// Reasoning that was not written for a reader leaves only its duration, and
/// only when it took long enough to wonder about.
const PONDERED: Duration = Duration::from_secs(4);
fn thought(key: String, agent: &str, since: std::time::Instant) -> Option<Activity> {
    let took = since.elapsed();
    (took >= PONDERED).then(|| Activity {
        key,
        kind: "reasoning".into(),
        title: "Thinking".into(),
        agent: agent.into(),
        status: format!("done · {:.1}s", took.as_secs_f64()),
        ..Default::default()
    })
}

/// Everything after the sandbox's own options.
fn arguments(provider: Provider, cmd: &mut Command, turn: Option<&Turn>) {
    match provider {
        Provider::Codex => {}
        Provider::Claude => claude::arguments(cmd, turn),
        Provider::OpenCode => opencode::arguments(cmd),
    }
}

// A provider and all of its children share one checkout. Session files are
// private to the conversation. Account probes still use empty scratch dirs.
fn validate_checkout(cwd: &Path, root: &Path) -> Result<()> {
    ensure!(
        cwd.canonicalize()? == cwd
            && cwd.is_dir()
            && !cwd.starts_with(root)
            && !root.starts_with(cwd)
            && cwd != Path::new("/")
            && cwd != Path::new(&env::var_os("HOME").context("Missing HOME")?).canonicalize()?,
        "Invalid local checkout or overlapping Mark state"
    );
    let git = cwd
        .join(".git")
        .symlink_metadata()
        .context("Missing local Git checkout")?;
    ensure!(git.is_dir() || git.is_file(), "Invalid Git metadata");
    ensure!(
        Path::new(&crate::project::git_text(
            cwd,
            &["rev-parse", "--show-toplevel"]
        )?) == cwd,
        "Project root changed"
    );
    Ok(())
}

fn isolated(cwd: &Path, state: &Path, root: &Path, read_only: bool) -> Result<(Command, PathBuf)> {
    let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?).canonicalize()?;
    ensure!(
        cwd.is_dir()
            && cwd.canonicalize()? == cwd
            && cwd != home
            && !root.starts_with(cwd)
            && !state.starts_with(cwd)
            && !cwd.starts_with(state),
        "Invalid workspace"
    );
    let local = !cwd.starts_with(root);
    if local {
        validate_checkout(cwd, root)?;
    } else {
        ensure!(
            !cwd.join(".git").try_exists()?,
            "Expected empty provider scratch directory"
        );
    }
    let path = env::join_paths(client_path().into_iter().filter(|p| !p.starts_with(cwd)))?;
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("LANG", "C.UTF-8")
        .env("TMPDIR", "/tmp")
        .args([
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-ipc",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ])
        .arg("--tmpfs")
        .arg(root);
    let sockets = PathBuf::from("/run/user").join(home.metadata()?.uid().to_string());
    if sockets.is_dir() {
        cmd.arg("--tmpfs").arg(sockets);
    }
    cmd.arg(if read_only { "--ro-bind" } else { "--bind" })
        .arg(cwd)
        .arg(cwd);
    // Keep Git history and index visible for status/diff, without granting
    // implicit permission to change branches, stage files or create worktrees.
    if local && !read_only {
        let git = cwd.join(".git");
        cmd.arg("--ro-bind").arg(&git).arg(&git);
    }
    cmd.arg("--chdir").arg(cwd);
    Ok((cmd, home))
}
fn sandbox(
    provider: Provider,
    cwd: &Path,
    state: &Path,
    root: &Path,
    read_only: bool,
) -> Result<Command> {
    let (mut cmd, home) = isolated(cwd, state, root, read_only)?;
    find(provider)?;
    match provider {
        Provider::Codex => {
            // The installed binary uses its own managed login, mounted read-only. There is
            // no copied auth store or inherited provider, plugin or gateway configuration.
            let login = home.join(".codex/auth.json");
            ensure!(
                login.is_file(),
                Problem::SignedOut("Sign in with your ChatGPT plan".into())
            );
            let target = state.join("auth.json");
            if let Ok(meta) = target.symlink_metadata() {
                ensure!(
                    meta.is_file() && meta.len() == 0,
                    "Invalid provider login mount point"
                );
            }
            cmd.arg("--bind")
                .arg(state)
                .arg(state)
                .arg("--ro-bind")
                .arg(login)
                .arg(target)
                .env("CODEX_HOME", state)
                .args([
                    "--",
                    "codex",
                    "app-server",
                    "--listen",
                    "stdio://",
                    "-c",
                    "forced_login_method=\"chatgpt\"",
                    "-c",
                    "model_provider=\"openai\"",
                    "-c",
                    "mcp_servers={}",
                    "-c",
                    "features.apps=false",
                    "-c",
                    "features.multi_agent=true",
                    "-c",
                    "features.hooks=false",
                    "-c",
                    "sandbox_workspace_write.writable_roots=[]",
                    "-c",
                    "sandbox_workspace_write.exclude_slash_tmp=true",
                    "-c",
                    "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                ]);
        }
        Provider::Claude => {
            let projects = home.join(".claude/projects");
            ensure!(
                home.join(".claude").is_dir(),
                Problem::SignedOut("Sign in with your Claude plan".into())
            );
            if !projects.is_dir() {
                fs::DirBuilder::new().mode(0o700).create(&projects)?;
            }
            cmd.arg("--bind")
                .arg(state)
                .arg(projects)
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .env("DISABLE_AUTOUPDATER", "1")
                .args([
                    "--",
                    "claude",
                    "--restricted",
                    "--strict-mcp-config",
                    "--settings",
                    r#"{"disableAllHooks":true,"autoMemoryEnabled":false}"#,
                ]);
        }
        Provider::OpenCode => opencode::prepare(&mut cmd, &home, cwd, state)?,
    }
    Ok(cmd)
}

fn storage_root() -> Result<PathBuf> {
    crate::history::private_dir("XDG_STATE_HOME", ".local/state")?
        .canonicalize()
        .map_err(Into::into)
}

/// Read the subscription windows in a disposable sandbox without opening a
/// thread. Claude Code answers through its own built-in /usage report.
pub(crate) async fn subscription_limits(provider: Provider) -> Result<Vec<Limit>> {
    let root = storage_root()?;
    let cwd = tempfile::Builder::new()
        .prefix("limits-")
        .tempdir_in(&root)?;
    let state = tempfile::Builder::new()
        .prefix("client-")
        .tempdir_in(&root)?;
    let mut cmd = sandbox(provider, cwd.path(), state.path(), &root, false)?;
    match provider {
        Provider::Codex => {}
        Provider::Claude => claude::limit_arguments(&mut cmd),
        Provider::OpenCode => return opencode::limits(cmd).await,
    }
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(15), async {
        match provider {
            Provider::Codex => codex::limits(&mut pipe).await,
            Provider::Claude => claude::limits(&mut pipe).await,
            Provider::OpenCode => unreachable!("answered above"),
        }
    })
    .await;
    pipe.close().await;
    result.context("Subscription status request timed out")?
}

/// Read the installed account catalog without opening a thread or sending a prompt.
pub async fn catalog(provider: Provider) -> Result<Catalog> {
    let root = storage_root()?;
    let cwd = tempfile::Builder::new()
        .prefix("discovery-")
        .tempdir_in(&root)?;
    let state = tempfile::Builder::new()
        .prefix("client-")
        .tempdir_in(&root)?;
    let mut cmd = sandbox(provider, cwd.path(), state.path(), &root, false)?;
    arguments(provider, &mut cmd, None);
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(25), async {
        match provider {
            Provider::Codex => codex::initialize(&mut pipe).await,
            Provider::Claude => claude::initialize(&mut pipe).await,
            Provider::OpenCode => opencode::catalog(&mut pipe, cwd.path()).await,
        }
    })
    .await;
    pipe.close().await;
    result.context("Account catalog timed out")?
}

pub fn list_models() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut available = false;
            for provider in Provider::ALL {
                match catalog(provider).await {
                    Ok(c) => {
                        println!("{}", c.source);
                        for m in c.models {
                            println!(
                                "  {}  ·  {}{}",
                                m.id,
                                m.efforts.join(", "),
                                if m.images { "  ·  images" } else { "" }
                            );
                            available = true;
                        }
                    }
                    Err(e) => eprintln!("{provider:?} unavailable · {e:#}"),
                }
            }
            ensure!(available, "No model catalog available");
            Ok(())
        })
}

pub async fn discover(
    provider: Provider,
    config: Option<&crate::project::Agents>,
) -> Result<String> {
    let config = config.filter(|c| !c.default_for(provider).0.is_empty());
    if provider == Provider::OpenCode && config.is_none() {
        return Ok(catalog(provider).await?.summary());
    }
    let root = storage_root()?;
    let cwd = tempfile::Builder::new()
        .prefix("discovery-")
        .tempdir_in(&root)?;
    let state = tempfile::Builder::new()
        .prefix("client-")
        .tempdir_in(&root)?;
    let mut cmd = sandbox(provider, cwd.path(), state.path(), &root, false)?;
    if let Some(agents) = config {
        let (model, effort) = agents.default_for(provider);
        ensure!(
            model_id(provider, model) && identifier(effort),
            "Set a valid model and effort for {provider:?} in the project profile"
        );
        // Exercise the configured client startup in a throwaway empty directory.
        // Never call a turn method or send a user block on the discovery path.
        let settings = Turn {
            provider,
            cwd: cwd.path().into(),
            prompt: String::new(),
            session: None,
            model: model.to_owned(),
            effort: effort.to_owned(),
            images: vec![],
        };
        arguments(provider, &mut cmd, Some(&settings));
        let mut pipe = Pipe::spawn(&mut cmd)?;
        let result = timeout(Duration::from_secs(30), async {
            let catalog = match provider {
                Provider::Codex => codex::initialize(&mut pipe).await?,
                Provider::Claude => claude::initialize(&mut pipe).await?,
                Provider::OpenCode => opencode::catalog(&mut pipe, cwd.path()).await?,
            };
            catalog.verify(&settings)?;
            let confirmed = match provider {
                Provider::Codex => {
                    codex::start_thread(&mut pipe, &settings).await?;
                    "workspace sandbox and approval policy confirmed"
                }
                Provider::Claude => "catalog and manual permissions confirmed",
                Provider::OpenCode => "catalog confirmed",
            };
            Ok::<_, anyhow::Error>(format!(
                "{} · {model} · {effort} · {confirmed} · no prompt sent",
                catalog.source
            ))
        })
        .await;
        pipe.close().await;
        return result.context("Configured provider check timed out")?;
    }
    drive(
        cmd,
        provider,
        None,
        &[],
        &|_| {},
        &mut mpsc::unbounded_channel().1,
    )
    .await
}

pub async fn run(
    turn: Turn,
    task_key: &str,
    read_only: bool,
    emit: impl Fn(Signal) + Send + Sync + 'static,
    mut controls: Controls,
) -> Result<()> {
    ensure!(Uuid::parse_str(task_key).is_ok(), "Invalid local task");
    ensure!(
        model_id(turn.provider, &turn.model)
            && identifier(&turn.effort)
            && turn.session.as_deref().is_none_or(identifier),
        "Invalid model, effort or session identifier"
    );
    ensure!(
        !turn.prompt.trim().is_empty() && turn.prompt.len() <= 1_000_000,
        "Empty or oversized brief"
    );
    let root = storage_root()?;
    ensure!(
        !turn.cwd.starts_with(&root),
        "A coding turn requires a local project outside Mark state"
    );
    for path in &turn.images {
        ensure!(
            path.canonicalize()? == *path
                && path.starts_with(&root)
                && !path.starts_with(&turn.cwd),
            "Expected a private review capture outside the checkout"
        );
    }
    let hash = blake3::hash(turn.cwd.as_os_str().as_encoded_bytes());
    let state = root.join(format!(
        "local-{:?}-{}-{task_key}",
        turn.provider,
        hash.to_hex()
    ));
    if !state.try_exists()? {
        ensure!(
            turn.session.is_none(),
            "Provider session storage is missing. Start a fresh attempt explicitly"
        );
        fs::DirBuilder::new().mode(0o700).create(&state)?;
    }
    let meta = state.symlink_metadata()?;
    ensure!(
        meta.is_dir()
            && meta.uid() == root.metadata()?.uid()
            && meta.permissions().mode() & 0o077 == 0,
        "Expected a private provider directory"
    );
    let cmd = sandbox(turn.provider, &turn.cwd, &state, &root, read_only)?;
    let images = read_images(&turn)?;
    emit(Signal::Status(format!(
        "Checking {:?} sign-in and model",
        turn.provider
    )));
    drive(
        cmd,
        turn.provider,
        Some(&turn),
        &images,
        &emit,
        &mut controls,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn fixture(
    cmd: Command,
    turn: Turn,
    emit: impl Fn(Signal) + Send + Sync + 'static,
    mut controls: Controls,
) -> Result<()> {
    let images = read_images(&turn)?;
    drive(
        cmd,
        turn.provider,
        Some(&turn),
        &images,
        &emit,
        &mut controls,
    )
    .await?;
    Ok(())
}

async fn cancel_before_start(controls: &mut Controls, emit: Sink<'_>) {
    loop {
        match controls.recv().await {
            None | Some(Control::Stop) => return,
            Some(_) => emit(Signal::Status(
                "Still connecting. Instruction was not sent.".into(),
            )),
        }
    }
}

async fn drive(
    mut cmd: Command,
    provider: Provider,
    turn: Option<&Turn>,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<String> {
    arguments(provider, &mut cmd, turn);
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let outcome = async {
        let mut session = String::new();
        let init = async {
            let catalog = match (provider, turn) {
                (Provider::Codex, _) => codex::initialize(&mut pipe).await?,
                (Provider::Claude, _) => claude::initialize(&mut pipe).await?,
                // A session is opened in the project it works in, so its
                // models are checked there instead of in an empty folder.
                (Provider::OpenCode, Some(t)) => {
                    session = opencode::open(&mut pipe, t).await?;
                    return Ok(Catalog { source: String::new(), models: Vec::new() });
                }
                (Provider::OpenCode, None) => bail!("Use the catalog to check OpenCode"),
            };
            if let Some(t) = turn {
                catalog.verify(t)?;
            }
            Ok::<_, anyhow::Error>(catalog)
        };
        let catalog = tokio::select! {
            biased;
            _ = cancel_before_start(controls, emit), if turn.is_some() => bail!("Stopped before sending"),
            v = timeout(Duration::from_secs(30), init) => v.context("Provider discovery timed out")??,
        };
        if let Some(t) = turn {
            emit(Signal::Status(format!("Requested {} · {} · {} PNGs", t.model, t.effort, images.len())));
            match provider {
                Provider::Codex => codex::run(&mut pipe, t, images, emit, controls).await?,
                Provider::Claude => claude::run(&mut pipe, t, images, emit, controls).await?,
                Provider::OpenCode => opencode::run(&mut pipe, t, &session, emit, controls).await?,
            }
        }
        Ok(catalog.summary())
    }.await;
    pipe.close().await;
    outcome
}

struct Pipe {
    child: Child,
    input: Option<ChildStdin>,
    rx: mpsc::Receiver<Result<Value>>,
    reader: tokio::task::JoinHandle<()>,
}
impl Pipe {
    fn spawn(cmd: &mut Command) -> Result<Self> {
        let mut child = cmd
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Start the provider. Check the CLI and /usr/bin/bwrap installation")?;
        let input = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel(8);
        let reader = tokio::spawn(async move {
            loop {
                let mut bytes = Vec::new();
                // Limit the allocation before waiting for a newline, including malformed output.
                let result = async {
                    use tokio::io::AsyncReadExt;
                    const MAX: u64 = 16 * 1024 * 1024;
                    let count = (&mut stdout).take(MAX + 1).read_until(b'\n', &mut bytes).await?;
                    ensure!(count > 0, "Provider exited before completion. Check sign-in, CLI compatibility and Bubblewrap");
                    ensure!(count <= MAX as usize, "Provider message exceeds 16 MiB");
                    serde_json::from_slice(&bytes).context("Invalid provider JSON")
                }.await;
                let done = result.is_err();
                if tx.send(result).await.is_err() || done {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            rx,
            reader,
        })
    }
    async fn send(&mut self, value: Value) -> Result<()> {
        let mut data = serde_json::to_vec(&value)?;
        data.push(b'\n');
        timeout(
            Duration::from_secs(8),
            self.input
                .as_mut()
                .context("Closed provider input")?
                .write_all(&data),
        )
        .await
        .context("Provider stopped accepting messages")??;
        Ok(())
    }
    async fn next(&mut self) -> Result<Value> {
        self.rx.recv().await.context("Provider reader stopped")?
    }
    async fn close(&mut self) {
        self.input.take();
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            self.terminate();
            let _ = self.child.wait().await;
        }
    }
    fn terminate(&mut self) {
        if let Some(id) = self.child.id() {
            // SAFETY: this live, unreaped child is the leader of the group we created.
            // Bubblewrap's private PID namespace also contains subprocesses that call setsid.
            unsafe {
                libc::kill(-(id as i32), libc::SIGKILL);
            }
        }
    }
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.terminate();
        self.reader.abort();
    }
}
