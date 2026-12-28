//! Source-only, content-identified snapshots. Never write into a project.
use crate::project::git;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::{DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
};

pub(crate) const LIMIT: usize = 64 * 1024 * 1024;
pub(crate) type Tree = BTreeMap<String, (bool, Vec<u8>)>;

pub(crate) fn allowed(path: &str) -> bool {
    if path.is_empty()
        || crate::project::sensitive(Path::new(path))
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return false;
    }
    Path::new(path).components().all(|part| {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy().to_lowercase();
        !matches!(
            name.as_str(),
            ".git"
                | ".github"
                | ".npmrc"
                | ".pnpm-store"
                | ".yarnrc"
                | ".next"
                | "node_modules"
                | "target"
                | "dist"
                | "out"
                | "briefs"
                | "coverage"
                | "playwright-report"
                | "test-results"
                | ".idea"
                | ".vscode"
                | ".ssh"
                | ".aws"
                | "id_rsa"
                | "id_ed25519"
                | "credentials.json"
                | "mark.local.toml"
                | "mark-ade.md"
        ) && !name.starts_with(".env")
            && !name.starts_with(".mark-swap-")
            && !name.ends_with(".pem")
            && !name.ends_with(".key")
            && !name.ends_with(".log")
    }) && !path.starts_with("public/r/")
}

// Keep each directory pinned while looking up its child. On Linux the procfs
// handle makes std's path operations relative to that specific open directory.
pub(crate) struct Dir(pub(crate) File);
impl Dir {
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(path)
            .map(Self)
    }
    pub(crate) fn at(&self, leaf: &str) -> PathBuf {
        debug_assert!(!leaf.contains('/') && !matches!(leaf, "" | "." | ".."));
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd())).join(leaf)
    }
    pub(crate) fn parent(&self, path: &str, create: bool) -> Result<Option<Self>> {
        ensure!(allowed(path), "Refusing path: {path:?}");
        let mut dir = Self(self.0.try_clone()?);
        let Some((parent, _)) = path.rsplit_once('/') else {
            return Ok(Some(dir));
        };
        for component in parent.split('/') {
            let child = dir.at(component);
            dir = match Self::open(&child) {
                Ok(dir) => dir,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !create {
                        return Ok(None);
                    }
                    DirBuilder::new().mode(0o700).create(&child)?;
                    dir.0.sync_all()?;
                    Self::open(&child)?
                }
                Err(e) => return Err(e).context(format!("Invalid parent for {path}")),
            };
        }
        Ok(Some(dir))
    }
}

pub(crate) fn working(root: &Path, worktree: &Path) -> Result<Tree> {
    use std::os::unix::fs::PermissionsExt;
    let mut tree = Tree::new();
    let mut total = 0;
    let dir = Dir::open(worktree)?;
    for name in git(
        root,
        &[
            "--work-tree",
            worktree.to_str().context("Non-UTF8 workspace")?,
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?
    .split(|&b| b == 0)
    {
        let name = std::str::from_utf8(name)?;
        if let Some(directory) = name.strip_suffix('/') {
            ensure!(!allowed(directory), "Refusing nested repository: {name}");
        }
        if !allowed(name) {
            continue;
        }
        let Some(parent) = dir.parent(name, false)? else {
            continue;
        };
        let path = parent.at(name.rsplit('/').next().unwrap());
        match path.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_file(),
                "Refusing link, submodule or special file: {name}"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).context(format!("Cannot open regular source file: {name}")),
        };
        let m = file.metadata()?;
        ensure!(
            m.is_file() && m.nlink() == 1,
            "Refusing link, submodule or special file: {name}"
        );
        ensure!(
            m.len() <= LIMIT as u64 - total,
            "Source exceeds preview limit of 64 MiB"
        );
        total += m.len();
        let mut bytes = Vec::with_capacity(m.len() as usize);
        (&file).take(m.len() + 1).read_to_end(&mut bytes)?;
        // A save can replace the inode or modify same-size contents in place
        // while a report is being verified. Recheck the directory entry too.
        let after = path.symlink_metadata()?;
        ensure!(
            bytes.len() as u64 == m.len()
                && after.nlink() == 1
                && (
                    m.dev(),
                    m.ino(),
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec()
                ) == (
                    after.dev(),
                    after.ino(),
                    after.len(),
                    after.mtime(),
                    after.mtime_nsec(),
                    after.ctime(),
                    after.ctime_nsec()
                ),
            "Source changed while reading"
        );
        ensure!(
            tree.insert(name.into(), (m.permissions().mode() & 0o111 != 0, bytes))
                .is_none(),
            "Unmerged source: {name}"
        );
    }
    Ok(tree)
}
pub(crate) fn committed(root: &Path, revision: &str) -> Result<Tree> {
    ensure!(
        matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a pinned commit"
    );
    let list = git(root, &["ls-tree", "-rz", revision])?;
    let mut objects = git::Objects::new(root)?;
    let mut tree = Tree::new();
    let mut remaining = LIMIT;
    for row in list.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let (meta, path) = std::str::from_utf8(row)?
            .split_once('\t')
            .context("Bad tree record")?;
        if !allowed(path) {
            continue;
        }
        let (mode, oid) = meta
            .split_once(" blob ")
            .context("Only regular file entries are supported")?;
        ensure!(matches!(mode, "100644" | "100755"), "Refusing link: {path}");
        let data = objects.contents(oid, remaining)?;
        remaining -= data.len();
        tree.insert(path.to_owned(), (mode == "100755", data));
    }
    objects.finish()?;
    Ok(tree)
}
pub fn hash<'a>(files: impl Iterator<Item = (&'a str, bool, &'a [u8])>) -> String {
    let mut h = blake3::Hasher::new();
    for (name, executable, bytes) in files {
        h.update(name.as_bytes());
        h.update(&[0, executable as u8]);
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finalize().to_hex().to_string()
}
pub(crate) fn digest(files: &Tree) -> String {
    hash(
        files
            .iter()
            .map(|(k, (mode, v))| (k.as_str(), *mode, v.as_slice())),
    )
}
pub(crate) fn stable(root: &Path, worktree: &Path) -> Result<Tree> {
    let first = working(root, worktree)?;
    ensure!(
        first == working(root, worktree)?,
        "Files changed while capturing. Retry the comparison."
    );
    Ok(first)
}
pub(crate) fn write(files: Tree, target: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(target)?;
    let root = Dir::open(target)?;
    for (path, (exec, data)) in files {
        let parent = root.parent(&path, true)?.unwrap();
        let dest = parent.at(path.rsplit('/').next().unwrap());
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if exec { 0o700 } else { 0o600 })
            .open(dest)?
            .write_all(&data)?;
    }
    Ok(())
}
pub fn capture(root: &Path, revision: Option<&str>, target: &Path) -> Result<String> {
    let files = if let Some(rev) = revision {
        committed(root, rev)?
    } else {
        stable(root, root)?
    };
    let id = digest(&files);
    write(files, target)?;
    Ok(id)
}
