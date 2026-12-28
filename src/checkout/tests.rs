use super::*;
use crate::project::git as fixture_git;
use std::os::unix::fs::{PermissionsExt, symlink};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    store: Store,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("checkout");
        let state = dir.path().join("state");
        fs::create_dir(&root)?;
        crate::tests::init(&root)?;
        fixture_git(&root, &["branch", "-m", "topic/work"])?;
        let store = Store::new(&state, &root)?;
        Ok(Self {
            _dir: dir,
            store,
            state,
        })
    }

    fn at(&self, path: &str) -> PathBuf {
        self.store.root.join(path)
    }

    fn point(&self) -> Result<Checkpoint> {
        begin(&self.store, Uuid::new_v4())
    }

    fn seal(&self, point: &Checkpoint, edits: Vec<Proof>) -> Result<()> {
        let mut proofs = Proofs::default();
        for edit in edits {
            proofs.push(edit);
        }
        seal(&self.store, point, proofs)
    }

    fn preview(&self, point: &Checkpoint, path: &str) -> Result<Diff> {
        diff(&self.store, Some(point), path, Scope::Turn)
    }
}

fn proof(path: &str, agent: &str, kind: &str, diff: &str) -> Proof {
    Proof {
        agent: agent.into(),
        item: format!("item-{agent}"),
        path: path.into(),
        kind: kind.into(),
        moved_to: None,
        diff: diff.into(),
    }
}

fn update(path: &str, agent: &str, before: &str, after: &str) -> Proof {
    let patch = similar::TextDiff::from_lines(before, after)
        .unified_diff()
        .context_radius(1)
        .to_string();
    proof(path, agent, "update", &patch)
}

#[test]
fn dirty_feature_branch_keeps_staged_owner_bytes_permissions_and_other_agent() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.at("model.ts"), "staged\n")?;
    fixture_git(&f.store.root, &["add", "model.ts"])?;
    fs::write(f.at("model.ts"), "owner\n")?;
    fs::set_permissions(f.at("model.ts"), fs::Permissions::from_mode(0o640))?;
    fs::write(f.at("notes.md"), "personal")?;
    let index = fs::read(f.at(".git/index"))?;
    let cp = f.point()?;
    fs::write(f.at("model.ts"), "owner\nagent\n")?;
    fs::write(f.at("styles/theme.css"), "green")?;
    fs::write(f.at("notes.md"), "another save")?;
    let edit = update(
        f.at("model.ts").to_str().unwrap(),
        "alpha",
        "owner\n",
        "owner\nagent\n",
    );
    f.seal(
        &cp,
        vec![
            edit.clone(),
            edit,
            update("styles/theme.css", "beta", "blue", "green"),
        ],
    )?;

    let point: Checkpoint = serde_json::from_slice(&serde_json::to_vec(&cp)?)?;
    let reopened = Store::new(&f.state, &f.store.root)?;
    assert!(reopened.recover()?.is_empty());
    let overview = overview(&reopened, Some(&point))?;
    assert_eq!(overview.branch, "topic/work");
    assert_eq!(overview.notice, None);
    let status = |path| {
        overview
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap()
    };
    let model = status("model.ts");
    assert!(model.staged && model.unstaged && model.since_turn);
    assert_eq!(model.agent.as_deref(), Some("alpha"));
    assert_eq!(status("styles/theme.css").agent.as_deref(), Some("beta"));
    assert!(status("notes.md").untracked && status("notes.md").agent.is_none());
    let staged = diff(&reopened, None, "model.ts", Scope::Staged)?;
    assert!(staged.text.contains("+staged") && !staged.text.contains("+agent"));
    assert!(staged.undo.is_none());
    let unstaged = diff(&reopened, None, "model.ts", Scope::Unstaged)?;
    assert!(unstaged.text.contains("-staged") && unstaged.text.contains("+agent"));
    assert!(unstaged.undo.is_none());
    let turn = diff(&reopened, Some(&point), "model.ts", Scope::Turn)?;
    assert!(turn.text.contains("+agent") && !turn.text.contains("-staged"));
    let token = turn.undo.context("Missing exact proof")?;
    confirm(&reopened, &point, &token)?;
    assert_eq!(fs::read_to_string(f.at("model.ts"))?, "owner\n");
    assert_eq!(
        fs::metadata(f.at("model.ts"))?.permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(fs::read_to_string(f.at("notes.md"))?, "another save");
    assert_eq!(fs::read_to_string(f.at("styles/theme.css"))?, "green");
    assert_eq!(fs::read(f.at(".git/index"))?, index);
    assert_eq!(reopened.recover()?[0].1, "undone");
    fs::write(f.at("model.ts"), "owner\nagent\n")?;
    assert!(confirm(&reopened, &point, &token).is_err());
    assert_eq!(fs::read_to_string(f.at("model.ts"))?, "owner\nagent\n");
    Ok(())
}

#[test]
fn concurrent_saves_conflicting_children_and_unreported_edits_refuse_undo() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.at("one"), "before\n")?;
    fs::write(f.at("two"), "before\n")?;
    let cp = f.point()?;
    fs::write(f.at("one"), "after\nowner\n")?;
    fs::write(f.at("two"), "after\n")?;
    fs::write(f.at("three"), "shell or owner\n")?;
    f.seal(
        &cp,
        vec![
            update("one", "alpha", "before\n", "after\n"),
            update("two", "alpha", "before\n", "other\n"),
            update("two", "beta", "other\n", "after\n"),
        ],
    )?;
    for (name, reason) in [
        ("one", "concurrent save"),
        ("two", "Two agents"),
        ("three", "No complete provider patch"),
    ] {
        let row = f.preview(&cp, name)?;
        assert!(row.undo.is_none());
        assert!(row.reason.unwrap().contains(reason));
    }
    assert_eq!(fs::read_to_string(f.at("one"))?, "after\nowner\n");
    Ok(())
}

#[test]
fn overlapping_turns_reject_shared_paths_and_allow_independent_files() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.point()?;
    fs::write(f.at("obsolete.ts"), "middle")?;
    let second = f.point()?;
    fs::write(f.at("obsolete.ts"), "new")?;
    fs::write(f.at("styles/theme.css"), "red")?;
    f.seal(
        &second,
        vec![update("obsolete.ts", "beta", "middle", "new")],
    )?;
    assert!(f.preview(&second, "obsolete.ts")?.undo.is_none());
    f.seal(
        &first,
        vec![
            update("obsolete.ts", "alpha", "old", "middle"),
            update("styles/theme.css", "alpha", "blue", "red"),
        ],
    )?;
    let shared = f.preview(&second, "obsolete.ts")?;
    assert!(shared.undo.is_none());
    assert!(shared.reason.unwrap().contains("Overlapping turns"));
    let independent = f.preview(&first, "styles/theme.css")?.undo.unwrap();
    confirm(&f.store, &first, &independent)?;
    assert_eq!(fs::read_to_string(f.at("obsolete.ts"))?, "new");
    assert_eq!(fs::read_to_string(f.at("styles/theme.css"))?, "blue");
    Ok(())
}

#[test]
fn an_editor_holding_a_writable_inode_prevents_undo_before_any_exchange() -> Result<()> {
    use std::io::Write;
    let f = Fixture::new()?;
    let path = f.at("obsolete.ts");
    let cp = f.point()?;
    fs::write(&path, "edited")?;
    f.seal(&cp, vec![update("obsolete.ts", "alpha", "old", "edited")])?;
    let token = f.preview(&cp, "obsolete.ts")?.undo.unwrap();
    let mut editor = fs::OpenOptions::new().append(true).open(&path)?;
    let result = confirm(&f.store, &cp, &token);
    assert!(format!("{:#}", result.unwrap_err()).contains("open for writing"));
    assert!(f.store.recover()?.is_empty());
    editor.write_all(b" by owner")?;
    drop(editor);
    assert_eq!(fs::read(&path)?, b"edited by owner");
    assert!(confirm(&f.store, &cp, &token).is_err());
    Ok(())
}

#[test]
fn a_turn_without_a_checkpoint_still_disarms_overlapping_undo() -> Result<()> {
    let f = Fixture::new()?;
    let epoch = Uuid::new_v4();
    let observation = watch(&f.store, epoch);
    // Simulate transient Git activity at the first provider's dispatch.
    fs::write(f.at(".git/index.lock"), "")?;
    assert!(begin(&f.store, epoch).is_err());
    fs::remove_file(f.at(".git/index.lock"))?;
    let cp = f.point()?;
    fs::write(f.at("obsolete.ts"), "latest")?;
    f.seal(&cp, vec![update("obsolete.ts", "alpha", "old", "latest")])?;
    drop(observation);
    let shown = f.preview(&cp, "obsolete.ts")?;
    assert!(shown.undo.is_none());
    assert!(shown.reason.unwrap().contains("incomplete"));
    // The failed observation is no longer active for later work.
    let next = f.point()?;
    fs::write(f.at("obsolete.ts"), "next")?;
    f.seal(
        &next,
        vec![update("obsolete.ts", "alpha", "latest", "next")],
    )?;
    let undo = f.preview(&next, "obsolete.ts")?.undo.unwrap();
    confirm(&f.store, &next, &undo)?;
    assert_eq!(fs::read_to_string(f.at("obsolete.ts"))?, "latest");
    Ok(())
}

#[test]
fn additions_deletions_and_moves_preview_both_endpoints_and_restore_exact_modes() -> Result<()> {
    let f = Fixture::new()?;
    let index = fs::read(f.at(".git/index"))?;
    fs::set_permissions(f.at("obsolete.ts"), fs::Permissions::from_mode(0o711))?;
    let cp = f.point()?;
    fs::write(f.at("new file.txt"), "added\n")?;
    fs::remove_file(f.at("obsolete.ts"))?;
    fs::rename(f.at("styles/theme.css"), f.at("style.css"))?;
    fs::write(f.at("style.css"), "pink")?;
    let mut moved = update("styles/theme.css", "dev", "blue", "pink");
    let target = f.at("style.css").display().to_string();
    moved.diff.push_str(&format!("\n\nMoved to: {target}"));
    moved.moved_to = Some(target);
    f.seal(
        &cp,
        vec![
            proof("new file.txt", "dev", "add", "added\n"),
            proof("obsolete.ts", "dev", "delete", "old"),
            moved,
        ],
    )?;
    let moved = f.preview(&cp, "style.css")?;
    assert!(moved.text.contains("styles/theme.css → style.css"));
    assert!(moved.text.contains("-blue") && moved.text.contains("+pink"));
    assert!(f.preview(&cp, "styles/theme.css")?.undo.is_some());
    confirm(&f.store, &cp, &moved.undo.unwrap())?;
    assert!(!f.at("style.css").exists());
    assert_eq!(fs::read_to_string(f.at("styles/theme.css"))?, "blue");
    for path in ["new file.txt", "obsolete.ts"] {
        let token = f.preview(&cp, path)?.undo.unwrap();
        confirm(&f.store, &cp, &token)?;
    }
    assert!(!f.at("new file.txt").exists());
    assert_eq!(fs::read_to_string(f.at("obsolete.ts"))?, "old");
    assert_eq!(
        fs::metadata(f.at("obsolete.ts"))?.permissions().mode() & 0o777,
        0o711
    );
    assert_eq!(fs::read(f.at(".git/index"))?, index);
    Ok(())
}

#[test]
fn preview_never_authorizes_later_edits_index_or_branch_changes() -> Result<()> {
    let f = Fixture::new()?;
    let cp = f.point()?;
    fs::write(f.at("obsolete.ts"), "after")?;
    f.seal(&cp, vec![update("obsolete.ts", "dev", "old", "after")])?;
    let token = f.preview(&cp, "obsolete.ts")?.undo.unwrap();
    fixture_git(&f.store.root, &["branch", "-m", "another"])?;
    assert!(confirm(&f.store, &cp, &token).is_err());
    fixture_git(&f.store.root, &["branch", "-m", "topic/work"])?;
    fs::write(f.at("owner"), "concurrent")?;
    fixture_git(&f.store.root, &["add", "owner"])?;
    let index = fs::read(f.at(".git/index"))?;
    assert!(confirm(&f.store, &cp, &token).is_err());
    assert_eq!(fs::read(f.at(".git/index"))?, index);
    let cp2 = f.point()?;
    fs::write(f.at("obsolete.ts"), "later")?;
    f.seal(&cp2, vec![update("obsolete.ts", "dev", "after", "later")])?;
    let token2 = f.preview(&cp2, "obsolete.ts")?.undo.unwrap();
    assert!(confirm(&f.store, &cp2, &token).is_err());
    fs::write(f.at("obsolete.ts"), "owner edit")?;
    assert!(confirm(&f.store, &cp2, &token2).is_err());
    assert_eq!(fs::read_to_string(f.at("obsolete.ts"))?, "owner edit");
    assert!(f.store.recover()?.is_empty());
    Ok(())
}

#[test]
fn ignored_linked_and_sensitive_paths_are_never_evidence_or_undo_targets() -> Result<()> {
    let f = Fixture::new()?;
    let secret = "PRIVATE-CONTENT-MUST-NOT-BE-SAVED";
    fs::write(f.at(".gitignore"), "private.txt\n")?;
    for name in ["private.txt", ".env.local", "auth.json", "rsa.pem"] {
        fs::write(f.at(name), secret)?;
    }
    let external = f.state.join("outside.txt");
    fs::write(&external, secret)?;
    symlink(&external, f.at("link"))?;
    let cp = f.point()?;
    let bytes = fs::read_to_string(directory(&f.store, &cp.id)?.join("before"))?;
    assert!(!bytes.contains(secret));
    for name in [
        "private.txt",
        ".env.local",
        "auth.json",
        "rsa.pem",
        "link",
        "../outside.txt",
    ] {
        assert!(diff(&f.store, None, name, Scope::Unstaged).is_err());
    }
    fs::remove_file(f.at("link"))?;
    fs::write(f.at("link"), "changed")?;
    f.seal(&cp, vec![proof("link", "dev", "add", "changed")])?;
    assert!(f.preview(&cp, "link").is_err());
    assert_eq!(fs::read_to_string(external)?, secret);
    Ok(())
}

#[test]
fn no_exec_filters_staged_rename_and_missing_receipt_after_restart() -> Result<()> {
    let f = Fixture::new()?;
    fixture_git(&f.store.root, &["mv", "obsolete.ts", "renamed.ts"])?;
    fixture_git(
        &f.store.root,
        &[
            "config",
            "--local",
            "filter.test.clean",
            "touch should-not-run && cat",
        ],
    )?;
    fs::write(f.at(".gitattributes"), "*.ts filter=test\n")?;
    let cp = f.point()?;
    fs::write(f.at("renamed.ts"), "new")?;
    let reopened = Store::new(&f.state, &f.store.root)?;
    let status = overview(&reopened, Some(&cp))?;
    let file = status
        .files
        .iter()
        .find(|v| v.path == "renamed.ts")
        .unwrap();
    assert!(file.staged && file.unstaged && file.since_turn);
    assert_eq!(file.status, "Renamed from obsolete.ts");
    assert!(
        status
            .notice
            .unwrap()
            .contains("No complete provider record")
    );
    let preview = diff(&reopened, Some(&cp), "renamed.ts", Scope::Turn)?;
    assert!(preview.undo.is_none() && preview.text.contains("+new"));
    assert!(!f.at("should-not-run").exists());
    Ok(())
}

#[test]
fn retention_only_retires_recognized_private_checkpoints() -> Result<()> {
    let f = Fixture::new()?;
    for _ in 0..RETAIN + 2 {
        let dir = f.store.checkpoints().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir)?;
        fs::write(dir.join("before"), b"fixture")?;
    }
    let other = f.store.checkpoints().join("owner");
    fs::write(&other, "preserve")?;
    let cp = f.point()?;
    assert_eq!(fs::read_dir(f.store.checkpoints())?.count(), RETAIN + 1);
    assert_eq!(fs::read_to_string(other)?, "preserve");
    assert!(load(&f.store, &cp).is_ok());
    Ok(())
}
