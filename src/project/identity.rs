//! A path is a recent-project shortcut. A particular checkout owns the state.
//! Keep the first checkout's existing path key and never move its journals.
use super::Project;
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs::File,
    io::{ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::NamedTempFile;

const CHANGED: &str = "The checkout changed. Restart Mark before continuing.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Checkout {
    fingerprint: blake3::Hash,
    // Mount device numbers can change across boots. Compare them only while open.
    devices: [u64; 4],
}

fn regular(path: &Path) -> Result<Option<File>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("Open {}", path.display()))?,
    };
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    Ok(Some(file))
}

// A linked worktree's .git file points to its private directory, whose
// commondir points to the shared repository. Resolve both without spawning
// a Git process on every dispatch. Each path is relative to its own file.
fn pointer(path: &Path, prefix: &[u8]) -> Result<Option<PathBuf>> {
    let Some(file) = regular(path)? else {
        return Ok(None);
    };
    let mut bytes = vec![];
    file.take(4097).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4096, "Git directory path is too long");
    let target = bytes
        .strip_prefix(prefix)
        .context("Invalid Git directory")?;
    let target = target.strip_suffix(b"\n").unwrap_or(target);
    let target = target.strip_suffix(b"\r").unwrap_or(target);
    ensure!(!target.is_empty(), "Missing Git directory");
    let base = path.parent().context("Missing Git directory parent")?;
    Ok(Some(base.join(OsStr::from_bytes(target)).canonicalize()?))
}

impl Checkout {
    pub(crate) fn read(root: &Path) -> Result<Self> {
        Self::inspect(root, None)
    }

    fn inspect(root: &Path, state: Option<&Path>) -> Result<Self> {
        ensure!(root.is_absolute() && root.canonicalize()? == root, CHANGED);
        let dot = root.join(".git");
        let git = if dot.symlink_metadata()?.is_dir() {
            dot
        } else {
            pointer(&dot, b"gitdir: ")?.context(CHANGED)?
        };
        let common = pointer(&git.join("commondir"), b"")?;
        // Also detect a repository re-created inside an existing .git folder.
        // Normal garbage collection only replaces contents of the object store.
        let objects = common
            .as_ref()
            .unwrap_or(&git)
            .join("objects")
            .canonicalize()?;
        let mut hash = blake3::Hasher::new_derive_key("Mark checkout identity v1");
        hash.update(Project::root_id(root).as_bytes());
        let mut devices = [0; 4];
        for (i, path) in [
            Some(root),
            Some(git.as_path()),
            common.as_deref(),
            Some(objects.as_path()),
        ]
        .into_iter()
        .flatten()
        .enumerate()
        {
            ensure!(
                state.is_none_or(|dir| !dir.starts_with(path)),
                "Keep Mark state outside the project and its Git directories"
            );
            let meta = path.symlink_metadata()?;
            ensure!(meta.is_dir(), CHANGED);
            devices[i] = meta.dev();
            hash.update(&meta.ino().to_le_bytes());
            // Directory write times, HEAD and the index change during everyday
            // work. Birth time, where available, also distinguishes reused inodes.
            let born = meta
                .created()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_nanos());
            hash.update(&born.to_le_bytes());
        }
        Ok(Self {
            fingerprint: hash.finalize(),
            devices,
        })
    }

    pub(crate) fn token(&self) -> String {
        self.fingerprint.to_hex().to_string()
    }

    pub(crate) fn verify(&self, root: &Path) -> Result<()> {
        ensure!(self == &Self::read(root).context(CHANGED)?, CHANGED);
        Ok(())
    }

    fn state_id(&self, path_id: String, first: blake3::Hash) -> String {
        if self.fingerprint == first {
            path_id
        } else {
            self.token()
        }
    }
}

fn marker(path: &Path) -> Result<Option<blake3::Hash>> {
    let Some(mut file) = regular(path)? else {
        return Ok(None);
    };
    let mut bytes = [0u8; 64];
    ensure!(file.metadata()?.len() == 64, "Invalid checkout identity");
    file.read_exact(&mut bytes)?;
    Ok(Some(
        blake3::Hash::from_hex(bytes).context("Invalid checkout identity")?,
    ))
}

impl Project {
    pub(crate) fn checkout(&self) -> Option<Checkout> {
        self.checkout
    }

    pub(crate) fn verify_checkout(&self) -> Result<()> {
        if let Some(checkout) = self.checkout {
            checkout.verify(&self.profile.as_ref().context(CHANGED)?.root)?;
        }
        Ok(())
    }

    /// Only bind a selected desktop project. Listing projects, smoke tests and
    /// discovery must never claim the original namespace or create any files.
    pub(crate) fn bind_checkout(&mut self, state: &Path) -> Result<()> {
        let Some(checkout) = self.checkout else {
            return Ok(());
        };
        let root = &self.profile.as_ref().context(CHANGED)?.root;
        let state = state.canonicalize()?;
        ensure!(
            checkout == Checkout::inspect(root, Some(&state)).context(CHANGED)?,
            CHANGED
        );
        let key = Self::root_id(root);
        let path = state.join(format!("{key}.checkout"));
        let first = if let Some(first) = marker(&path)? {
            first
        } else {
            // Publish the complete marker once, even with concurrent windows.
            let mut file = NamedTempFile::new_in(&state)?;
            file.write_all(checkout.token().as_bytes())?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(&path) {
                Ok(_) => File::open(&state)?.sync_all()?,
                Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            marker(&path)?.context("Checkout identity was removed")?
        };
        let id = checkout.state_id(key, first);
        ensure!(self.state_id.as_ref().is_none_or(|old| *old == id), CHANGED);
        self.state_id = Some(id);
        Ok(())
    }

    /// Resolve an inactive sidebar's key without binding or creating a project.
    pub(crate) fn saved_id(state: &Path, root: &Path) -> Result<String> {
        let key = Self::root_id(root);
        match marker(&state.join(format!("{key}.checkout")))? {
            Some(first) => Ok(Checkout::read(root)?.state_id(key, first)),
            None => Ok(key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{project::git_text, tests::init};
    use std::{fs, os::unix::fs::symlink};
    use tempfile::tempdir;

    #[test]
    fn lifetime_follows_checkout_across_switches_and_replacements() -> Result<()> {
        let parent = tempdir()?;
        let state = tempdir()?;
        let state = state.path();
        let root = parent.path().canonicalize()?.join("repo");
        let old = parent.path().join("old");
        fs::create_dir(&root)?;
        init(&root)?;
        let legacy = Project::root_id(&root);
        let mut first = Project::folder(&root)?;
        assert_eq!(Project::saved_id(state, &root)?, legacy);
        assert_eq!(state.read_dir()?.count(), 0);
        first.bind_checkout(state)?;
        assert_eq!(first.id(), legacy);
        git_text(&root, &["branch", "-m", "renamed"])?;
        fs::write(root.join("model.ts"), "edited")?;
        git_text(&root, &["add", "model.ts"])?;
        first.verify_checkout()?;
        assert_eq!(Project::saved_id(state, &root)?, legacy);
        let mut reopened = Project::folder(&root)?;
        reopened.bind_checkout(state)?;
        assert_eq!(reopened.id(), legacy);

        fs::rename(&root, &old)?;
        assert!(first.verify_checkout().is_err());
        symlink(&old, &root)?;
        assert!(Project::saved_id(state, &root).is_err());
        fs::remove_file(&root)?;
        fs::create_dir(&root)?;
        init(&root)?;
        assert!(first.bind_checkout(state).is_err());
        assert!(reopened.checkout().unwrap().verify(&root).is_err());
        assert_eq!(first.id(), legacy);
        let mut second = Project::folder(&root)?;
        let replacement = Project::saved_id(state, &root)?;
        assert_ne!(replacement, legacy);
        second.bind_checkout(state)?;
        assert_eq!(second.id(), replacement);
        let mut reopened = Project::folder(&root)?;
        reopened.bind_checkout(state)?;
        assert_eq!(reopened.id(), replacement);

        fs::rename(&root, parent.path().join("second"))?;
        fs::rename(&old, &root)?;
        first.verify_checkout()?;
        assert!(second.verify_checkout().is_err());
        assert_eq!(Project::saved_id(state, &root)?, legacy);
        assert_eq!(state.read_dir()?.count(), 1);
        Ok(())
    }

    #[test]
    fn linked_git_directories_are_part_of_the_identity() -> Result<()> {
        let parent = tempdir()?;
        let base = parent.path().canonicalize()?;
        let root = base.join("repo");
        fs::create_dir(&root)?;
        fs::create_dir(base.join("private"))?;
        fs::create_dir_all(base.join("common/objects"))?;
        fs::write(root.join(".git"), "gitdir: ../private\n")?;
        fs::write(base.join("private/commondir"), "../common\n")?;
        let checkout = Checkout::read(&root)?;
        checkout.verify(&root)?;
        fs::rename(base.join("common"), base.join("old"))?;
        fs::create_dir_all(base.join("common/objects"))?;
        assert!(checkout.verify(&root).is_err());
        let next = Checkout::read(&root)?;
        fs::rename(base.join("private"), base.join("prior"))?;
        fs::create_dir(base.join("private"))?;
        fs::write(base.join("private/commondir"), "../common\n")?;
        assert!(next.verify(&root).is_err());
        let final_checkout = Checkout::read(&root)?;
        fs::rename(base.join("common/objects"), base.join("old_objects"))?;
        fs::create_dir(base.join("common/objects"))?;
        assert!(final_checkout.verify(&root).is_err());
        Ok(())
    }

    #[test]
    fn concurrent_binds_publish_one_private_marker_and_reject_corruption() -> Result<()> {
        use std::{os::unix::fs::PermissionsExt, sync::Barrier};
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        init(&root)?;
        let mut project = Project::folder(&root)?;
        assert!(project.bind_checkout(&root).is_err());
        assert!(project.bind_checkout(&root.join(".git")).is_err());
        let state = tempdir()?;
        let state = state.path();
        let start = Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut copy = project.clone();
                    start.wait();
                    copy.bind_checkout(state).unwrap();
                    assert_eq!(copy.id(), project.id());
                });
            }
        });
        let path = state.join(format!("{}.checkout", project.id()));
        assert_eq!(state.read_dir()?.count(), 1);
        assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
        assert_eq!(
            fs::read_to_string(&path)?,
            project.checkout().unwrap().token()
        );
        fs::write(&path, "broken")?;
        assert!(project.bind_checkout(state).is_err());
        assert!(Project::saved_id(state, &root).is_err());
        let target = state.join("target");
        fs::rename(&path, &target)?;
        symlink(&target, &path)?;
        assert!(project.bind_checkout(state).is_err());
        assert_eq!(fs::read_to_string(target)?, "broken");
        Ok(())
    }
}
