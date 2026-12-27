//! Bound reads and snapshot the exact selected files. The provider receives
//! one private, read-only mount for this dispatch, never a live plugin tree.
use super::{Selection, Target};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

const MAX_TREE: usize = 8 * 1024 * 1024;
const MAX_EXECUTABLE: usize = 32 * 1024 * 1024;
pub(super) const MAX_TEXT: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Snapshot(Arc<tempfile::TempDir>);

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.path() == other.path()
    }
}
impl Eq for Snapshot {}

impl Snapshot {
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }

    pub(super) fn prepare(selection: &Selection) -> Result<Self> {
        let temp = tempfile::Builder::new()
            .prefix("mark-extension-")
            .tempdir_in("/tmp")?;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
        let fingerprint = match &selection.target {
            Target::Skill { path, .. } => skill(path, Some(temp.path()))?,
            Target::Mcp { command, .. } => executable(command, Some(temp.path()))?,
        };
        ensure!(
            fingerprint == selection.fingerprint,
            "Extension changed during approval. Select it again."
        );
        Ok(Self(Arc::new(temp)))
    }
}

pub(super) fn canonical(path: &Path) -> Result<()> {
    ensure!(
        !crate::project::sensitive(path),
        "Sensitive files are excluded from extensions"
    );
    ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::RootDir))
            && path
                .to_str()
                .is_some_and(|s| !s.chars().any(char::is_control))
            && path.canonicalize().is_ok_and(|p| p == path),
        "Use an existing canonical path without links or parent traversal"
    );
    Ok(())
}

pub(super) fn bytes(path: &Path, max: usize) -> Result<Vec<u8>> {
    canonical(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= max as u64,
        "Expected a small regular file with no links"
    );
    let mut data = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= max, "Extension file is too large");
    Ok(data)
}

pub(super) fn executable(path: &Path, destination: Option<&Path>) -> Result<blake3::Hash> {
    let data = bytes(path, MAX_EXECUTABLE)?;
    let mode = path.symlink_metadata()?.permissions().mode();
    ensure!(
        mode & 0o111 != 0
            && mode & 0o6022 == 0
            && (data.starts_with(b"#!") || data.starts_with(b"\x7fELF")),
        "Select a standalone executable without elevated or shared write permissions"
    );
    if let Some(dir) = destination {
        copy(&dir.join("server"), &data, true)?;
    }
    Ok(blake3::hash(&data))
}

fn copy(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    fs::write(path, bytes)?;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if executable { 0o500 } else { 0o400 }),
    )?;
    Ok(())
}

pub(super) fn skill(path: &Path, destination: Option<&Path>) -> Result<blake3::Hash> {
    canonical(path)?;
    ensure!(
        path.file_name().is_some_and(|name| name == "SKILL.md") && path.is_file(),
        "Expected a dedicated skill directory with SKILL.md"
    );
    let root = path
        .parent()
        .context("Skill is missing a parent directory")?;
    let mut hash = blake3::Hasher::new();
    let mut files = 0;
    let mut remaining = MAX_TREE;
    let mut directories = vec![PathBuf::new()];
    while let Some(relative) = directories.pop() {
        let directory = root.join(&relative);
        canonical(&directory)?;
        let mut children = Vec::new();
        for entry in fs::read_dir(&directory)? {
            files += 1;
            ensure!(
                files <= 512,
                "Choose a dedicated skill with 512 entries or fewer"
            );
            children.push(entry?);
        }
        children.sort_unstable_by_key(|e| e.file_name());
        for entry in children {
            ensure!(
                !crate::project::sensitive(&entry.path()),
                "Sensitive files are excluded from extensions"
            );
            let name = entry.file_name();
            let name = name.to_str().context("Use UTF-8 filenames in skills")?;
            ensure!(
                !name.starts_with('.')
                    && !name.chars().any(char::is_control)
                    && (relative.as_os_str().is_empty() || name != "SKILL.md"),
                "Nested skills and hidden files are unsupported"
            );
            let ty = entry.file_type()?;
            ensure!(
                ty.is_dir() || ty.is_file(),
                "Links and special files are unsupported"
            );
            let file = relative.join(name);
            let name = file.as_os_str().as_encoded_bytes();
            hash.update(&(name.len() as u64).to_le_bytes());
            hash.update(name);
            hash.update(&[u8::from(ty.is_dir())]);
            if ty.is_dir() {
                if let Some(dir) = destination {
                    fs::create_dir(dir.join(&file))?;
                }
                directories.push(file);
                continue;
            }
            let data = bytes(&entry.path(), remaining)?;
            remaining -= data.len();
            let executable = entry.metadata()?.permissions().mode() & 0o111 != 0;
            hash.update(&[u8::from(executable)]);
            hash.update(&(data.len() as u64).to_le_bytes());
            hash.update(&data);
            if let Some(dir) = destination {
                copy(&dir.join(file), &data, executable)?;
            }
        }
    }
    Ok(hash.finalize())
}
