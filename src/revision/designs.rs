//! A second design is an overlay of full source files on an immutable A.
//! Only the owner's decision can promote those specific files to the checkout.
use super::*;

fn source(path: &str) -> bool {
    if !snapshot::allowed(path)
        || path.split('/').any(|p| {
            p.starts_with('.') || matches!(p, "scripts" | "tools" | "tests" | "__tests__" | "e2e")
        })
    {
        return false;
    }
    let Some((stem, ext)) = path.rsplit('/').next().unwrap().rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "tsx"
            | "jsx"
            | "ts"
            | "js"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "vue"
            | "svelte"
            | "astro"
            | "html"
    ) && !stem
        .split('.')
        .any(|part| matches!(part, "config" | "test" | "spec"))
        && !stem.ends_with(".d")
}

fn content(path: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        source(path) && !bytes.contains(&0) && !std::str::from_utf8(bytes)?.trim().is_empty(),
        "Expected a complete UTF-8 design source file: {path}"
    );
    Ok(())
}

pub(super) fn validate(path: &str, before: &Tree, after: &Tree) -> Result<()> {
    let (a_mode, a) = before.get(path).context("Design cannot add files")?;
    let (b_mode, b) = after.get(path).context("Design cannot delete files")?;
    ensure!(a_mode == b_mode, "Design cannot change executable bits");
    content(path, a)?;
    content(path, b)
}

// The digest pins modes at capture time without copying every path into
// every saved task. Only the files in the chosen diff will need a receipt.
pub(super) fn modes(root: &Dir, tree: &Tree) -> Result<(String, BTreeMap<String, u32>)> {
    let mut modes = BTreeMap::new();
    for path in tree.keys().filter(|p| source(p)) {
        let parent = root
            .parent(path, false)?
            .context("Missing design source directory")?;
        let meta = parent
            .at(path.rsplit('/').next().unwrap())
            .symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "Invalid source file: {path}"
        );
        modes.insert(path.clone(), meta.mode() & 0o7777);
    }
    Ok((digest(&serde_json::to_vec(&modes)?), modes))
}

fn proposal_files(proposal: &Path, base: &Tree) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![(String::new(), Dir::open(proposal)?)];
    let mut remaining = LIMIT;
    while let Some((prefix, directory)) = pending.pop() {
        for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.0.as_raw_fd()))? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("Non-UTF8 proposal path")?;
            let path = format!("{prefix}{name}");
            let node = directory.at(name);
            let meta = node.symlink_metadata()?;
            if meta.is_dir() {
                let sub = format!("{path}/");
                ensure!(
                    !name.starts_with('.')
                        && base
                            .range(sub.clone()..)
                            .next()
                            .is_some_and(|(key, _)| key.starts_with(&sub)),
                    "Unknown proposal directory: {path}"
                );
                pending.push((sub, Dir::open(&node)?));
                continue;
            }
            ensure!(
                source(&path) && base.contains_key(&path),
                "A design proposal may only replace existing UI source files: {path}"
            );
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && meta.mode() & 0o7111 == 0
                    && meta.len() <= remaining as u64,
                "Invalid proposal file: {path}"
            );
            let bytes = read_file(&node, remaining)?;
            let end = node.symlink_metadata()?;
            ensure!(
                end.is_file()
                    && end.nlink() == 1
                    && bytes.len() as u64 == end.len()
                    && (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
                        == (end.dev(), end.ino(), end.ctime(), end.ctime_nsec()),
                "Proposal changed while reading: {path}"
            );
            content(&path, &bytes)?;
            remaining -= bytes.len();
            ensure!(
                files.insert(path, bytes).is_none(),
                "Duplicate proposal path"
            );
        }
    }
    Ok(files)
}

impl Store {
    fn receipt_path(
        &self,
        checkout: &Checkout,
        a: &str,
        b: &str,
        fingerprint: &str,
    ) -> Result<PathBuf> {
        let key = digest(&serde_json::to_vec(&(checkout, a, b, fingerprint))?);
        Ok(self.storage.join("designs").join(key))
    }

    pub(super) fn design_receipt(
        &self,
        checkout: &Checkout,
        a: &str,
        b: &str,
        fingerprint: &str,
    ) -> Result<BTreeMap<String, u32>> {
        let path = self.receipt_path(checkout, a, b, fingerprint)?;
        Ok(serde_json::from_slice(
            &read_file(&path, LIMIT).context("Missing verified design comparison")?,
        )?)
    }

    pub(crate) fn design_variant(&self, base: &Base, proposal: &Path) -> Result<Option<String>> {
        let proposal = std::path::absolute(proposal)?;
        ensure!(
            proposal.canonicalize()? == proposal && !proposal.starts_with(&self.root),
            "Use a separate proposal directory without links"
        );
        let mut files = self.load(&base.id)?;
        let replacements = proposal_files(&proposal, &files)?;
        let root = self.lease(false)?;
        self.ensure_checkout(&root, &base.checkout)?;
        let (fingerprint, mut modes) = modes(&root, &files)?;
        ensure!(
            base.design_modes.as_ref() == Some(&fingerprint)
                && snapshot::working(&self.root, &self.root)? == files,
            "The original design changed. Capture a fresh comparison."
        );
        self.ensure_checkout(&root, &base.checkout)?;
        let mut changed = BTreeMap::new();
        for (path, replacement) in replacements {
            let (_, original) = files.get_mut(&path).context("Missing original source")?;
            if original == &replacement {
                continue;
            }
            content(&path, original)?;
            let mode = modes.remove(&path).context("Unknown source permissions")?;
            ensure!(mode <= 0o777, "Cannot replace special permissions");
            changed.insert(path, mode);
            *original = replacement;
        }
        if changed.is_empty() {
            return Ok(None);
        }
        ensure!(
            files.values().map(|(_, b)| b.len()).sum::<usize>() <= LIMIT,
            "Design exceeds the preview size limit"
        );
        let candidate = self.archive(files)?;
        self.ensure_checkout(&root, &base.checkout)?;
        ensure!(
            snapshot::digest(&snapshot::working(&self.root, &self.root)?) == base.id,
            "The original design changed during capture"
        );
        let receipt = self.receipt_path(&base.checkout, &base.id, &candidate, &fingerprint)?;
        publish(&receipt, &serde_json::to_vec(&changed)?, true)?;
        Ok(Some(candidate))
    }

    fn design_intent(&self, base: &Base, candidate: &str, operation: &str) -> Result<Intent> {
        let fingerprint = base
            .design_modes
            .as_deref()
            .context("Missing source permissions")?;
        Ok(Intent {
            operation: operation.into(),
            phase: Phase::Applying,
            local_undo: false,
            design_modes: Some(fingerprint.into()),
            checkout: base.checkout.clone(),
            before: base.id.clone(),
            after: candidate.into(),
            modes: self.design_receipt(&base.checkout, &base.id, candidate, fingerprint)?,
        })
    }

    pub(crate) fn keep_design(
        &self,
        base: &Base,
        candidate: &str,
        keep_b: bool,
        operation: &str,
    ) -> Result<()> {
        let root = self.lease(keep_b)?;
        self.idle()?;
        self.ensure_checkout(&root, &base.checkout)?;
        let mut intent = self.design_intent(base, candidate, operation)?;
        if !keep_b {
            for change in self.plan(&intent)? {
                change.check(&root, false)?;
            }
            return self.ensure_checkout(&root, &base.checkout);
        }
        if self.recorded(operation)? {
            let prior: Intent =
                serde_json::from_slice(&read_file(&self.intent_path(operation)?, LIMIT)?)?;
            ensure!(
                matches!(prior.phase, Phase::Applied | Phase::Aborted)
                    && prior.operation == intent.operation
                    && !prior.local_undo
                    && prior.design_modes == intent.design_modes
                    && prior.before == intent.before
                    && prior.after == intent.after
                    && prior.checkout == intent.checkout
                    && prior.modes == intent.modes,
                "Design decision already recorded"
            );
            if prior.phase == Phase::Applied {
                for change in self.plan(&prior)? {
                    change.check(&root, true)?;
                }
                return self.ensure_checkout(&root, &base.checkout);
            }
            // Recovery restored A. Only this fresh explicit choice can
            // try the comparison again, with all preconditions rechecked.
        }
        self.execute(&root, &mut intent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Review {
        tmp: tempfile::TempDir,
        store: Store,
        base: Base,
        proposal: PathBuf,
        op: String,
    }

    impl Review {
        fn new() -> Result<Self> {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().join("checkout");
            let proposal = tmp.path().join("proposal");
            fs::create_dir_all(root.join("ui"))?;
            fs::create_dir_all(proposal.join("ui"))?;
            git(&root, &["init", "--quiet", "--initial-branch=feature"])?;
            fs::write(root.join("ui/button.tsx"), "committed")?;
            fs::write(root.join("ui/modal.tsx"), "modal")?;
            fs::write(root.join("vite.config.ts"), "config")?;
            fs::write(root.join("package.json"), "{}")?;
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
            fs::write(root.join("ui/button.tsx"), "staged")?;
            git(&root, &["add", "ui/button.tsx"])?;
            fs::write(root.join("ui/button.tsx"), "dirty A")?;
            fs::set_permissions(root.join("ui/button.tsx"), Permissions::from_mode(0o640))?;
            fs::write(root.join("ui/button.css"), "new A")?;
            let store = Store::new(&tmp.path().join("state"), &root)?;
            let base = store.capture_design()?;
            Ok(Self {
                tmp,
                store,
                base,
                proposal,
                op: Uuid::new_v4().to_string(),
            })
        }
        fn variant(&self) -> Result<Option<String>> {
            self.store.design_variant(&self.base, &self.proposal)
        }
        fn pair(&self) -> Result<String> {
            fs::write(self.proposal.join("ui/button.tsx"), "dirty B")?;
            fs::write(self.proposal.join("ui/button.css"), "new B")?;
            self.variant()?.context("Missing design B")
        }
        fn keep(&self, id: &str, b: bool) -> Result<()> {
            self.store.keep_design(&self.base, id, b, &self.op)
        }
        fn value(&self, name: &str) -> Result<String> {
            Ok(fs::read_to_string(self.store.root.join("ui").join(name))?)
        }
    }

    #[test]
    fn dirty_nonmain_design_preserves_staging_modes_and_unrelated_later_changes() -> Result<()> {
        let f = Review::new()?;
        let root = &f.store.root;
        let index = fs::read(root.join(".git/index"))?;
        assert!(f.variant()?.is_none());
        fs::write(f.proposal.join("ui/button.tsx"), "dirty A")?;
        assert!(f.variant()?.is_none());
        let id = f.pair()?;
        assert!(f.base.dirty.is_empty() && f.base.design_modes.is_some());
        let ordinary = f.store.capture()?;
        assert!(ordinary.design_modes.is_none() && ordinary.dirty.contains("ui/button.tsx"));
        assert!(f.store.keep_design(&ordinary, &id, true, &f.op).is_err());
        assert_eq!(
            f.store.changes(&f.base.id, &id)?,
            ["ui/button.css", "ui/button.tsx"]
        );
        assert_eq!(f.value("button.tsx")?, "dirty A");
        fs::write(
            f.proposal.join("ui/button.tsx"),
            "ignored later proposal edit",
        )?;
        fs::write(root.join("ui/modal.tsx"), "other work")?;
        fs::write(root.join("ui/later.tsx"), "unrelated addition")?;
        let old = root.join("ui/button.tsx").metadata()?;
        f.keep(&id, false)?;
        assert!(!f.store.recorded(&f.op)?);
        assert_eq!(root.join("ui/button.tsx").metadata()?.ino(), old.ino());
        f.keep(&id, true)?;
        let applied = root.join("ui/button.tsx").metadata()?;
        assert_eq!(applied.mode() & 0o777, 0o640);
        assert_eq!(f.value("button.tsx")?, "dirty B");
        assert_eq!(f.value("button.css")?, "new B");
        assert_eq!(f.value("modal.tsx")?, "other work");
        assert_eq!(f.value("later.tsx")?, "unrelated addition");
        f.keep(&id, true)?;
        assert_eq!(root.join("ui/button.tsx").metadata()?.ino(), applied.ino());
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        assert!(f.store.undo(&f.op).is_err());
        Ok(())
    }

    #[test]
    fn rejects_foreign_unverified_or_unsafe_overlays_without_mutations() -> Result<()> {
        let f = Review::new()?;
        for name in [
            "ui/private.tsx",
            "vite.config.ts",
            "package.json",
            ".env",
            "ui/.hidden.tsx",
        ] {
            let path = f.proposal.join(name);
            fs::write(&path, "unauthorized")?;
            assert!(f.variant().is_err(), "{name}");
            fs::remove_file(path)?;
        }
        let path = f.proposal.join("ui/button.tsx");
        for bad in [&b""[..], b"   ", b"a\0b", &[255]] {
            fs::write(&path, bad)?;
            assert!(f.variant().is_err());
        }
        fs::remove_file(&path)?;
        symlink(f.store.root.join("ui/button.tsx"), &path)?;
        assert!(f.variant().is_err());
        fs::remove_file(&path)?;
        fs::hard_link(f.store.root.join("ui/button.tsx"), &path)?;
        assert!(f.variant().is_err());
        fs::remove_file(&path)?;
        fs::remove_dir(f.proposal.join("ui"))?;
        symlink(f.store.root.join("ui"), f.proposal.join("ui"))?;
        assert!(f.variant().is_err());
        let mut files = f.store.load(&f.base.id)?;
        files.get_mut("ui/button.tsx").unwrap().1 = b"unreviewed".to_vec();
        let other = f.store.archive(files)?;
        assert!(f.keep(&other, true).is_err());
        assert_eq!(f.value("button.tsx")?, "dirty A");
        assert!(!f.store.recorded(&f.op)?);
        Ok(())
    }

    #[test]
    fn changes_to_a_before_archive_or_after_display_require_a_fresh_comparison() -> Result<()> {
        for mutation in ["save", "chmod", "rename", "stage", "link"] {
            let f = Review::new()?;
            let id = f.pair()?;
            let root = &f.store.root;
            let source = root.join("ui/button.tsx");
            match mutation {
                "save" => fs::write(&source, "later unsaved edit")?,
                "chmod" => fs::set_permissions(&source, Permissions::from_mode(0o600))?,
                "rename" => {
                    git(root, &["branch", "-m", "another"])?;
                }
                "stage" => {
                    git(root, &["add", "ui/button.css"])?;
                }
                "link" => {
                    fs::remove_file(&source)?;
                    symlink(root.join("ui/modal.tsx"), &source)?;
                }
                _ => unreachable!(),
            }
            assert!(f.variant().is_err(), "{mutation}");
            assert!(f.keep(&id, false).is_err(), "{mutation}");
            assert!(f.keep(&id, true).is_err(), "{mutation}");
            assert!(!f.store.recorded(&f.op)?);
            assert_eq!(f.value("button.css")?, "new A");
        }
        Ok(())
    }

    #[test]
    fn interrupted_design_decisions_recover_without_replaying_or_reverting_unrelated_work()
    -> Result<()> {
        for completed in 0..=2 {
            let f = Review::new()?;
            let id = f.pair()?;
            let intent = f.store.design_intent(&f.base, &id, &f.op)?;
            {
                let root = f.store.lease(true)?;
                f.store.record(&intent)?;
                for change in f.store.plan(&intent)?.iter().take(completed) {
                    change.replace(&root, false)?;
                }
            }
            fs::write(f.store.root.join("ui/modal.tsx"), "other work")?;
            let reopened = Store::new(&f.tmp.path().join("state"), &f.store.root)?;
            let expected = if completed == 2 { "applied" } else { "aborted" };
            for _ in 0..2 {
                assert_eq!(reopened.recover()?, [(f.op.clone(), expected.into())]);
                assert_eq!(
                    f.value("button.css")?,
                    if completed == 2 { "new B" } else { "new A" }
                );
                assert_eq!(
                    f.value("button.tsx")?,
                    if completed == 2 { "dirty B" } else { "dirty A" }
                );
                assert_eq!(f.value("modal.tsx")?, "other work");
            }
            reopened.keep_design(&f.base, &id, true, &f.op)?;
            assert_eq!(f.value("button.tsx")?, "dirty B");
            assert_eq!(f.value("modal.tsx")?, "other work");
        }
        Ok(())
    }
}
