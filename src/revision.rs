//! Immutable source archives and a checkout-local compare-and-replace protocol.
//! Files are individually atomic. The durable intent covers the entire set,
//! including deletions, and is written before the first checkout mutation.

use crate::{
    project::{git, git_text},
    snapshot::{self, Dir, LIMIT, Tree},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use uuid::Uuid;

mod designs;

#[derive(Clone, Debug)]
pub struct Store {
    pub(crate) root: PathBuf,
    storage: PathBuf,
    turns: Arc<Mutex<crate::checkout::Cache>>,
    pub(crate) writers: Arc<crate::checkout::Writers>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Base {
    pub id: String,
    checkout: Checkout,
    dirty: BTreeSet<String>,
    // Archive identity only tracks executability. A design decision also
    // needs to detect a chmod between capture and review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    design_modes: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Checkout {
    pub(crate) root: PathBuf,
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) head: String,
    pub(crate) branch: String,
    pub(crate) index: String,
}

type Manifest = BTreeMap<String, (bool, String)>;

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn validate_digest(id: &str) -> Result<()> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid revision digest"
    );
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    // Validate the existing prefix before creating any missing directories.
    for parent in path.ancestors() {
        if parent.try_exists()? {
            ensure!(
                parent.canonicalize()? == parent,
                "Refusing a linked directory"
            );
            break;
        }
    }
    ensure!(
        !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "Refusing parent traversal"
    );
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let dir = Dir::open(path)?;
    let meta = dir.0.metadata()?;
    ensure!(
        path.canonicalize()? == path && meta.mode() & 0o077 == 0,
        "Expected an owner-only directory: {}",
        path.display()
    );
    File::open(path.parent().context("Missing parent")?)?.sync_all()?;
    Ok(())
}

pub(crate) fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    let mut bytes = vec![];
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File size limit exceeded");
    Ok(bytes)
}

// Only the journal permits replacement. A concurrent capture may already have
// published the same immutable bytes; verify those rather than overwriting them.
pub(crate) fn publish(path: &Path, bytes: &[u8], immutable: bool) -> Result<()> {
    let parent = path.parent().context("Missing parent")?;
    if !immutable || !path.try_exists()? {
        let mut stage = tempfile::NamedTempFile::new_in(parent)?;
        stage.write_all(bytes)?;
        stage.as_file().sync_all()?;
        if immutable {
            if let Err(e) = stage.persist_noclobber(path)
                && e.error.kind() != ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
        } else {
            stage.persist(path)?;
        }
        File::open(parent)?.sync_all()?;
    }
    if immutable {
        ensure!(
            bytes == read_file(path, bytes.len())?,
            "Corrupt archive object: {}",
            path.display()
        );
    }
    Ok(())
}

fn paths(a: &Tree, b: &Tree) -> Vec<String> {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| a.get(*name) != b.get(*name))
        .cloned()
        .collect()
}

impl Store {
    pub fn new(state: &Path, root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(
            Path::new(&git_text(&root, &["rev-parse", "--show-toplevel"])?) == root,
            "Select a Git checkout root"
        );
        let storage = std::path::absolute(state)?.join("revisions");
        ensure!(
            !storage.starts_with(&root),
            "Keep revision storage outside the checkout"
        );
        private_dir(&storage)?;
        for name in ["blobs", "trees", "operations", "checkpoints", "designs"] {
            private_dir(&storage.join(name))?;
        }
        Ok(Self {
            root,
            storage,
            turns: Arc::default(),
            writers: Arc::default(),
        })
    }

    pub(crate) fn checkpoints(&self) -> PathBuf {
        self.storage.join("checkpoints")
    }

    pub(crate) fn turn_cache(&self) -> Result<MutexGuard<'_, crate::checkout::Cache>> {
        self.turns
            .lock()
            .map_err(|_| anyhow::anyhow!("Git review cache unavailable"))
    }

    fn archive(&self, files: Tree) -> Result<String> {
        let id = snapshot::digest(&files);
        let mut manifest = Manifest::new();
        for (path, (exec, bytes)) in files {
            let hash = digest(&bytes);
            publish(&self.storage.join("blobs").join(&hash), &bytes, true)?;
            manifest.insert(path, (exec, hash));
        }
        publish(
            &self.storage.join("trees").join(&id),
            &serde_json::to_vec(&manifest)?,
            true,
        )?;
        Ok(id)
    }

    fn load(&self, id: &str) -> Result<Tree> {
        validate_digest(id)?;
        let manifest: Manifest =
            serde_json::from_slice(&read_file(&self.storage.join("trees").join(id), LIMIT)?)?;
        let mut remaining = LIMIT;
        let mut tree = Tree::new();
        for (path, (exec, hash)) in manifest {
            ensure!(snapshot::allowed(&path), "Invalid manifest path: {path:?}");
            validate_digest(&hash)?;
            let bytes = read_file(&self.storage.join("blobs").join(&hash), remaining)?;
            ensure!(digest(&bytes) == hash, "Corrupt revision blob: {path}");
            remaining -= bytes.len();
            tree.insert(path, (exec, bytes));
        }
        ensure!(snapshot::digest(&tree) == id, "Corrupt revision manifest");
        Ok(tree)
    }

    fn checkout(&self) -> Result<Checkout> {
        Ok(crate::checkout::git::anchor(&self.root)?.0)
    }

    // Compare the index with a pinned commit only. Asking Git for worktree
    // status can start arbitrary clean filters via .gitattributes. Read the
    // actual untransformed worktree bytes separately below.
    fn staged(&self, checkout: &Checkout) -> Result<BTreeSet<String>> {
        let changes = git(
            &self.root,
            &[
                "diff-index",
                "--cached",
                "--name-only",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                &checkout.head,
                "--",
            ],
        )?;
        let mut paths = BTreeSet::new();
        for name in changes.split(|&v| v == 0).filter(|s| !s.is_empty()) {
            let path = std::str::from_utf8(name)?;
            if snapshot::allowed(path) {
                paths.insert(path.to_owned());
            }
        }
        Ok(paths)
    }

    pub fn capture(&self) -> Result<Base> {
        self.capture_source(false)
    }

    pub(crate) fn capture_design(&self) -> Result<Base> {
        self.capture_source(true)
    }

    fn capture_source(&self, design: bool) -> Result<Base> {
        let reader = self.lease(false)?;
        let checkout = self.checkout()?;
        let (files, dirty, design_modes) = if design {
            // A is the working source, including the owner's uncommitted
            // files. The decision checks A directly, never a diff to HEAD.
            let files = snapshot::working(&self.root, &self.root)?;
            let (modes, _) = designs::modes(&reader, &files)?;
            ensure!(
                files == snapshot::working(&self.root, &self.root)?,
                "Files changed during design capture"
            );
            (files, BTreeSet::new(), Some(modes))
        } else {
            let mut dirty = self.staged(&checkout)?;
            let files = snapshot::stable(&self.root, &self.root)?;
            dirty.extend(paths(
                &files,
                &snapshot::committed(&self.root, &checkout.head)?,
            ));
            (files, dirty, None)
        };
        ensure!(
            checkout == self.checkout()?,
            "Checkout changed during capture"
        );
        drop(reader);
        Ok(Base {
            id: self.archive(files)?,
            checkout,
            dirty,
            design_modes,
        })
    }

    #[cfg(test)]
    pub fn freeze(&self, draft: &Path) -> Result<String> {
        let draft = std::path::absolute(draft)?;
        ensure!(
            draft.canonicalize()? == draft
                && !draft.starts_with(&self.root)
                && !draft.starts_with(&self.storage)
                && !draft.join(".git").try_exists()?,
            "Select a separate non-Git draft"
        );
        self.archive(snapshot::stable(&self.root, &draft)?)
    }

    pub fn materialize(&self, id: &str, dest: &Path) -> Result<()> {
        let dest = std::path::absolute(dest)?;
        ensure!(
            !dest.starts_with(&self.root) && !dest.starts_with(&self.storage),
            "Select a separate draft directory"
        );
        let tree = self.load(id)?;
        if dest.try_exists()? {
            ensure!(dest.canonicalize()? == dest, "Refusing a linked draft");
            let dir = Dir::open(&dest)?;
            ensure!(
                fs::read_dir(&dest)?.next().is_none(),
                "Destination must be empty"
            );
            dir.0.set_permissions(Permissions::from_mode(0o700))?;
        }
        private_dir(&dest)?;
        snapshot::write(tree, &dest)
    }

    pub fn changes(&self, from: &str, to: &str) -> Result<Vec<String>> {
        Ok(paths(&self.load(from)?, &self.load(to)?))
    }

    /// Display only archived bytes. The working draft and the live checkout
    /// might both have changed since the owner opened this revision.
    pub fn diff(&self, base: &str, target: &str, path: &str) -> Result<String> {
        ensure!(snapshot::allowed(path), "Unexpected file name");
        let before = self.load(base)?.remove(path);
        let after = self.load(target)?.remove(path);
        ensure!(before != after, "File is unchanged");
        let mode = |value: &Option<(bool, Vec<u8>)>| match value {
            None => "Absent",
            Some((true, _)) => "Executable",
            Some(_) => "Regular file",
        };
        let header = format!("{} → {}", mode(&before), mode(&after));
        let (_, old) = before.unwrap_or_default();
        let (_, new) = after.unwrap_or_default();
        let size = format!("{} → {} bytes", old.len(), new.len());
        if old.len() + new.len() > 1024 * 1024 {
            return Ok(format!("{header}  ·  {size}\nToo large for inline review."));
        }
        let Some((old, new)) = std::str::from_utf8(&old)
            .ok()
            .zip(std::str::from_utf8(&new).ok())
            .filter(|(a, b)| !a.contains('\0') && !b.contains('\0'))
        else {
            return Ok(format!("{header}  ·  {size}\nBinary change."));
        };
        let delta = similar::TextDiff::configure()
            .timeout(std::time::Duration::from_millis(250))
            .diff_lines(old, new);
        Ok(format!("{header}  ·  {size}\n{}", delta.unified_diff()))
    }

    // Replay only whole files that still have their original preimages. The
    // result is a new revision for review, never an update to the checkout.
    #[cfg(test)]
    pub fn rebase(&self, base: &Base, id: &str) -> Result<(Base, String)> {
        ensure!(base.design_modes.is_none(), "A design cannot be rebased");
        let root = self.lease(false)?;
        self.ensure_checkout(&root, &base.checkout)?;
        let current = self.capture()?;
        ensure!(
            current.checkout == base.checkout,
            "Checkout changed during rebase"
        );
        let original = self.load(&base.id)?;
        let mut candidate = self.load(id)?;
        let mut merged = self.load(&current.id)?;
        let changed = paths(&original, &candidate);
        ensure!(!changed.is_empty(), "This draft has no source changes");
        for path in changed {
            ensure!(
                !base.dirty.contains(&path)
                    && !current.dirty.contains(&path)
                    && original.get(&path) == merged.get(&path),
                "Resolve competing changes to {path} before rebasing"
            );
            // An ignored file may exist even though neither tree lists it.
            if !original.contains_key(&path)
                && let Some(parent) = root.parent(&path, false)?
            {
                let dest = parent.at(path.rsplit('/').next().unwrap());
                ensure!(
                    matches!(dest.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound),
                    "The checkout already contains {path}"
                );
            }
            if let Some(entry) = candidate.remove(&path) {
                merged.insert(path, entry);
            } else {
                merged.remove(&path);
            }
        }
        drop(original);
        drop(candidate);
        // Materializing also rejects file/directory collisions. Re-enumerate
        // with the combined ignore rules before publishing the new revision.
        let expected = snapshot::digest(&merged);
        let scratch = tempfile::tempdir_in(&self.storage)?;
        snapshot::write(merged, scratch.path())?;
        let verified = snapshot::working(&self.root, scratch.path())?;
        ensure!(
            snapshot::digest(&verified) == expected,
            "Rebased files would be ignored"
        );
        ensure!(
            snapshot::digest(&snapshot::working(&self.root, &self.root)?) == current.id,
            "Source changed during rebase"
        );
        self.ensure_checkout(&root, &base.checkout)?;
        Ok((current, self.archive(verified)?))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Applying,
    Undoing,
    Applied,
    Undone,
    Aborted,
}

impl Phase {
    fn pending(self) -> bool {
        matches!(self, Self::Applying | Self::Undoing)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Undone => "undone",
            Self::Aborted => "aborted",
            Self::Applying | Self::Undoing => "conflict",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Intent {
    operation: String,
    phase: Phase,
    // Legacy operations remain restricted to main. An independently verified
    // reverse-only change uses the exact branch pinned at the start of a turn.
    #[serde(default)]
    local_undo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    design_modes: Option<String>,
    checkout: Checkout,
    before: String,
    after: String,
    // Source identity includes the executable bit. Keep the exact owner modes
    // separately so an undo also restores a file that was previously private.
    modes: BTreeMap<String, u32>,
}

#[derive(Debug, Eq, PartialEq)]
struct Image {
    bytes: Vec<u8>,
    mode: u32,
}

// A byte comparison alone cannot see an editor that already has the inode
// open for writing. Probe before recording an intent, then guard the displaced
// inode itself while validating and unlinking the private swap. A normal
// editor opening the visible name after the exchange sees the new file.
struct ReadLease(File);

impl ReadLease {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "Expected a single regular file"
        );
        let fd = file.as_raw_fd();
        // Linux asm-generic/fcntl.h. libc does not export F_SETSIG on Fedora.
        // SIGURG is ignored by default. Check the descriptor with F_GETLEASE
        // instead of installing or changing a signal handler for the desktop.
        const F_SETSIG: libc::c_int = 10;
        // SAFETY: fd belongs to the open file and each command takes an int.
        if unsafe { libc::fcntl(fd, F_SETSIG, libc::SIGURG) } < 0
            || unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) } < 0
        {
            return Err(std::io::Error::last_os_error()).context(
                "The file is open for writing or the filesystem cannot verify exclusive access",
            );
        }
        Ok(Self(file))
    }

    fn check(&self, path: &Path) -> Result<()> {
        let held = self.0.metadata()?;
        let live = path.symlink_metadata()?;
        // SAFETY: this read-only query refers to the owned descriptor above.
        let lease = unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_GETLEASE) };
        ensure!(
            lease == libc::F_RDLCK
                && held.nlink() == 1
                && (held.dev(), held.ino()) == (live.dev(), live.ino()),
            "The file changed or an editor requested write access"
        );
        Ok(())
    }
}

fn image(path: &Path) -> Result<Option<Image>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0,
        "Expected a regular file without hard links or special permissions"
    );
    let mut bytes = vec![];
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "File size limit exceeded");
    Ok(Some(Image {
        bytes,
        mode: meta.mode() & 0o777,
    }))
}

struct Change {
    path: String,
    swap: String,
    before: Option<Image>,
    after: Option<Image>,
}

impl Change {
    fn leaf(&self) -> &str {
        self.path.rsplit('/').next().unwrap()
    }

    // No overwrite fallback. Both endpoints are single path components below
    // one open directory. Slashes and NULs are rejected before this point.
    fn rename(dir: &Dir, from: &str, to: &str, flags: u32) -> Result<()> {
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        let fd = dir.0.as_raw_fd();
        // SAFETY: fd stays open and both C strings live across the syscall.
        if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), flags) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    fn actual(&self, root: &Dir) -> Result<Option<Image>> {
        match root.parent(&self.path, false)? {
            Some(dir) => image(&dir.at(self.leaf())),
            None => Ok(None),
        }
    }

    fn check(&self, root: &Dir, after: bool) -> Result<()> {
        let expected = if after { &self.after } else { &self.before };
        ensure!(
            &self.actual(root)? == expected,
            "Source changed at {}",
            self.path
        );
        Ok(())
    }

    fn replace(&self, root: &Dir, reverse: bool) -> Result<()> {
        let (old, new) = if reverse {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        };
        let dir = root
            .parent(&self.path, new.is_some())?
            .context("Missing parent")?;
        let temp = dir.at(&self.swap);
        if let Some(new) = new {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(&new.bytes)?;
            file.set_permissions(Permissions::from_mode(new.mode))?;
            file.sync_all()?;
            dir.0.sync_all()?;
        }
        ensure!(&image(&dir.at(self.leaf()))? == old, "Preimage changed");
        self.exchange(&dir, old, new)
    }

    fn exchange(&self, dir: &Dir, old: &Option<Image>, new: &Option<Image>) -> Result<()> {
        let leaf = self.leaf();
        let temp = dir.at(&self.swap);
        let dest = dir.at(leaf);
        match (old, new) {
            (None, Some(_)) => Self::rename(dir, &self.swap, leaf, libc::RENAME_NOREPLACE)?,
            (Some(_), None) => Self::rename(dir, leaf, &self.swap, libc::RENAME_NOREPLACE)?,
            (Some(_), Some(_)) => Self::rename(dir, &self.swap, leaf, libc::RENAME_EXCHANGE)?,
            (None, None) => bail!("Empty change"),
        }
        dir.0.sync_all()?;
        ensure!(&image(&dest)? == new, "Another process changed this file");
        if old.is_some() {
            let checked = ReadLease::acquire(&temp).and_then(|lease| {
                ensure!(
                    &image(&temp)? == old,
                    "An editor saved this file during replacement"
                );
                lease.check(&temp)?;
                Ok(lease)
            });
            let _lease = match checked {
                Ok(lease) => lease,
                Err(error) => {
                    // A concurrent save landed between the check and exchange.
                    // Return its bytes to the owner, preserving any later race too.
                    if &image(&dest)? == new {
                        let flag = if new.is_some() {
                            libc::RENAME_EXCHANGE
                        } else {
                            libc::RENAME_NOREPLACE
                        };
                        Self::rename(dir, &self.swap, leaf, flag)?;
                        dir.0.sync_all()?;
                    }
                    return Err(error);
                }
            };
            // The identical preimage is already durable in the blob store.
            fs::remove_file(temp)?;
            dir.0.sync_all()?;
        }
        Ok(())
    }
}

// A concurrent fork may briefly inherit the open file description until exec.
// Explicit unlock releases the lease immediately even in that window.
struct Lease(Dir);
impl std::ops::Deref for Lease {
    type Target = Dir;
    fn deref(&self) -> &Dir {
        &self.0
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.0.unlock();
    }
}

impl Store {
    fn lease(&self, exclusive: bool) -> Result<Lease> {
        let dir = Dir::open(&self.root)?;
        if exclusive {
            dir.0.try_lock()
        } else {
            dir.0.try_lock_shared()
        }
        .context("Another review is using this checkout")?;
        Ok(Lease(dir))
    }

    fn ensure_checkout(&self, root: &Dir, expected: &Checkout) -> Result<()> {
        ensure!(
            expected.branch.starts_with("refs/heads/"),
            "Cannot undo on a detached HEAD"
        );
        let pinned = root.0.metadata()?;
        ensure!(
            (pinned.dev(), pinned.ino()) == (expected.device, expected.inode)
                && expected == &self.checkout()?,
            "Checkout, branch, HEAD or index changed"
        );
        Ok(())
    }

    fn intent_path(&self, operation: &str) -> Result<PathBuf> {
        let uuid = Uuid::parse_str(operation).context("Expected an operation UUID")?;
        Ok(self.storage.join("operations").join(format!("{uuid}.json")))
    }

    fn record(&self, intent: &Intent) -> Result<()> {
        publish(
            &self.intent_path(&intent.operation)?,
            &serde_json::to_vec(intent)?,
            false,
        )
    }

    fn intents(&self) -> Result<Vec<Intent>> {
        let mut operations = vec![];
        for item in fs::read_dir(self.storage.join("operations"))? {
            let path = item?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let intent: Intent = serde_json::from_slice(&read_file(&path, LIMIT)?)?;
                ensure!(
                    path == self.intent_path(&intent.operation)?,
                    "Mismatched journal entry"
                );
                operations.push(intent);
            }
        }
        Ok(operations)
    }

    fn idle(&self) -> Result<()> {
        for intent in self.intents()? {
            ensure!(
                !intent.phase.pending(),
                "Resolve interrupted operation {} first",
                intent.operation
            );
        }
        Ok(())
    }

    // The operation contains references, never arbitrary write payloads. Rebuild
    // the plan only from verified trees even for a recovery or an undo.
    fn plan(&self, intent: &Intent) -> Result<Vec<Change>> {
        ensure!(
            if intent.design_modes.is_some() {
                !intent.local_undo
                    && intent.phase != Phase::Undoing
                    && intent.checkout.branch.starts_with("refs/heads/")
            } else if intent.local_undo {
                intent.phase == Phase::Undoing
            } else {
                intent.checkout.branch == "refs/heads/main"
            },
            "This operation is not valid on the selected branch"
        );
        let mut a = self.load(&intent.before)?;
        let mut b = self.load(&intent.after)?;
        if let Some(fingerprint) = &intent.design_modes {
            ensure!(
                self.design_receipt(&intent.checkout, &intent.before, &intent.after, fingerprint)?
                    == intent.modes,
                "Design receipt changed"
            );
        }
        let names = paths(&a, &b);
        ensure!(
            !names.is_empty() && names.len() == intent.modes.len(),
            "Empty or incomplete change set"
        );
        let mut changes = vec![];
        for (i, path) in names.into_iter().enumerate() {
            if intent.design_modes.is_some() {
                designs::validate(&path, &a, &b)?;
            }
            let mode = *intent.modes.get(&path).context("Missing original mode")?;
            ensure!(mode <= 0o777, "Invalid source mode");
            let before = if let Some((exec, bytes)) = a.remove(&path) {
                ensure!(
                    exec == (mode & 0o111 != 0),
                    "Executable bit changed: {path}"
                );
                Some(Image { bytes, mode })
            } else {
                None
            };
            let after = b.remove(&path).map(|(exec, bytes)| {
                let mode = if exec != (mode & 0o111 != 0) {
                    if exec {
                        mode | ((mode & 0o444) >> 2)
                    } else {
                        mode & !0o111
                    }
                } else {
                    mode
                };
                Image { bytes, mode }
            });
            changes.push(Change {
                path,
                before,
                after,
                swap: format!(".mark-swap-{}-{i}", intent.operation),
            });
        }
        // New files first, updates next, deletions last. Undo runs in reverse.
        changes.sort_by_key(|c| (c.after.is_none(), c.before.is_some()));
        Ok(changes)
    }

    #[cfg(test)]
    fn prepare(&self, root: &Dir, base: &Base, id: &str, operation: &str) -> Result<Intent> {
        ensure!(
            base.design_modes.is_none(),
            "Choose a design in its comparison"
        );
        ensure!(
            !self.intent_path(operation)?.try_exists()?,
            "Operation already recorded"
        );
        self.ensure_checkout(root, &base.checkout)?;
        let files = snapshot::working(&self.root, &self.root)?;
        ensure!(
            snapshot::digest(&files) == base.id,
            "Source changed since this draft was started"
        );
        let dirty = self.staged(&base.checkout)?;
        let mut modes = BTreeMap::new();
        for path in self.changes(&base.id, id)? {
            ensure!(
                !base.dirty.contains(&path) && !dirty.contains(&path),
                "Owner changes must be resolved first: {path}"
            );
            let mode = if files.contains_key(&path) {
                let parent = root.parent(&path, false)?.context("Missing parent")?;
                let leaf = path.rsplit('/').next().unwrap();
                image(&parent.at(leaf))?
                    .context("Missing source file")?
                    .mode
            } else {
                0o600
            };
            modes.insert(path, mode);
        }
        Ok(Intent {
            operation: operation.into(),
            phase: Phase::Applying,
            local_undo: false,
            design_modes: None,
            checkout: base.checkout.clone(),
            before: base.id.clone(),
            after: id.into(),
            modes,
        })
    }

    #[cfg(test)]
    pub fn apply(&self, base: &Base, id: &str, operation: &str) -> Result<()> {
        let root = self.lease(true)?;
        self.idle()?;
        let mut intent = self.prepare(&root, base, id, operation)?;
        self.execute(&root, &mut intent)
    }

    pub fn undo(&self, operation: &str) -> Result<()> {
        let root = self.lease(true)?;
        self.idle()?;
        let mut intent: Intent =
            serde_json::from_slice(&read_file(&self.intent_path(operation)?, LIMIT)?)?;
        ensure!(
            !intent.local_undo
                && intent.design_modes.is_none()
                && intent.operation == operation
                && intent.phase == Phase::Applied,
            "No applied operation to undo"
        );
        intent.phase = Phase::Undoing;
        self.execute(&root, &mut intent)
    }

    pub(crate) fn recorded(&self, operation: &str) -> Result<bool> {
        Ok(self.intent_path(operation)?.try_exists()?)
    }

    /// A sparse, reverse-only intent. No other source file can be restored by
    /// this journal entry, even after a crash between the two halves of a move.
    pub(crate) fn restore_turn(
        &self,
        expected: &Checkout,
        operation: String,
        before: Tree,
        after: Tree,
        modes: BTreeMap<String, u32>,
    ) -> Result<()> {
        let root = self.lease(true)?;
        self.idle()?;
        ensure!(
            !self.recorded(&operation)?,
            "Undo has already been attempted"
        );
        self.ensure_checkout(&root, expected)?;
        let mut intent = Intent {
            operation,
            phase: Phase::Undoing,
            local_undo: true,
            design_modes: None,
            checkout: expected.clone(),
            before: self.archive(before)?,
            after: self.archive(after)?,
            modes,
        };
        self.execute(&root, &mut intent)
    }

    fn execute(&self, root: &Dir, intent: &mut Intent) -> Result<()> {
        let reverse = intent.phase == Phase::Undoing;
        let mut plan = self.plan(intent)?;
        if reverse {
            plan.reverse();
        }
        self.ensure_checkout(root, &intent.checkout)?;
        for change in &plan {
            change.check(root, reverse)?;
            if let Some(parent) = root.parent(&change.path, false)? {
                let expected = if reverse {
                    &change.after
                } else {
                    &change.before
                };
                if expected.is_some() {
                    ReadLease::acquire(&parent.at(change.leaf()))
                        .with_context(|| format!("Cannot safely replace {}", change.path))?;
                }
                ensure!(
                    !parent.at(&change.swap).try_exists()?,
                    "Recovery file already exists"
                );
            }
        }
        self.record(intent)?;
        let write = || -> Result<()> {
            for change in &plan {
                self.ensure_checkout(root, &intent.checkout)?;
                change
                    .replace(root, reverse)
                    .with_context(|| format!("Replacing {}", change.path))?;
            }
            self.ensure_checkout(root, &intent.checkout)?;
            for change in &plan {
                change.check(root, !reverse)?;
            }
            if !reverse && intent.design_modes.is_none() {
                ensure!(
                    snapshot::digest(&snapshot::working(&self.root, &self.root)?) == intent.after,
                    "Checkout differs from reviewed revision"
                );
            }
            self.ensure_checkout(root, &intent.checkout)
        };
        if let Err(error) = write() {
            let result = self.reconcile(root, intent, &plan);
            if let Err(recovery) = result {
                return Err(error.context(format!(
                    "Checkout conflict, preserve recovery files: {recovery:#}"
                )));
            }
            if intent.phase
                != if reverse {
                    Phase::Undone
                } else {
                    Phase::Applied
                }
            {
                return Err(error);
            }
            return Ok(());
        }
        intent.phase = if reverse {
            Phase::Undone
        } else {
            Phase::Applied
        };
        self.record(intent)
    }

    // All postimages complete a transition. All preimages abandon it. A known
    // partial transition is conditionally rolled back to its starting side.
    // Unknown files or backups block writes and remain available for inspection.
    fn reconcile(&self, root: &Dir, intent: &mut Intent, plan: &[Change]) -> Result<()> {
        self.ensure_checkout(root, &intent.checkout)?;
        let reverse = intent.phase == Phase::Undoing;
        let mut completed = vec![];
        for change in plan {
            let current = change.actual(root)?;
            ensure!(
                current == change.before || current == change.after,
                "Unexpected bytes at {}",
                change.path
            );
            if (current == change.after) != reverse {
                completed.push(change);
            }
            if let Some(dir) = root.parent(&change.path, false)?
                && let Some(swap) = image(&dir.at(&change.swap))?
            {
                ensure!(
                    change.before.as_ref() == Some(&swap) || change.after.as_ref() == Some(&swap),
                    "Unknown backup at {}",
                    change.swap
                );
            }
        }
        for change in plan {
            if let Some(dir) = root.parent(&change.path, false)? {
                let temp = dir.at(&change.swap);
                if temp.try_exists()? {
                    let lease = ReadLease::acquire(&temp)?;
                    let swap = image(&temp)?.context("Missing recovery file")?;
                    ensure!(
                        change.before.as_ref() == Some(&swap)
                            || change.after.as_ref() == Some(&swap),
                        "Backup changed"
                    );
                    lease.check(&temp)?;
                    fs::remove_file(temp)?;
                    dir.0.sync_all()?;
                }
            }
        }
        let complete = completed.len() == plan.len();
        if !complete {
            for change in completed.into_iter().rev() {
                self.ensure_checkout(root, &intent.checkout)?;
                change.replace(root, !reverse)?;
            }
        }
        self.ensure_checkout(root, &intent.checkout)?;
        for change in plan {
            change.check(root, complete != reverse)?;
        }
        if complete && !reverse && intent.design_modes.is_none() {
            ensure!(
                snapshot::digest(&snapshot::working(&self.root, &self.root)?) == intent.after,
                "Other source files changed during application"
            );
        }
        self.ensure_checkout(root, &intent.checkout)?;
        intent.phase = match (reverse, complete) {
            (true, true) => Phase::Undone,
            (false, false) => Phase::Aborted,
            _ => Phase::Applied,
        };
        self.record(intent)
    }

    pub fn recover(&self) -> Result<Vec<(String, String)>> {
        let root = self.lease(true)?;
        let mut results = vec![];
        for mut intent in self.intents()? {
            if intent.phase.pending() {
                let result = self.plan(&intent).and_then(|mut plan| {
                    if intent.phase == Phase::Undoing {
                        plan.reverse();
                    }
                    self.reconcile(&root, &mut intent, &plan)
                });
                if result.is_err() {
                    results.push((intent.operation, "conflict".to_owned()));
                    continue;
                }
            }
            results.push((intent.operation, intent.phase.label().to_owned()));
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        tmp: tempfile::TempDir,
        store: Store,
        base: Base,
        draft: PathBuf,
        op: String,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().join("checkout");
            fs::create_dir(&root)?;
            git(&root, &["init", "--quiet", "--initial-branch=main"])?;
            for (file, contents) in [
                (".gitignore", "cache/\n"),
                ("file", "base"),
                ("owner", "owner value"),
                ("old", "obsolete"),
            ] {
                fs::write(root.join(file), contents)?;
            }
            fs::set_permissions(root.join("file"), Permissions::from_mode(0o640))?;
            git(&root, &["add", "."])?;
            git(
                &root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "-qm",
                    "fixture",
                ],
            )?;
            fs::write(root.join("owner"), "staged")?;
            git(&root, &["add", "owner"])?;
            fs::write(root.join("owner"), "unstaged")?;
            fs::write(root.join("local"), "untracked")?;
            let store = Store::new(&tmp.path().join("state"), &root)?;
            let base = store.capture()?;
            let draft = tmp.path().join("draft");
            fs::create_dir(&draft)?;
            store.materialize(&base.id, &draft)?;
            let op = Uuid::new_v4().to_string();
            Ok(Self {
                tmp,
                store,
                base,
                draft,
                op,
            })
        }

        fn candidate(&self) -> Result<String> {
            fs::create_dir(self.draft.join("src"))?;
            fs::write(self.draft.join("src/new"), [0, 1, 2, 255])?;
            fs::write(self.draft.join("file"), "candidate")?;
            fs::set_permissions(self.draft.join("file"), Permissions::from_mode(0o700))?;
            fs::remove_file(self.draft.join("old"))?;
            self.store.freeze(&self.draft)
        }

        fn reopen(&self) -> Result<String> {
            let store = Store::new(&self.tmp.path().join("state"), &self.store.root)?;
            let results = store.recover()?;
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].0, self.op);
            Ok(results[0].1.clone())
        }
    }

    #[test]
    fn diffs_use_saved_content_and_identify_modes_deletions_and_binary_files() -> Result<()> {
        let f = Fixture::new()?;
        let id = f.candidate()?;
        fs::write(f.draft.join("file"), "unsaved")?;
        let patch = |name| f.store.diff(&f.base.id, &id, name);
        let text = patch("file")?;
        assert!(text.contains("Regular file → Executable"));
        assert!(text.contains("-base") && text.contains("+candidate") && !text.contains("unsaved"));
        assert!(patch("old")?.contains("-obsolete"));
        assert!(patch("src/new")?.contains("Binary change"));
        assert!(patch("../file").is_err() && patch("owner").is_err());
        Ok(())
    }

    #[test]
    fn immutable_round_trip_filters_output_and_validates_blob_bytes() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let copy = f.tmp.path().join("second");
        let preview = f.tmp.path().join("preview");
        assert_eq!(snapshot::capture(&s.root, None, &preview)?, f.base.id);
        for name in ["cache", "node_modules", ".next", "public/r", "briefs"] {
            fs::create_dir_all(f.draft.join(name))?;
            fs::write(f.draft.join(name).join("secret"), "discard")?;
        }
        fs::write(f.draft.join(".env.local"), "discard")?;
        assert_eq!(s.freeze(&f.draft)?, f.base.id);
        let alias = f.tmp.path().join("draft-alias");
        symlink(&f.draft, &alias)?;
        assert!(s.freeze(&alias).is_err());
        let id = f.candidate()?;
        assert_eq!(s.changes(&f.base.id, &id)?, ["file", "old", "src/new"]);
        fs::write(f.draft.join("file"), "later")?;
        s.materialize(&id, &copy)?;
        assert_eq!(fs::read_to_string(copy.join("file"))?, "candidate");
        assert!(s.materialize(&id, &copy).is_err());
        assert!(!copy.join("cache").exists());
        assert!(!copy.join(".env.local").exists());
        assert!(!copy.join(".git").exists());
        symlink("file", f.draft.join("link"))?;
        assert!(s.freeze(&f.draft).is_err());
        let target = f.tmp.path().join("redirect");
        symlink(&s.root, &target)?;
        assert!(s.materialize(&id, &target.join("escape")).is_err());
        assert!(!s.root.join("escape").exists());
        fs::write(
            s.storage.join("blobs").join(digest(b"candidate")),
            b"corrupt",
        )?;
        assert!(s.changes(&f.base.id, &id).is_err());
        assert!(s.materialize(&id, &f.tmp.path().join("bad")).is_err());
        assert!(s.apply(&f.base, &id, &f.op).is_err());
        assert_eq!(s.capture()?.id, f.base.id);
        Ok(())
    }

    #[test]
    fn apply_undo_keep_owner_files_staged_index_and_exact_modes() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let index = fs::read(s.root.join(".git/index"))?;
        let id = f.candidate()?;
        let base: Base = serde_json::from_slice(&serde_json::to_vec(&f.base)?)?;
        s.apply(&base, &id, &f.op)?;
        assert_eq!(f.reopen()?, "applied");
        assert_eq!(s.capture()?.id, id);
        assert!(s.apply(&base, &id, &f.op).is_err());
        assert_eq!(fs::read(s.root.join("src/new"))?, [0, 1, 2, 255]);
        assert_eq!(fs::read_to_string(s.root.join("owner"))?, "unstaged");
        assert_eq!(fs::metadata(s.root.join("file"))?.mode() & 0o777, 0o750);
        fs::write(s.root.join("file"), "edited since apply")?;
        assert!(s.undo(&f.op).is_err());
        assert_eq!(
            fs::read_to_string(s.root.join("file"))?,
            "edited since apply"
        );
        fs::write(s.root.join("file"), "candidate")?;
        fs::write(s.root.join("local"), "more owner work")?;
        s.undo(&f.op)?;
        assert_eq!(f.reopen()?, "undone");
        assert!(s.undo(&f.op).is_err());
        assert!(!s.root.join("src/new").exists());
        assert_eq!(fs::read_to_string(s.root.join("file"))?, "base");
        assert_eq!(fs::metadata(s.root.join("file"))?.mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(s.root.join("old"))?, "obsolete");
        assert_eq!(fs::read_to_string(s.root.join("local"))?, "more owner work");
        assert_eq!(fs::read(s.root.join(".git/index"))?, index);
        Ok(())
    }

    #[test]
    fn drift_dirty_paths_and_concurrent_writers_are_rejected() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let id = f.candidate()?;
        for file in ["owner", "local"] {
            fs::write(f.draft.join(file), "overwrite")?;
            assert!(s.apply(&f.base, &s.freeze(&f.draft)?, &f.op).is_err());
            fs::copy(s.root.join(file), f.draft.join(file))?;
        }
        let guard = s.lease(true)?;
        assert!(s.capture().is_err());
        assert!(s.apply(&f.base, &id, &f.op).is_err());
        drop(guard);
        fs::write(s.root.join("file"), "changed outside")?;
        assert!(s.apply(&f.base, &id, &f.op).is_err());
        fs::write(s.root.join("file"), "base")?;
        git(&s.root, &["branch", "-m", "other"])?;
        assert!(s.apply(&f.base, &id, &f.op).is_err());
        assert!(s.apply(&s.capture()?, &id, &f.op).is_err());
        git(&s.root, &["branch", "-m", "main"])?;
        git(&s.root, &["add", "owner"])?;
        assert!(s.apply(&f.base, &id, &f.op).is_err());
        assert!(s.recover()?.is_empty());
        assert_eq!(s.capture()?.id, f.base.id);
        Ok(())
    }

    #[test]
    fn rebase_preserves_independent_accepted_files_and_requires_a_new_apply() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let first = f.tmp.path().join("first");
        s.materialize(&f.base.id, &first)?;
        fs::write(first.join("component-a"), "accepted earlier")?;
        let a = s.freeze(&first)?;
        let b = f.candidate()?;
        s.apply(&f.base, &a, &Uuid::new_v4().to_string())?;
        assert!(s.apply(&f.base, &b, &f.op).is_err());
        let index = fs::read(s.root.join(".git/index"))?;
        let (current, merged) = s.rebase(&f.base, &b)?;
        assert_eq!(current.id, a);
        assert_eq!(s.capture()?.id, a);
        assert_eq!(s.changes(&a, &merged)?, ["file", "old", "src/new"]);
        assert_eq!(s.changes(&b, &merged)?, ["component-a"]);
        assert_eq!(fs::read(s.root.join(".git/index"))?, index);
        s.apply(&current, &merged, &f.op)?;
        assert_eq!(s.capture()?.id, merged);
        assert_eq!(
            fs::read_to_string(s.root.join("component-a"))?,
            "accepted earlier"
        );
        s.undo(&f.op)?;
        assert_eq!(s.capture()?.id, a);
        Ok(())
    }

    #[test]
    fn rebase_refuses_same_file_hidden_files_shape_changes_and_changed_index() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let b = f.candidate()?;
        fs::write(f.draft.join("owner"), "replacing staged changes")?;
        assert!(s.rebase(&f.base, &s.freeze(&f.draft)?).is_err());
        fs::write(s.root.join("file"), "competing component")?;
        assert!(s.rebase(&f.base, &b).is_err());
        fs::write(s.root.join("file"), "base")?;
        fs::write(s.root.join("src"), "a file in the way")?;
        assert!(s.rebase(&f.base, &b).is_err());
        fs::remove_file(s.root.join("src"))?;
        fs::write(s.root.join(".gitignore"), "src/\n")?;
        assert!(s.rebase(&f.base, &b).is_err());
        fs::create_dir(s.root.join("src"))?;
        fs::write(s.root.join("src/new"), "hidden owner file")?;
        assert!(s.rebase(&f.base, &b).is_err());
        assert_eq!(
            fs::read_to_string(s.root.join("src/new"))?,
            "hidden owner file"
        );
        fs::remove_file(s.root.join("src/new"))?;
        fs::write(s.root.join(".gitignore"), "cache/\n")?;
        git(&s.root, &["add", "owner"])?;
        assert!(s.rebase(&f.base, &b).is_err());
        assert!(s.recover()?.is_empty());
        Ok(())
    }

    #[test]
    fn capturing_and_reading_evidence_never_start_filters_or_monitors() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        // The index differs from HEAD even though the worktree matches it.
        fs::write(s.root.join("owner"), "owner value")?;
        let index = fs::read(s.root.join(".git/index"))?;
        fs::write(s.root.join(".gitattributes"), "file filter=sentinel\n")?;
        fs::write(s.root.join("file"), "changed contents\n")?;
        git(
            &s.root,
            &[
                "config",
                "--local",
                "filter.sentinel.clean",
                "touch filter-ran && cat",
            ],
        )?;
        git(
            &s.root,
            &[
                "config",
                "--local",
                "core.fsmonitor",
                "touch monitor-ran; exit 1",
            ],
        )?;
        let base = s.capture()?;
        let live = snapshot::working(&s.root, &s.root)?;
        assert_eq!(snapshot::digest(&live), base.id);
        assert!(base.dirty.contains("owner"));
        assert!(base.dirty.contains("file"));
        assert!(!base.dirty.contains("old"));
        assert_eq!(live["file"].1, b"changed contents\n");
        assert_eq!(fs::read(s.root.join(".git/index"))?, index);
        assert!(!s.root.join("filter-ran").exists());
        assert!(!s.root.join("monitor-ran").exists());
        Ok(())
    }

    #[test]
    fn hardlinked_files_are_excluded_from_evidence() -> Result<()> {
        let f = Fixture::new()?;
        let outside = f.tmp.path().join("elsewhere");
        fs::write(&outside, "This file is outside the checkout")?;
        fs::hard_link(&outside, f.store.root.join("alias"))?;
        assert!(snapshot::working(&f.store.root, &f.store.root).is_err());
        assert!(f.store.capture().is_err());
        Ok(())
    }

    #[test]
    fn executable_changes_masked_by_git_are_owner_changes() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        git(&s.root, &["config", "--local", "core.filemode", "false"])?;
        fs::set_permissions(s.root.join("file"), Permissions::from_mode(0o750))?;
        assert!(
            !git(&s.root, &["status", "--porcelain"])?
                .split(|b| *b == b'\n')
                .any(|line| line.ends_with(b" file"))
        );
        let base = s.capture()?;
        assert!(base.dirty.contains("file"));
        assert!(s.apply(&base, &f.candidate()?, &f.op).is_err());
        assert_eq!(fs::read_to_string(s.root.join("file"))?, "base");
        Ok(())
    }

    #[test]
    fn reopening_after_every_file_boundary_is_idempotent_in_both_directions() -> Result<()> {
        for undo in [false, true] {
            for count in 0..=3 {
                let f = Fixture::new()?;
                let s = &f.store;
                let id = f.candidate()?;
                {
                    let lock = s.lease(true)?;
                    let mut intent = s.prepare(&lock, &f.base, &id, &f.op)?;
                    let mut plan = s.plan(&intent)?;
                    if undo {
                        s.execute(&lock, &mut intent)?;
                        intent.phase = Phase::Undoing;
                        plan.reverse();
                    }
                    s.record(&intent)?;
                    for step in plan.iter().take(count) {
                        step.replace(&lock, undo)?;
                    }
                    // Drop the writer without a terminal record.
                }
                let expected = match (undo, count) {
                    (false, 3) => "applied",
                    (false, _) => "aborted",
                    (true, 3) => "undone",
                    (true, _) => "applied",
                };
                assert_eq!(f.reopen()?, expected);
                assert_eq!(f.reopen()?, expected);
                assert_eq!(
                    s.capture()?.id,
                    if expected == "applied" { id } else { f.base.id }
                );
            }
        }
        Ok(())
    }

    #[test]
    fn local_move_undo_recovers_each_boundary_without_replaying_provider_work() -> Result<()> {
        for completed in 0..=2 {
            let f = Fixture::new()?;
            let store = &f.store;
            git(&store.root, &["branch", "-m", "topic"])?;
            let index = fs::read(store.root.join(".git/index"))?;
            fs::rename(store.root.join("file"), store.root.join("moved"))?;
            let intent = Intent {
                operation: f.op.clone(),
                phase: Phase::Undoing,
                local_undo: true,
                design_modes: None,
                checkout: store.checkout()?,
                before: store.archive(Tree::from([("file".into(), (false, b"base".to_vec()))]))?,
                after: store.archive(Tree::from([("moved".into(), (false, b"base".to_vec()))]))?,
                modes: BTreeMap::from([("file".into(), 0o640), ("moved".into(), 0o640)]),
            };
            {
                let lock = store.lease(true)?;
                store.record(&intent)?;
                for step in store.plan(&intent)?.iter().rev().take(completed) {
                    step.replace(&lock, true)?;
                }
                // Crash after the intent, between endpoints or after both writes.
            }
            let status = if completed == 2 { "undone" } else { "applied" };
            assert_eq!(f.reopen()?, status);
            assert_eq!(f.reopen()?, status);
            assert!(store.undo(&f.op).is_err());
            let path = if completed == 2 { "file" } else { "moved" };
            assert_eq!(fs::read(store.root.join(path))?, b"base");
            assert_eq!(fs::metadata(store.root.join(path))?.mode() & 0o777, 0o640);
            assert_ne!(
                store.root.join("file").exists(),
                store.root.join("moved").exists()
            );
            assert_eq!(fs::read(store.root.join(".git/index"))?, index);
            assert_eq!(fs::read(store.root.join("owner"))?, b"unstaged");
        }
        Ok(())
    }

    #[test]
    fn editor_saving_after_preflight_keeps_its_bytes_for_add_edit_and_remove() -> Result<()> {
        for undo in [false, true] {
            let f = Fixture::new()?;
            let s = &f.store;
            let id = f.candidate()?;
            let lock = s.lease(true)?;
            let mut intent = s.prepare(&lock, &f.base, &id, &f.op)?;
            if undo {
                s.execute(&lock, &mut intent)?;
                intent.phase = Phase::Undoing;
            }
            s.record(&intent)?;
            for change in s.plan(&intent)? {
                let (old, new) = if undo {
                    (&change.after, &change.before)
                } else {
                    (&change.before, &change.after)
                };
                let dir = lock.parent(&change.path, true)?.unwrap();
                let stage = dir.at(&change.swap);
                if let Some(new) = new {
                    fs::write(&stage, &new.bytes)?;
                    fs::set_permissions(&stage, Permissions::from_mode(new.mode))?;
                }
                change.check(&lock, undo)?;
                let file = dir.at(change.leaf());
                fs::write(&file, "concurrent edit")?;
                assert!(change.exchange(&dir, old, new).is_err());
                assert_eq!(fs::read_to_string(file)?, "concurrent edit");
                assert_eq!(&image(&stage)?, new);
            }
            drop(lock);
            assert_eq!(f.reopen()?, "conflict");
            for path in ["file", "src/new", "old"] {
                assert_eq!(fs::read_to_string(s.root.join(path))?, "concurrent edit");
            }
        }
        Ok(())
    }

    #[test]
    fn a_writer_racing_the_final_preflight_keeps_its_live_inode() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let lock = s.lease(true)?;
        let intent = s.prepare(&lock, &f.base, &f.candidate()?, &f.op)?;
        let change = s
            .plan(&intent)?
            .into_iter()
            .find(|c| c.path == "file")
            .unwrap();
        let path = s.root.join("file");
        let stage = s.root.join(&change.swap);
        let replacement = change.after.as_ref().unwrap();
        fs::write(&stage, &replacement.bytes)?;
        fs::set_permissions(&stage, Permissions::from_mode(replacement.mode))?;
        change.check(&lock, false)?;
        let mut editor = OpenOptions::new().append(true).open(&path)?;
        assert!(
            change
                .exchange(&lock, &change.before, &change.after)
                .is_err()
        );
        editor.write_all(b" and upcoming owner changes")?;
        drop(editor);
        assert_eq!(fs::read(path)?, b"base and upcoming owner changes");
        assert_eq!(image(&stage)?, change.after);
        Ok(())
    }

    #[test]
    fn recovery_never_overwrites_an_unrecognized_editor_save() -> Result<()> {
        let f = Fixture::new()?;
        let s = &f.store;
        let id = f.candidate()?;
        let lock = s.lease(true)?;
        let intent = s.prepare(&lock, &f.base, &id, &f.op)?;
        s.record(&intent)?;
        let plan = s.plan(&intent)?;
        plan[0].replace(&lock, false)?;
        fs::write(s.root.join("file"), "interleaved save")?;
        drop(lock);
        assert_eq!(f.reopen()?, "conflict");
        assert_eq!(fs::read_to_string(s.root.join("file"))?, "interleaved save");
        assert!(s.root.join("src/new").is_file());
        assert!(s.apply(&f.base, &id, &Uuid::new_v4().to_string()).is_err());
        fs::write(s.root.join("file"), "base")?;
        assert_eq!(f.reopen()?, "aborted");
        assert_eq!(s.capture()?.id, f.base.id);
        Ok(())
    }
}
