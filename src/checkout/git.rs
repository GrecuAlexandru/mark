//! Raw Git plumbing only. Status and diffs must not execute a project's clean
//! filters, fsmonitor hook, diff drivers or textconv programs. Compare the
//! literal index and HEAD blobs against pinned local files.
use super::{Cache, Checkout, Dir, FILE_LIMIT, Store, digest, snapshot};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
};

const MAX_LIST: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 32_768;
const DIRTY_BUDGET: usize = 3 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Blob {
    pub executable: bool,
    pub oid: String,
}

pub(crate) type Index = BTreeMap<String, Blob>;

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.allow=never",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

fn read(root: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    let mut child = command(root).args(args).spawn().context("Start Git")?;
    let mut bytes = vec![];
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes);
    if result.is_err() || bytes.len() > limit {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(bytes.len() <= limit, "Git output exceeded the review limit");
    ensure!(status.success(), "Git {} failed in this checkout", args[0]);
    Ok(bytes)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn eligible(name: &str) -> bool {
    snapshot::allowed(name)
        && !name.split('/').any(|p| {
            let lower = p.to_lowercase();
            matches!(
                lower.as_str(),
                ".git-credentials"
                    | ".netrc"
                    | ".gpg"
                    | ".gnupg"
                    | ".pypirc"
                    | ".docker"
                    | ".kube"
                    | ".codex"
                    | ".claude"
                    | ".mark-tools"
                    | "auth.json"
                    | "secrets.json"
                    | "tokens.json"
                    | "credentials"
                    | "secrets"
            ) || [".p12", ".pfx", ".jks", ".kdbx", ".local.toml"]
                .iter()
                .any(|ext| lower.ends_with(ext))
        })
}

fn parse_index(data: &[u8], staged: bool) -> Result<Index> {
    let mut index = Index::new();
    for row in data.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let split = row
            .iter()
            .position(|b| *b == b'\t')
            .context("Bad Git entry")?;
        let meta = std::str::from_utf8(&row[..split])?;
        let (mode, oid) = if staged {
            let meta = meta
                .strip_prefix("H ")
                .and_then(|v| v.strip_suffix(" 0"))
                .context("Resolve unmerged, sparse or assume-unchanged entries first")?;
            meta.split_once(' ').context("Bad Git index")?
        } else {
            let Some(entry) = meta.split_once(" blob ") else {
                continue;
            };
            entry
        };
        ensure!(valid_oid(oid), "Invalid Git object identifier");
        let Ok(path) = std::str::from_utf8(&row[split + 1..]) else {
            continue;
        };
        if !eligible(path) || !matches!(mode, "100644" | "100755") {
            continue;
        }
        let blob = Blob {
            executable: mode == "100755",
            oid: oid.into(),
        };
        ensure!(
            index.insert(path.to_owned(), blob).is_none(),
            "Repeated Git path"
        );
        ensure!(
            index.len() <= MAX_FILES,
            "Too many sources for local review"
        );
    }
    Ok(index)
}

/// Cover staged bytes, flags, modes and names, ignoring cache timestamps.
pub(crate) fn anchor(root: &Path) -> Result<(Checkout, Index)> {
    let meta = Dir::open(root)?.0.metadata()?;
    let location = String::from_utf8(read(
        root,
        &[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "HEAD",
            "--symbolic-full-name",
            "HEAD",
        ],
        32_768,
    )?)?;
    let mut lines = location.lines();
    ensure!(lines.next() == root.to_str(), "The Git checkout moved");
    let dir = PathBuf::from(lines.next().context("Missing Git directory")?);
    let head = lines.next().context("Missing HEAD")?.to_owned();
    let branch = lines.next().context("Missing branch")?.to_owned();
    ensure!(
        lines.next().is_none()
            && (branch.starts_with("refs/heads/") || branch == "HEAD")
            && dir.is_absolute()
            && dir.canonicalize()? == dir,
        "Expected an unambiguous checkout"
    );
    for marker in [
        "index.lock",
        "HEAD.lock",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_LOG",
    ] {
        ensure!(
            !dir.join(marker).try_exists()?,
            "Git operation in progress: {marker}"
        );
    }
    ensure!(valid_oid(&head), "Expected a committed HEAD");
    let raw = read(root, &["ls-files", "--stage", "-v", "-z"], MAX_LIST)?;
    let index = parse_index(&raw, true)?;
    Ok((
        Checkout {
            root: root.into(),
            device: meta.dev(),
            inode: meta.ino(),
            head,
            branch,
            index: digest(&raw),
        },
        index,
    ))
}

pub(super) fn head(checkout: &Checkout) -> Result<Index> {
    ensure!(valid_oid(&checkout.head), "Invalid HEAD");
    let raw = read(
        &checkout.root,
        &["ls-tree", "-rz", &checkout.head],
        MAX_LIST,
    )?;
    parse_index(&raw, false)
}

// Record unavailable paths (including entire ignored folders) as negative
// evidence. An absent entry alone cannot prove a move or creation was safe.
pub(super) fn ignored(root: &Path) -> Result<BTreeSet<String>> {
    let data = read(
        root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
        MAX_LIST,
    )?;
    let mut blocked = BTreeSet::new();
    for path in data.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        blocked.insert(digest(path.strip_suffix(b"/").unwrap_or(path)));
        ensure!(
            blocked.len() <= MAX_FILES,
            "Too many ignored paths for a checkpoint"
        );
    }
    // A replacement of a tracked link or submodule must never look like a new file.
    let index = read(root, &["ls-files", "--stage", "-z"], MAX_LIST)?;
    for line in index.split(|b| *b == 0) {
        if !line.starts_with(b"100")
            && let Some(i) = line.iter().position(|c| *c == b'\t')
        {
            blocked.insert(digest(&line[i + 1..]));
        }
    }
    Ok(blocked)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    pub mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn new(meta: &fs::Metadata) -> Result<Self> {
        ensure!(
            meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0,
            "Expected an ordinary file without links or special permissions"
        );
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mode: meta.mode() & 0o777,
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

fn open(root: &Dir, path: &str) -> Result<Option<(File, Stamp)>> {
    ensure!(eligible(path), "This path is excluded from Git review");
    let Some(parent) = root.parent(path, false)? else {
        return Ok(None);
    };
    let dest = parent.at(path.rsplit('/').next().unwrap());
    match dest.symlink_metadata() {
        Ok(meta) => ensure!(meta.is_file(), "Cannot inspect a linked or special file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dest)?;
    let stamp = Stamp::new(&file.metadata()?)?;
    Ok(Some((file, stamp)))
}

fn bytes(mut file: File, stamp: Stamp) -> Result<Vec<u8>> {
    ensure!(
        stamp.len <= FILE_LIMIT as u64,
        "File exceeds the inline review limit"
    );
    let mut data = Vec::with_capacity(stamp.len as usize);
    (&mut file).take(stamp.len + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == stamp.len && Stamp::new(&file.metadata()?)? == stamp,
        "File changed while reading. Refresh changes."
    );
    Ok(data)
}

pub(super) fn live(root: &Dir, path: &str) -> Result<Option<(Image, Stamp)>> {
    let Some((file, stamp)) = open(root, path)? else {
        return Ok(None);
    };
    let content = bytes(file, stamp)?;
    Ok(Some((
        Image {
            mode: stamp.mode,
            content,
        },
        stamp,
    )))
}

pub(super) fn stamp(root: &Dir, path: &str) -> Result<Option<Stamp>> {
    Ok(open(root, path)?.map(|(_, stamp)| stamp))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Image {
    pub content: Vec<u8>,
    pub mode: u32,
}

impl Blob {
    pub(super) fn image(&self, root: &Path) -> Result<Image> {
        Ok(Image {
            content: blob(root, &self.oid)?,
            mode: if self.executable { 0o755 } else { 0o644 },
        })
    }
}

fn blob(root: &Path, oid: &str) -> Result<Vec<u8>> {
    ensure!(valid_oid(oid), "Invalid Git object identifier");
    read(root, &["cat-file", "blob", oid], FILE_LIMIT)
}

// Use at most one Git subprocess for the cold scan regardless of file count.
// A warm scan needs no blob reader until an object or file stamp changes.
struct Objects {
    child: Child,
    out: BufReader<ChildStdout>,
}

impl Objects {
    fn new(root: &Path) -> Result<Self> {
        let mut child = command(root)
            .args(["cat-file", "--batch-command"])
            .stdin(Stdio::piped())
            .spawn()?;
        let out = BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, out })
    }

    fn header(&mut self, command: &str, oid: &str) -> Result<usize> {
        ensure!(valid_oid(oid), "Invalid Git object identifier");
        writeln!(self.child.stdin.as_mut().unwrap(), "{command} {oid}")?;
        let mut header = String::new();
        self.out.read_line(&mut header)?;
        let prefix = format!("{oid} blob ");
        Ok(header
            .trim_end()
            .strip_prefix(&prefix)
            .context("No local Git blob")?
            .parse()?)
    }

    fn matches(&mut self, oid: &str, data: &[u8]) -> Result<bool> {
        let size = self.header("info", oid)?;
        if size != data.len() {
            return Ok(false);
        }
        ensure!(self.header("contents", oid)? == size, "Git object changed");
        let mut bytes = vec![0; size + 1];
        self.out.read_exact(&mut bytes)?;
        ensure!(bytes.pop() == Some(b'\n'), "Invalid Git record");
        Ok(bytes == data)
    }
}

impl Drop for Objects {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Debug)]
pub(super) struct Cached {
    stamp: Stamp,
    index: Option<Blob>,
    digest: String,
    matches: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Source {
    Blob(String),
    Text(String),
    Omitted,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Entry {
    pub digest: String,
    pub mode: u32,
    pub source: Source,
    #[serde(skip)]
    pub stamp: Option<Stamp>,
}

impl Entry {
    pub(super) fn image(&self, root: &Path) -> Result<Image> {
        let content = match &self.source {
            Source::Blob(oid) => blob(root, oid)?,
            Source::Text(text) => text.as_bytes().to_vec(),
            Source::Omitted => {
                bail!("Checkpoint contains only a hash for this binary or large file")
            }
        };
        ensure!(digest(&content) == self.digest, "Checkpoint source changed");
        Ok(Image {
            mode: self.mode,
            content,
        })
    }

    pub(super) fn matches(&self, index: &Blob) -> bool {
        matches!(&self.source, Source::Blob(id) if *id == index.oid)
            && (self.mode & 0o111 != 0) == index.executable
    }
}

pub(super) fn scan(
    store: &Store,
    index: &Index,
    cache: &mut Cache,
    capture: bool,
    excluded: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, Entry>> {
    let root = Dir::open(&store.root)?;
    let mut names: BTreeSet<&str> = index.keys().map(String::as_str).collect();
    let extras = read(
        &store.root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        MAX_LIST,
    )?;
    for name in extras.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let Ok(path) = std::str::from_utf8(name) else {
            continue;
        };
        if let Some(nested) = path.strip_suffix('/') {
            excluded.insert(digest(nested.as_bytes()));
        } else if eligible(path) {
            names.insert(path);
        }
        ensure!(
            names.len() <= MAX_FILES,
            "Too many sources for local review"
        );
    }
    let mut entries = BTreeMap::new();
    let mut objects = None;
    let mut budget = DIRTY_BUDGET;
    let mut remaining = snapshot::LIMIT;
    let mut next = BTreeMap::new();
    for name in names {
        let (file, stamp) = match open(&root, name) {
            Ok(Some(source)) => source,
            Ok(None) => continue,
            Err(_) => {
                excluded.insert(digest(name.as_bytes()));
                continue;
            }
        };
        if stamp.len > FILE_LIMIT as u64 {
            excluded.insert(digest(name.as_bytes()));
            continue;
        }
        remaining = remaining
            .checked_sub(stamp.len as usize)
            .context("Checkout exceeds the bounded Git review limit")?;
        let indexed = index.get(name);
        let mut content = None;
        let found = cache
            .files
            .get(name)
            .filter(|c| c.stamp == stamp && c.index.as_ref() == indexed);
        let cached = if let Some(old) = found {
            if capture && !old.matches && stamp.len <= budget as u64 {
                content = Some(bytes(file, stamp)?);
            }
            old.clone()
        } else {
            let data = bytes(file, stamp)?;
            let matches = if let Some(blob) = indexed {
                if objects.is_none() {
                    objects = Some(Objects::new(&store.root)?);
                }
                objects.as_mut().unwrap().matches(&blob.oid, &data)?
            } else {
                false
            };
            let value = Cached {
                stamp,
                index: indexed.cloned(),
                digest: digest(&data),
                matches,
            };
            content = Some(data);
            value
        };
        let source = if let Some(blob) = indexed.filter(|_| cached.matches) {
            Source::Blob(blob.oid.clone())
        } else if capture
            && let Some(data) = content
            && data.len() <= budget
            && !data.contains(&0)
            && let Ok(text) = String::from_utf8(data)
        {
            budget -= text.len();
            Source::Text(text)
        } else {
            Source::Omitted
        };
        entries.insert(
            name.into(),
            Entry {
                mode: stamp.mode,
                digest: cached.digest.clone(),
                source,
                stamp: Some(stamp),
            },
        );
        next.insert(name.into(), cached);
    }
    cache.files = next;
    Ok(entries)
}

pub(super) fn untracked(root: &Path, path: &str) -> Result<bool> {
    let raw = read(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            path,
        ],
        MAX_LIST,
    )?;
    Ok(raw.split(|b| *b == 0).any(|p| p == path.as_bytes()))
}
