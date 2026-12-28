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

mod attachments;
mod claude;
mod codex;
pub(crate) mod delegation;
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

pub const MAX_MESSAGE_BYTES: usize = 1_000_000;
/// Codex protocol MAX_THREAD_GOAL_OBJECTIVE_CHARS (Unicode scalar values).
pub(crate) const MAX_GOAL_CHARS: usize = 4_000;

pub struct Turn {
    pub options: TurnOptions,
    pub provider: Provider,
    pub cwd: PathBuf,
    pub prompt: String,
    pub session: Option<String>,
    pub model: String,
    pub effort: String,
    pub images: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum NativeOperation {
    #[default]
    Message,
    Compact,
    Goal {
        objective: String,
        token_budget: u64,
        max_turns: u32,
    },
    ClearGoal,
    CompleteGoal,
}

/// Identity and high-water marks reported by the provider for the goal
/// currently bound to this session. A same-name replacement is a new goal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalVersion {
    pub created: Option<i64>,
    pub updated: Option<i64>,
    pub tokens: u64,
    pub seconds: u64,
}

/// Authorization is scoped to one dispatch. Never serialize this struct.
#[derive(Default)]
pub struct TurnOptions {
    /// The trusted profile can request the original per-tool approval path.
    pub interactive: bool,
    /// Granted by the owner's message, never by tool arguments or a project prompt.
    pub(crate) delegation: Option<Box<delegation::Access>>,
    /// Delegated clients cannot create a team of their own.
    pub(crate) delegate: Option<delegation::Role>,
    /// A shared, read-only view of sent files, never the draft staging area.
    pub(crate) uploads: Option<std::sync::Arc<crate::uploads::Scope>>,
    pub(crate) files: Vec<PathBuf>,
    /// A comparison can write replacement files here, preserving the live design.
    pub(crate) design_output: Option<PathBuf>,
    #[cfg(test)]
    pub scripted_codex: bool,
    /// A separate, non-resumable image review. Never an ordinary attachment.
    pub read_only: bool,
    pub checkout: Option<crate::project::Checkout>,
    pub extension_source: Option<crate::project::ProfileSource>,
    pub extension: Option<crate::extensions::Selection>,
    pub operation: NativeOperation,
    pub dispatch_id: Option<Uuid>,
    pub reconcile_dispatch: Option<Uuid>,
    pub reconcile_goal: bool,
    pub fresh_goal: bool,
    pub goal_reserve: u64,
    pub previous_goal: Option<(String, u64)>,
    pub expected_goal: Option<(String, u64)>,
    pub previous_budget: Option<u64>,
    pub expected_version: Option<GoalVersion>,
    pub image_revision: Option<String>,
    pub attachment: Option<SingleView>,
    pub report: Option<Box<crate::visual::Report>>,
    pub account: Option<String>,
    pub skill: Option<(String, PathBuf)>,
    pub mcp: Option<(String, String)>,
}

impl TurnOptions {
    pub fn full_access(&self) -> bool {
        !self.read_only && !self.interactive
    }
}

// Only the public identity fields returned by the authenticated client are
// used here. No reading, copying or hashing credential files.
fn account_id(provider: Provider, fields: &[&str]) -> Option<String> {
    if fields.iter().all(|v| v.trim().is_empty()) {
        return None;
    }
    let mut hash = blake3::Hasher::new();
    hash.update(provider.program().as_bytes());
    for (index, field) in fields.iter().enumerate() {
        // Provider IDs are opaque and can be case-sensitive. Normalize
        // human login addresses only, never stable user or workspace IDs.
        let email = match (provider, fields) {
            (Provider::Claude, _) => index == 0,
            (Provider::Codex, ["workspace", _, kind, _]) => index == 3 && *kind == "email",
            (Provider::Codex, _) => index == 2,
            _ => false,
        };
        let value = if email {
            field.trim().to_ascii_lowercase()
        } else {
            field.trim().to_owned()
        };
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    Some(hash.finalize().to_string())
}

#[derive(Clone, Debug, Default)]
pub struct Activity {
    /// Provider identities, independent of display names and aliases.
    pub actor: String,
    pub parent: String,
    pub live_turn: String,
    pub direct_input: bool,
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
    BeforeSend(tokio::sync::oneshot::Sender<()>),
    DelegateSend {
        dispatch: Uuid,
        receipt: tokio::sync::oneshot::Sender<()>,
    },
    /// Aggregated side-session spend for this dispatch. Excludes native subagents.
    DelegateUsage(Box<Usage>),
    DelegateUnmetered,
    DelegateLimits(Vec<Limit>),
    Reviewer(String),
    Design(Box<crate::design::Design>),
    GoalSlot(tokio::sync::oneshot::Sender<()>),
    GoalVersion(GoalVersion, u64),
    Account(String),
    Tickets(Vec<(String, String)>),
    Proof(crate::checkout::Proof),
    Goal {
        status: String,
        tokens: u64,
        seconds: u64,
    },
    GoalTurn,
    /// Total measured root spend outside the native (paused) goal counter.
    GoalReserve(u64),
    /// The earlier completed objective is still installed after an interrupted replacement.
    PreviousGoal,
    /// A refusal must disarm subsequent automatic work.
    Denied,
    Activity(Activity),
    Usage(Box<Usage>),
    Limits(Vec<Limit>),
    Session(String),
    Steerable,
    GoalSteerable(String),
    SteeringClosed,
    /// No more live input. Process cleanup and sealing local edits can take longer.
    ClientFinished {
        success: bool,
    },
    Text(String),
    /// A completed root assistant answer. Never infer it from deltas.
    Answer(String),
    Status(String),
    Approval(String, String),
    Withdrawn,
}

pub enum Control {
    Child {
        thread: String,
        turn: String,
        text: Option<String>,
    },
    Stop,
    Steer(String),
    SteerGoal {
        turn: String,
        text: String,
    },
    Decide(String, bool),
}

type Sink<'a> = &'a (dyn Fn(Signal) + Send + Sync);
type Controls = UnboundedReceiver<Control>;

/// A manual comparison remains attached until its request has a durable
/// delivery receipt. Retaking, detaching or editing it invalidates a request
/// already waiting for login or model discovery.
pub struct SingleView {
    path: PathBuf,
    file: fs::File,
    revision: (u64, u64, u64, i64, i64),
}

impl SingleView {
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "Expected a regular attached image");
        Ok(Self {
            path: path.to_owned(),
            file,
            revision: Self::stamp(&metadata),
        })
    }
    fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64) {
        (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
    }
    fn check(&self) -> Result<()> {
        ensure!(
            self.path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && Self::stamp(&m) == self.revision),
            "The attached capture changed. Check the latest view before sending again."
        );
        Ok(())
    }
    fn claim(&self, dispatch: Uuid) -> Result<()> {
        self.check()?;
        let path = self.path.with_file_name(format!("{dispatch}.png"));
        fs::rename(&self.path, &path)?;
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && Self::stamp(&m) == self.revision)
        {
            return Ok(());
        }
        // Never overwrite another attachment in a concurrent retake.
        let _ = fs::hard_link(&path, &self.path);
        bail!("The attached comparison changed. Check the latest view before sending again.")
    }
}

/// The engine must durably disarm replay *before* a potentially billable
/// write. A dropped or delayed receipt means the adapter may not send it.
async fn before_send(turn: &Turn, emit: Sink<'_>) -> Result<()> {
    // Login and model discovery can outlast an editor save. Revalidate
    // immediately before granting delivery of any source-bound images.
    if let Some(expected) = &turn.options.image_revision {
        let path = turn.cwd.clone();
        let digest = tokio::task::spawn_blocking(move || {
            crate::snapshot::stable(&path, &path).map(|files| crate::snapshot::digest(&files))
        })
        .await??;
        ensure!(
            &digest == expected,
            "The local files changed before sending. Save a new revision and capture the views again."
        );
    }
    if let Some(view) = &turn.options.attachment {
        view.check()?;
    }
    if let Some(checkout) = &turn.options.checkout {
        checkout.verify(&turn.cwd)?;
    }
    if let Some(source) = &turn.options.extension_source {
        source.verify()?;
    }
    if let Some(dispatch) = turn.options.dispatch_id {
        let (receipt, wait) = tokio::sync::oneshot::channel();
        emit(Signal::BeforeSend(receipt));
        timeout(Duration::from_secs(12), wait)
            .await
            .context("Checkpoint timed out before sending")?
            .context("Stopped before sending")?;
        if let Some(view) = &turn.options.attachment {
            view.claim(dispatch)?;
        }
    }
    Ok(())
}

// Multiple native tools can ask at once. The desktop presents one actionable request
// per attempt, so retain FIFO order, keep draining the pipes and reject stale keys.
struct Approvals<T> {
    pending: VecDeque<(String, String, T, String)>,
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
        self.tickets(emit);
        if let Some((key, question, _, _)) = self.pending.front() {
            emit(Signal::Approval(key.clone(), question.clone()));
        }
    }

    fn tickets(&self, emit: Sink<'_>) {
        emit(Signal::Tickets(
            self.pending
                .iter()
                .map(|(_, question, _, actor)| (actor.clone(), question.clone()))
                .collect(),
        ));
    }

    #[cfg(test)]
    fn ask(&mut self, id: String, question: String, request: T, emit: Sink<'_>) -> Result<()> {
        self.ask_for(String::new(), id, question, request, emit)
    }

    fn ask_for(
        &mut self,
        actor: String,
        id: String,
        question: String,
        request: T,
        emit: Sink<'_>,
    ) -> Result<()> {
        ensure!(self.pending.len() < 32, "Too many pending permissions");
        ensure!(self.seen.insert(id), "Repeated provider approval ID");
        self.pending
            .push_back((Uuid::new_v4().to_string(), question, request, actor));
        if self.pending.len() == 1 {
            self.show(emit)
        } else {
            self.tickets(emit);
        }
        Ok(())
    }

    fn resolve(&mut self, key: &str, emit: Sink<'_>) -> Option<T> {
        if self.pending.front()?.0 != key {
            return None;
        }
        let (_, _, request, _) = self.pending.pop_front()?;
        self.show(emit);
        Some(request)
    }

    fn cancel(&mut self, matches: impl Fn(&T) -> bool, emit: Sink<'_>) {
        let first = self.pending.front().is_some_and(|entry| matches(&entry.2));
        let prior = self.pending.len();
        self.pending.retain(|entry| !matches(&entry.2));
        if prior == self.pending.len() {
            return;
        }
        // Losing any outstanding permission (also a non-visible one) means
        // a successful result can no longer authorize subsequent work.
        emit(Signal::Denied);
        if first {
            emit(Signal::Withdrawn);
            emit(Signal::Status(
                "Provider withdrew a permission request".into(),
            ));
            self.show(emit);
        } else {
            self.tickets(emit);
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
    pub account: Option<String>,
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
        .flat_map(|word| word.chars().chain(std::iter::once(' ')))
        .take(350)
        .collect::<String>()
        .trim_end()
        .to_owned()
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
        .enumerate()
        .map(|(index, path)| {
            ensure!(
                path.is_absolute() && path.symlink_metadata()?.is_file(),
                "Expected an absolute PNG capture path"
            );
            let mut bytes = Vec::new();
            const MAX: u64 = 5_000_000;
            if let Some(view) = &turn.options.attachment {
                ensure!(index == 0 && view.path == *path, "Unexpected capture");
                view.check()?;
                (&view.file).take(MAX + 1).read_to_end(&mut bytes)?;
            } else {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)?
                    .take(MAX + 1)
                    .read_to_end(&mut bytes)?;
            }
            ensure!(
                bytes.len() <= MAX as usize && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "Each capture must be a PNG no larger than 5 MB"
            );
            if let Some(report) = &turn.options.report {
                report.verify_image(index, path, &bytes)?;
            }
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

fn isolated(
    provider: Provider,
    cwd: &Path,
    state: &Path,
    root: &Path,
    options: &TurnOptions,
) -> Result<(Command, PathBuf)> {
    let read_only = options.read_only;
    let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?).canonicalize()?;
    ensure!(
        cwd.is_dir()
            && cwd.canonicalize()? == cwd
            && cwd != home
            && !root.starts_with(cwd)
            && state.parent() == Some(root)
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
    crate::privacy::isolate(&mut cmd, Some(provider), Some(cwd))?;
    if let Some(output) = &options.design_output {
        // Claude's native Write requires a path under the checkout. Supply
        // an empty mount point only inside its namespace, never on disk in A.
        let mounts = output.join("mounts");
        let files = output.join("files");
        let proposal = cwd.join(".mark-proposal");
        ensure!(
            local
                && !read_only
                && provider == Provider::Claude
                && options.delegate == Some(delegation::Role::DesignReview)
                && output.parent() == Some(root)
                && output
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|v| v.starts_with("design-output-"))
                && output.canonicalize()? == *output
                && output.metadata()?.mode() & 0o077 == 0
                && files.canonicalize()? == files
                && files.is_dir()
                && mounts.join(".mark-proposal").canonicalize()? == mounts.join(".mark-proposal")
                && !proposal.try_exists()?
                && !proposal.is_symlink(),
            "Invalid or occupied design output directory"
        );
        cmd.arg("--overlay-src")
            .arg(cwd)
            .arg("--overlay-src")
            .arg(mounts)
            .arg("--ro-overlay")
            .arg(cwd)
            .arg("--bind")
            .arg(files)
            .arg(proposal);
    } else {
        cmd.arg(if read_only { "--ro-bind" } else { "--bind" })
            .arg(cwd)
            .arg(cwd);
    }
    // Reserve a mount point only in the empty namespace. Keep the parent
    // read-only even for nested tools. A client binds just its selected
    // state directory after this, and probes retain their own scratch mount.
    cmd.arg("--dir").arg(state).arg("--remount-ro").arg(root);
    // Keep Git history and index visible for status/diff, without granting
    // implicit permission to change branches, stage files or create worktrees.
    if local && !read_only {
        let git = cwd.join(".git");
        cmd.arg("--ro-bind").arg(&git).arg(&git);
    }
    if let Some(scope) = &options.uploads {
        ensure!(
            local && !read_only && !cwd.starts_with("/tmp/mark-uploads"),
            "Uploads require a coding session outside the private attachment mount"
        );
        cmd.arg("--ro-bind")
            .arg(scope.sent())
            .arg("/tmp/mark-uploads");
    }

    cmd.arg("--chdir").arg(cwd);
    Ok((cmd, home))
}
pub(crate) fn codex_arguments(cmd: &mut Command) {
    cmd.args([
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
        "features.skill_mcp_dependency_install=false",
        "-c",
        "skills.include_instructions=false",
        "-c",
        "skills.bundled.enabled=false",
        "-c",
        "cloud.skills.enabled=false",
        "-c",
        "features.plugins=false",
        "-c",
        "features.goals=false",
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

fn sandbox(
    provider: Provider,
    cwd: &Path,
    state: &Path,
    root: &Path,
    read_only: bool,
) -> Result<Command> {
    sandbox_with_options(
        provider,
        cwd,
        state,
        root,
        &TurnOptions {
            read_only,
            interactive: true,
            ..Default::default()
        },
    )
}

fn sandbox_with_options(
    provider: Provider,
    cwd: &Path,
    state: &Path,
    root: &Path,
    options: &TurnOptions,
) -> Result<Command> {
    let extension = options.extension.as_ref();
    let full_access = options.full_access();
    let (mut cmd, home) = isolated(provider, cwd, state, root, options)?;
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
                .env("CODEX_HOME", state);
            crate::extensions::isolate(&mut cmd, cwd, &home, state, extension)?;
            codex_arguments(&mut cmd);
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
                // Keep delegation attached to the live turn. Claude can
                // otherwise return its result before a default Agent finishes.
                .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
                .env("DISABLE_AUTOUPDATER", "1")
                .args([
                    "--",
                    "claude",
                    "--restricted",
                    "--strict-mcp-config",
                    "--settings",
                    claude::SETTINGS,
                ]);
        }
        Provider::OpenCode => opencode::prepare(&mut cmd, &home, state, full_access)?,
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
    let mut values = result.context("Subscription status request timed out")??;
    for window in &mut values {
        window.account.clone_from(&pipe.account);
    }
    Ok(values)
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
    let mut cmd = sandbox_with_options(
        provider,
        cwd.path(),
        state.path(),
        &root,
        &TurnOptions {
            interactive: config.is_none_or(|agents| agents.ask_for_permissions),
            ..Default::default()
        },
    )?;
    if let Some(agents) = config {
        let (model, effort) = agents.default_for(provider);
        ensure!(
            model_id(provider, model) && identifier(effort),
            "Set a valid model and effort for {provider:?} in the project profile"
        );
        // Exercise the configured client startup in a throwaway empty directory.
        // Never call a turn method or send a user block on the discovery path.
        let settings = Turn {
            options: TurnOptions {
                interactive: agents.ask_for_permissions,
                delegation: (provider == Provider::Codex).then(delegation::Access::probe),
                ..Default::default()
            },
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
                    "sandbox, approval policy and team tool registration confirmed"
                }
                Provider::Claude => "catalog and tool policy confirmed",
                Provider::OpenCode => "catalog confirmed",
            };
            let permissions = if settings.options.full_access() {
                "full local permissions"
            } else {
                "interactive permissions"
            };
            let specialist = delegation::availability(&catalog, &settings);
            Ok::<_, anyhow::Error>(format!(
                "{} · {model} · {effort} · {permissions} · {confirmed}{specialist} · no prompt sent",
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

fn validate_scope(turn: &Turn) -> Result<()> {
    delegation::validate(turn)?;
    if let Some(scope) = &turn.options.uploads {
        ensure!(
            !turn.options.read_only
                && turn
                    .options
                    .files
                    .iter()
                    .all(|p| p.starts_with(scope.sent())),
            "Invalid upload scope"
        );
    } else {
        ensure!(turn.options.files.is_empty(), "Missing upload scope");
    }
    if let Some(source) = &turn.options.extension_source {
        source.verify()?;
    }
    if turn.options.read_only {
        ensure!(
            matches!(turn.provider, Provider::Claude | Provider::Codex)
                && !turn.images.is_empty()
                && turn.options.attachment.is_none()
                && matches!(turn.options.operation, NativeOperation::Message)
                && turn.session.is_none()
                && !turn.options.reconcile_goal
                && turn.options.extension.is_none()
                && turn.options.skill.is_none()
                && turn.options.mcp.is_none(),
            "Use a fresh visual review with images only. Extensions and session controls are unavailable."
        );
    } else {
        ensure!(
            turn.options.report.is_none()
                || turn.options.delegate == Some(delegation::Role::DesignReview),
            "Visual reports require visual analysis or an authorized Opus assignment"
        );
    }
    Ok(())
}

pub async fn run(
    turn: Turn,
    task_key: &str,
    emit: impl Fn(Signal) + Send + Sync + 'static,
    controls: Controls,
) -> Result<()> {
    run_in(turn, ClientHome::Conversation(task_key), emit, controls).await
}

enum ClientHome<'a> {
    Conversation(&'a str),
    Specialist(&'a tempfile::TempDir),
}

async fn run_in(
    turn: Turn,
    home: ClientHome<'_>,
    emit: impl Fn(Signal) + Send + Sync + 'static,
    mut controls: Controls,
) -> Result<()> {
    validate_scope(&turn)?;
    ensure!(
        matches!(home, ClientHome::Specialist(_)) == turn.options.delegate.is_some(),
        "Invalid specialist session scope"
    );
    ensure!(
        model_id(turn.provider, &turn.model)
            && identifier(&turn.effort)
            && turn.session.as_deref().is_none_or(identifier),
        "Invalid model, effort or session identifier"
    );
    ensure!(
        (!matches!(turn.options.operation, NativeOperation::Message)
            || !turn.prompt.trim().is_empty())
            // Component prompts can carry both the original objective and
            // this message, plus revision metadata and owner feedback.
            && (turn.options.delegate.is_some()
                || turn.prompt.len() <= 2 * MAX_MESSAGE_BYTES + 512 * 1024),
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
    let state = match home {
        ClientHome::Conversation(task_key) => {
            ensure!(Uuid::parse_str(task_key).is_ok(), "Invalid local task");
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
            state
        }
        // Never recreate a missing directory for a follow-up.
        ClientHome::Specialist(dir) => {
            ensure!(
                dir.path().parent() == Some(&root),
                "Invalid specialist storage root"
            );
            dir.path().to_owned()
        }
    };
    let meta = state.symlink_metadata()?;
    ensure!(
        meta.is_dir()
            && meta.uid() == root.metadata()?.uid()
            && meta.permissions().mode() & 0o077 == 0,
        "Expected a private provider directory"
    );
    let mut cmd = sandbox_with_options(turn.provider, &turn.cwd, &state, &root, &turn.options)?;
    crate::extensions::configure(&mut cmd, &turn)?;
    if turn.provider == Provider::Codex
        && (turn.options.reconcile_goal
            || matches!(
                turn.options.operation,
                NativeOperation::Goal { .. }
                    | NativeOperation::CompleteGoal
                    | NativeOperation::ClearGoal
            ))
    {
        cmd.args(["-c", "features.goals=true"]);
    }
    let images = read_images(&turn)?;
    emit(Signal::Status(format!(
        "Checking {:?} sign-in and model",
        turn.provider
    )));
    if turn.provider == Provider::Claude && turn.session.is_some() && turn.options.account.is_some()
    {
        // Claude accepts the saved identifier on its command line. Before
        // starting a process that can read it, verify the subscription in an
        // empty directory without access to this task's provider state.
        preflight_claude(&turn, catalog(Provider::Claude), &emit, &mut controls).await?;
    }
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
    validate_scope(&turn)?;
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

async fn preflight_claude(
    turn: &Turn,
    probe: impl Future<Output = Result<Catalog>>,
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    let identity = tokio::select! {
        biased;
        _ = cancel_before_start(controls, emit) => bail!("Stopped before loading the saved session"),
        result = probe => result?,
    };
    ensure!(
        identity.account.is_some() && identity.account == turn.options.account,
        "The signed-in Claude account changed or cannot be verified. Switch back or start a new session."
    );
    identity.verify(turn)
}

async fn drive(
    mut cmd: Command,
    provider: Provider,
    turn: Option<&Turn>,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<String> {
    ensure!(
        provider != Provider::OpenCode
            || (images.is_empty() && turn.is_none_or(|t| t.images.is_empty())),
        "OpenCode cannot send these images. Select a model with image support or detach the views."
    );
    ensure!(
        !matches!(provider, Provider::OpenCode) || turn.is_none_or(|t| t.options.account.is_none()),
        "OpenCode cannot verify this session owner. Start a new conversation."
    );
    arguments(provider, &mut cmd, turn);
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let outcome = async {
        let mut session = String::new();
        let init = async {
            let account_only = provider == Provider::Codex && turn.is_some_and(|t|
                matches!(t.options.operation, NativeOperation::ClearGoal | NativeOperation::CompleteGoal));
            let catalog = match (provider, turn) {
                // Cleanup operates on an unloaded thread. Its original model
                // may have retired. Always verify the owner in the outer gate.
                (Provider::Codex, _) if account_only => codex::account_only(&mut pipe).await?,
                (Provider::Codex, _) => codex::initialize(&mut pipe).await?,
                (Provider::Claude, _) => claude::initialize(&mut pipe).await?,
                // A session is opened in the project it works in, so its
                // models are checked there instead of in an empty folder.
                (Provider::OpenCode, Some(t)) => {
                    session = opencode::open(&mut pipe, t).await?;
                    return Ok(Catalog { account: None, source: String::new(), models: Vec::new() });
                }
                (Provider::OpenCode, None) => bail!("Use the catalog to check OpenCode"),
            };
            if let Some(t) = turn && !account_only {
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
            ensure!(
                t.options.account.is_none() || pipe.account == t.options.account,
                "The signed-in account changed or cannot be verified. Switch back or start a new session."
            );
            ensure!(t.options.delegate.is_none() || pipe.account.is_some(),
                "Cannot verify the specialist account. Check the subscription before retrying.");
            if let Some(identity) = &pipe.account {
                emit(Signal::Account(identity.clone()));
            }
            emit(Signal::Status(format!("Requested {} · {}", t.model, t.effort)));
            if provider != Provider::OpenCode {
                pipe.vision = catalog.models.iter().any(|m| m.id == t.model && m.images);
            }
            let attached;
            let images = if !t.options.files.is_empty() && matches!(t.options.operation, NativeOperation::Message) {
                let previews = attachments::previews(&t.options.files, pipe.vision, emit).await;
                attached = images.iter().cloned().chain(previews).collect::<Vec<_>>();
                attached.as_slice()
            } else {
                images
            };
            let result = match provider {
                Provider::Codex => codex::run(&mut pipe, t, images, emit, controls).await,
                Provider::Claude => claude::run(&mut pipe, t, images, emit, controls).await,
                Provider::OpenCode => opencode::run(&mut pipe, t, &session, images, emit, controls).await,
            };
            // The final event can race a user action. Stop accepting controls
            // before waiting for process exit. Never replay a late instruction.
            controls.close();
            while let Ok(control) = controls.try_recv() {
                if matches!(control, Control::Steer(_) | Control::SteerGoal { .. } | Control::Child { text: Some(_), .. }) {
                    emit(Signal::Status("The turn ended. The instruction was not sent.".into()));
                }
            }
            emit(Signal::ClientFinished { success: result.is_ok() });
            result?;
        }
        Ok(catalog.summary())
    }.await;
    pipe.close().await;
    outcome
}

struct Pipe {
    vision: bool,
    claude_compact: bool,
    claude_literal: bool,
    account: Option<String>,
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
            vision: false,
            claude_compact: false,
            claude_literal: false,
            account: None,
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
        timeout(Duration::from_secs(600), self.waiting()).await
            .context("Provider silent for 10 minutes. Check the checkout and connection before continuing")?
    }
    async fn read_event(&mut self, awaiting_decision: bool) -> Result<Value> {
        if awaiting_decision {
            self.waiting().await
        } else {
            self.next().await
        }
    }
    async fn waiting(&mut self) -> Result<Value> {
        self.rx.recv().await.context("Provider reader stopped")?
    }
    async fn close(&mut self) {
        self.input.take();
        // Observe exit without reaping the leader. Otherwise a well-behaved
        // client can exit on EOF and leave its subprocesses holding pipes.
        if let Some(id) = self.child.id() {
            use std::os::fd::{FromRawFd, OwnedFd};
            // SAFETY: this is our unreaped child. On success the new pidfd
            // has a single owner and is closed by OwnedFd on every path.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, id, 0) };
            if fd >= 0 {
                // SAFETY: pidfd_open returned a valid newly owned descriptor.
                let owned = unsafe { OwnedFd::from_raw_fd(fd as i32) };
                // SAFETY: AsyncFd takes sole ownership of the pidfd. The descriptor
                // stays open and unchanged until the registration is dropped.
                if let Ok(pid) = unsafe { tokio::io::unix::AsyncFd::register(owned) } {
                    let _ = timeout(Duration::from_secs(2), pid.readable()).await;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.terminate();
        let _ = self.child.wait().await;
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
