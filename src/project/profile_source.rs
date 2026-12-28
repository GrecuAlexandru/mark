//! A loaded allowlist belongs to the exact profile the user opened. Keep the
//! fingerprint in memory and recheck only when extensions need that authority.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, Metadata},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub(crate) struct ProfileSource(Arc<Snapshot>);

#[derive(Debug)]
struct Snapshot {
    selected: PathBuf,
    canonical: PathBuf,
    len: u64,
    digest: blake3::Hash,
}

fn open(path: &Path) -> Result<(File, Metadata)> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Expected a regular project profile");
    Ok((file, meta))
}

impl ProfileSource {
    pub(super) fn load(path: &Path) -> Result<(Self, String)> {
        // Preserve explicitly selected aliases, including relative paths, but
        // bind them to their original target. Hash the bytes parsed as TOML.
        let selected = std::path::absolute(path)?;
        let canonical = selected.canonicalize()?;
        let (mut file, _) = open(&canonical)?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let snapshot = Snapshot {
            selected,
            canonical,
            len: text.len() as u64,
            digest: blake3::hash(text.as_bytes()),
        };
        Ok((Self(Arc::new(snapshot)), text))
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.0.check().context(
            "The trusted profile changed or is unavailable. Restart Mark and reopen this profile before using extensions.",
        )
    }
}

impl Snapshot {
    fn check(&self) -> Result<()> {
        ensure!(
            self.selected.canonicalize()? == self.canonical,
            "Profile redirected"
        );
        let (file, meta) = open(&self.canonical)?;
        ensure!(meta.len() == self.len, "Profile size changed");
        let mut hash = blake3::Hasher::new();
        hash.update_reader((&file).take(self.len.saturating_add(1)))?;
        ensure!(hash.finalize() == self.digest, "Profile contents changed");
        // Catch replacements or concurrent writes while hashing the open file.
        let current = self.selected.canonicalize()?;
        let after = current.symlink_metadata()?;
        let stamp = |m: &Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
        ensure!(
            current == self.canonical && stamp(&after) == stamp(&meta),
            "Profile changed while checking permissions"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{project::Project, tests::init};
    use std::{fs, os::unix::fs::symlink};
    use tempfile::tempdir;

    #[test]
    fn profile_edits_revoke_extension_authority_only() -> Result<()> {
        let repo = tempdir()?;
        init(repo.path())?;
        let dir = tempdir()?;
        let path = dir.path().join("trusted.toml");
        let text = format!(
            "name='Test'\nroot={:?}\n[extensions]\nskills=['/one/SKILL.md']\n",
            repo.path()
        );
        fs::write(&path, &text)?;
        let mut project = Project::load(&path)?;
        let source = project.profile_source().unwrap();
        source.verify()?;
        fs::write(&path, text.replace("/one/", "/two/"))?;
        let error = source.verify().unwrap_err().to_string();
        assert!(error.contains("reopen") && !error.contains("SKILL.md"));
        assert!(project.clone().profile_source().unwrap().verify().is_err());
        project.verify_checkout()?;
        project.push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))?;
        let fresh = Project::load(&path)?.profile_source().unwrap();
        fresh.verify()?;
        fs::remove_file(&path)?;
        assert!(fresh.verify().is_err());
        project.verify_checkout()?;
        assert!(Project::folder(repo.path())?.profile_source().is_none());
        assert!(Project::demo().profile_source().is_none());
        Ok(())
    }

    #[test]
    fn original_profile_alias_is_supported_but_redirection_is_rejected() -> Result<()> {
        let dir = tempdir()?;
        let selected = dir.path().join("selected.toml");
        let original = dir.path().join("original.toml");
        let other = dir.path().join("other.toml");
        fs::write(&original, "[extensions]\n")?;
        fs::copy(&original, &other)?;
        let (direct, _) = ProfileSource::load(&original)?;
        symlink(&original, &selected)?;
        let (alias, _) = ProfileSource::load(&selected)?;
        alias.verify()?;
        fs::remove_file(&selected)?;
        symlink(&other, &selected)?;
        assert!(alias.verify().is_err());
        direct.verify()?;
        fs::remove_file(&original)?;
        symlink(&other, &original)?;
        assert!(direct.verify().is_err());
        Ok(())
    }
}
