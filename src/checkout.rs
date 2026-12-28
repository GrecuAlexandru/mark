//! A turn observes an existing checkout. A checkpoint is a private manifest,
//! never a directory in which a provider can execute. A provider patch is
//! evidence to check against observed bytes, never input to a write tool.
use crate::{
    revision::{Checkout, Store, publish, read_file},
    snapshot::{self, Dir},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) mod git;
mod proof;
#[cfg(test)]
mod tests;

pub use proof::{Proof, Proofs};

const FILE_LIMIT: usize = 512 * 1024;
const MANIFEST_LIMIT: usize = 8 * 1024 * 1024;
const RETAIN: usize = 32;
const DISK_BUDGET: u64 = 96 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    id: String,
    digest: String,
}

#[derive(Clone, Debug)]
pub struct Overview {
    pub branch: String,
    pub files: Vec<File>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug)]
pub struct File {
    pub path: String,
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    pub since_turn: bool,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Staged,
    Unstaged,
    Turn,
}

#[derive(Debug, Clone)]
pub struct Diff {
    pub text: String,
    pub undo: Option<Undo>,
    pub reason: Option<String>,
}

/// Issued only with a complete preview. Carries neither file bytes nor an
/// arbitrary destination to write. A confirm must regenerate the same preview.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Undo {
    point: Checkpoint,
    path: String,
    fingerprint: String,
}

#[derive(Debug, Default)]
pub(crate) struct Cache {
    files: BTreeMap<String, git::Cached>,
}

type Active = BTreeMap<String, BTreeSet<String>>;

/// Never hold this lock across filesystem or Git work. Dispatch, including
/// one with a failed checkpoint, must register before an agent can edit.
#[derive(Debug, Default)]
pub(crate) struct Writers(std::sync::Mutex<Active>);

impl Writers {
    fn active(&self) -> Result<std::sync::MutexGuard<'_, Active>> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("Turn ownership is uncertain. Reopen this workspace."))
    }

    fn register(&self, id: &str) -> Result<()> {
        let mut active = self.active()?;
        if !active.contains_key(id) {
            let others = active.keys().cloned().collect();
            for overlaps in active.values_mut() {
                overlaps.insert(id.to_owned());
            }
            active.insert(id.to_owned(), others);
        }
        Ok(())
    }
}

pub struct Observation {
    writers: std::sync::Arc<Writers>,
    id: String,
}

impl Drop for Observation {
    fn drop(&mut self) {
        if let Ok(mut active) = self.writers.active() {
            active.remove(&self.id);
        }
    }
}

/// The marker outlives failed checkpoint preparation. An overlapping receipt
/// without its peer's completed record will therefore fail verification.
pub fn watch(store: &Store, epoch: Uuid) -> Observation {
    let writers = store.writers.clone();
    let id = epoch.to_string();
    // A poisoned registry also disables begin, seal and confirm.
    let _ = writers.register(&id);
    Observation { writers, id }
}

#[derive(Serialize, Deserialize)]
struct Before {
    checkout: Checkout,
    files: BTreeMap<String, git::Entry>,
    excluded: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Receipt {
    digest: String,
    overlaps: BTreeSet<String>,
    edits: BTreeMap<String, proof::Verdict>,
    problem: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn directory(store: &Store, id: &str) -> Result<PathBuf> {
    ensure!(
        Uuid::parse_str(id)?.to_string() == id,
        "Invalid checkpoint identifier"
    );
    let path = store.checkpoints().join(id);
    ensure!(path.canonicalize()? == path, "Missing or linked checkpoint");
    Ok(path)
}

fn load(store: &Store, point: &Checkpoint) -> Result<Before> {
    let dir = directory(store, &point.id).context("Turn checkpoint expired or was removed")?;
    let data = read_file(&dir.join("before"), MANIFEST_LIMIT)?;
    ensure!(digest(&data) == point.digest, "Corrupt turn checkpoint");
    let before: Before = serde_json::from_slice(&data)?;
    ensure!(
        before.checkout.root == store.root,
        "Turn checkpoint belongs to a different project"
    );
    Ok(before)
}

fn receipt(store: &Store, id: &str) -> Result<Receipt> {
    let path = directory(store, id)?.join("receipt");
    let bytes =
        read_file(&path, MANIFEST_LIMIT).context("No complete provider record for this turn")?;
    let (checksum, payload) = bytes
        .split_at_checked(64)
        .context("Incomplete edit record")?;
    ensure!(
        checksum == digest(payload).as_bytes(),
        "Corrupt edit record"
    );
    Ok(serde_json::from_slice(payload)?)
}

// Retire only our own named data files in the private checkpoint directory.
// Unknown entries are never traversed, and operation journals are elsewhere.
fn prune(store: &Store) -> Result<()> {
    let active = store
        .writers
        .active()?
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut records = Vec::new();
    for entry in fs::read_dir(store.checkpoints())? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type()?.is_dir() || Uuid::parse_str(&name).is_err() {
            continue;
        }
        let dir = directory(store, &name)?;
        let mut size = 0;
        for file in ["before", "receipt"] {
            if let Ok(meta) = dir.join(file).symlink_metadata() {
                ensure!(meta.is_file(), "Unexpected checkpoint file");
                size += meta.len();
            }
        }
        records.push((entry.metadata()?.modified()?, name, size));
    }
    records.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut total = 0;
    for (i, (_, name, size)) in records.into_iter().enumerate() {
        total += size;
        if active.contains(&name) || (i + 1 < RETAIN && total <= DISK_BUDGET) {
            continue;
        }
        let dir = directory(store, &name)?;
        for file in ["before", "receipt"] {
            let path = dir.join(file);
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        fs::remove_dir(dir)?;
    }
    Ok(())
}

pub fn begin(store: &Store, epoch: Uuid) -> Result<Checkpoint> {
    use std::os::unix::fs::DirBuilderExt;

    let mut cache = store.turn_cache()?;
    prune(store)?;
    let (checkout, index) = git::anchor(&store.root)?;
    let mut excluded = git::ignored(&store.root)?;
    let files = git::scan(store, &index, &mut cache, true, &mut excluded)?;
    ensure!(
        checkout == git::anchor(&store.root)?.0,
        "Branch or staged files changed while taking a checkpoint"
    );
    let encoded = serde_json::to_vec(&Before {
        checkout,
        files,
        excluded,
    })?;
    ensure!(
        encoded.len() <= MANIFEST_LIMIT,
        "Turn checkpoint exceeds the local storage limit"
    );
    let id = epoch.to_string();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(store.checkpoints().join(&id))?;
    let dir = directory(store, &id)?;
    publish(&dir.join("before"), &encoded, true)?;
    fs::File::open(store.checkpoints())?.sync_all()?;
    store.writers.register(&id)?;
    Ok(Checkpoint {
        id,
        digest: digest(&encoded),
    })
}

/// Seal once after the provider has stopped. A missing, ambiguous or incomplete
/// receipt always disables undo, including after a crash before this call.
pub fn seal(store: &Store, point: &Checkpoint, proofs: Proofs) -> Result<()> {
    let _cache = store.turn_cache()?;
    let overlaps = store
        .writers
        .active()?
        .remove(&point.id)
        .context("Turn checkpoint is no longer active")?;
    let before = load(store, point)?;
    let mut record = Receipt {
        digest: point.digest.clone(),
        overlaps,
        ..Default::default()
    };
    if before.checkout != git::anchor(&store.root)?.0 {
        record.problem = Some("Branch, HEAD or staged files changed during the turn".into());
    } else if let Err(e) = proof::verify(&before, proofs, &mut record.edits) {
        record.problem = Some(format!("Incomplete provider evidence. {e:#}"));
    } else if !record.edits.is_empty() && before.checkout != git::anchor(&store.root)?.0 {
        record.problem = Some("The checkout changed during verification".into());
    }
    let payload = serde_json::to_vec(&record)?;
    let mut bytes = digest(&payload).into_bytes();
    bytes.extend(payload);
    ensure!(bytes.len() <= MANIFEST_LIMIT, "Provider record too large");
    let path = directory(store, &point.id)?.join("receipt");
    publish(&path, &bytes, true)
}

fn operation(point: &Checkpoint, edit: &proof::Edit) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(point.id.as_bytes());
    hash.update(edit.path.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    Uuid::from_bytes(bytes).to_string()
}

fn verified(store: &Store, point: &Checkpoint, before: &Before, now: &Checkout) -> Result<Receipt> {
    ensure!(
        before.checkout == *now,
        "Branch, HEAD or staged files changed. Undo is unavailable."
    );
    ensure!(
        now.branch.starts_with("refs/heads/"),
        "Undo is unavailable on a detached HEAD."
    );
    let mut primary = receipt(store, &point.id)?;
    ensure!(
        primary.digest == point.digest,
        "This record belongs to a different checkpoint"
    );
    if let Some(message) = primary.problem {
        bail!(message);
    }
    let mut other_paths = BTreeSet::new();
    for other in &primary.overlaps {
        let other = receipt(store, other).context("Another turn on this checkout is incomplete")?;
        ensure!(
            other.problem.is_none() && other.overlaps.contains(&point.id),
            "An overlapping turn has incomplete edit evidence."
        );
        other_paths.extend(other.edits.into_keys());
    }
    for verdict in primary.edits.values_mut() {
        if let proof::Verdict::Verified(edit) = verdict {
            if edit.paths().any(|name| other_paths.contains(name)) {
                *verdict = proof::Verdict::Refused("Overlapping turns edited this file.".into());
            } else if store.recorded(&operation(point, edit))? {
                *verdict = proof::Verdict::Refused(
                    "Undo has already been attempted for this change.".into(),
                );
            }
        }
    }
    Ok(primary)
}

fn moved_from(head: &git::Index, index: &git::Index) -> BTreeMap<String, String> {
    let mut removed = BTreeMap::new();
    let mut added = BTreeMap::new();
    for (from, to, dest) in [(head, index, &mut removed), (index, head, &mut added)] {
        for (path, blob) in from.iter().filter(|(p, _)| !to.contains_key(*p)) {
            dest.entry(&blob.oid)
                .and_modify(|p| *p = None)
                .or_insert(Some(path));
        }
    }
    added
        .into_iter()
        .filter_map(|(oid, path)| {
            let old = removed.get(oid)?.as_ref()?;
            Some((path?.clone(), (*old).clone()))
        })
        .collect()
}

fn describe(present_before: bool, present_after: bool) -> String {
    match (present_before, present_after) {
        (false, true) => "Added",
        (true, false) => "Deleted",
        _ => "Modified",
    }
    .into()
}

fn unchanged(
    edit: &proof::Edit,
    work: &BTreeMap<String, git::Entry>,
    excluded: &BTreeSet<String>,
) -> bool {
    if edit
        .paths()
        .any(|p| excluded.contains(&digest(p.as_bytes())))
        || (edit.moved_to.is_some() && work.contains_key(&edit.path))
    {
        return false;
    }
    match (work.get(edit.destination()), &edit.post) {
        (Some(entry), Some((hash, stamp))) => &entry.digest == hash && entry.stamp == Some(*stamp),
        (None, None) => true,
        _ => false,
    }
}

pub fn overview(store: &Store, checkpoint: Option<&Checkpoint>) -> Result<Overview> {
    let mut cache = store.turn_cache()?;
    let (now, index) = git::anchor(&store.root)?;
    let head = git::head(&now)?;
    let mut excluded = BTreeSet::new();
    let work = git::scan(store, &index, &mut cache, false, &mut excluded)?;
    let mut notes = Vec::new();
    if !excluded.is_empty() {
        notes.push("Some linked, large or unavailable files were omitted.".to_owned());
    }
    let mut record = None;
    let before = checkpoint.and_then(|point| match load(store, point) {
        Ok(before) => {
            match verified(store, point, &before, &now) {
                Ok(receipt) => record = Some(receipt),
                Err(error) => notes.push(format!("{error:#}")),
            }
            Some(before)
        }
        Err(error) => {
            notes.push(format!("{error:#}"));
            None
        }
    });
    let staged_moves = moved_from(&head, &index);
    let mut files = vec![];
    let names = head
        .keys()
        .chain(index.keys())
        .chain(work.keys())
        .chain(before.iter().flat_map(|b| b.files.keys()))
        .collect::<BTreeSet<_>>();
    for path in names {
        let old = head.get(path);
        let staged_blob = index.get(path);
        let live = work.get(path);
        let blocked = excluded.contains(&digest(path.as_bytes()));
        let staged = old != staged_blob;
        let untracked = live.is_some() && staged_blob.is_none();
        let unstaged =
            !blocked && staged_blob.is_some_and(|blob| live.is_none_or(|v| !v.matches(blob)));
        let original = before.as_ref().and_then(|b| b.files.get(path));
        let since_turn = !blocked
            && before.as_ref().is_some_and(|b| {
                proof::available(b, path)
                    && original.map(|v| (&v.digest, v.mode)) != live.map(|v| (&v.digest, v.mode))
            });
        if !staged && !untracked && !unstaged && !since_turn {
            continue;
        }
        let edit = record.as_ref().and_then(|r| match r.edits.get(path) {
            Some(proof::Verdict::Verified(edit))
                if since_turn && unchanged(edit, &work, &excluded) =>
            {
                Some(edit)
            }
            _ => None,
        });
        let status = if let Some(edit) = edit.filter(|e| e.moved_to.is_some()) {
            if path == &edit.path {
                format!("Renamed to {}", edit.destination())
            } else {
                format!("Renamed from {}", edit.path)
            }
        } else if let Some(old) = staged_moves.get(path) {
            format!("Renamed from {old}")
        } else if since_turn {
            describe(original.is_some(), live.is_some())
        } else if untracked {
            "Untracked".into()
        } else if unstaged {
            describe(staged_blob.is_some(), live.is_some())
        } else {
            describe(old.is_some(), staged_blob.is_some())
        };
        files.push(File {
            path: path.clone(),
            status,
            staged,
            untracked,
            unstaged,
            since_turn,
            agent: edit.map(|e| e.agent.clone()),
        });
    }
    // The scan may read many files. Never label that sample with a branch
    // that changed while the background request was running.
    ensure!(
        now == git::anchor(&store.root)?.0,
        "Branch or staged files changed. Refresh local changes."
    );
    let branch = now
        .branch
        .strip_prefix("refs/heads/")
        .map_or_else(|| format!("Detached at {}", &now.head[..8]), str::to_owned);
    Ok(Overview {
        branch,
        files,
        notice: (!notes.is_empty()).then(|| notes.join(" ")),
    })
}

fn render(
    name: &str,
    destination: &str,
    old: Option<&git::Image>,
    new: Option<&git::Image>,
) -> Result<(String, bool)> {
    ensure!(
        name != destination || old != new,
        "File is unchanged. Refresh changes."
    );
    let describe_image = |value: Option<&git::Image>| match value {
        Some(file) => format!("{:04o} · {} bytes", file.mode, file.content.len()),
        None => "Absent".to_owned(),
    };
    let path = if name == destination {
        name.to_owned()
    } else {
        format!("{name} → {destination}")
    };
    let heading = format!("{path}\n{} → {}", describe_image(old), describe_image(new));
    fn bytes(file: Option<&git::Image>) -> &[u8] {
        file.map_or(&[][..], |v| v.content.as_slice())
    }
    let (Ok(old), Ok(new)) = (proof::as_text(bytes(old)), proof::as_text(bytes(new))) else {
        return Ok((format!("{heading}\nBinary change."), false));
    };
    let delta = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(175))
        .diff_lines(old, new);
    let mut text = format!("{heading}\n{}", delta.unified_diff());
    if text.len() > 128 * 1024 || text.lines().count() > 4000 {
        let end = text
            .match_indices('\n')
            .nth(3998)
            .map_or(text.len(), |(ix, _)| ix)
            .min(128 * 1024);
        text.truncate(text.floor_char_boundary(end));
        text.push_str("\n… Large change truncated. Undo requires a complete preview.");
        return Ok((text, false));
    }
    Ok((text, true))
}

struct Plan {
    checkout: Checkout,
    operation: String,
    before: snapshot::Tree,
    after: snapshot::Tree,
    modes: BTreeMap<String, u32>,
}

fn checked_edit(
    store: &Store,
    point: &Checkpoint,
    before: &Before,
    now: &Checkout,
    root: &Dir,
    path: &str,
) -> Result<proof::Edit> {
    let mut receipt = verified(store, point, before, now)?;
    let verdict = receipt
        .edits
        .remove(path)
        .context("No complete provider patch for this file. It may contain someone else’s work.")?;
    let edit = match verdict {
        proof::Verdict::Verified(edit) => edit,
        proof::Verdict::Refused(reason) => bail!(reason),
    };
    ensure!(
        edit.paths().any(|p| p == path),
        "Mismatched provider record"
    );
    if edit.moved_to.is_some() {
        ensure!(
            git::stamp(root, &edit.path)?.is_none(),
            "A file now occupies the original path."
        );
    }
    let stamp = git::stamp(root, edit.destination())?;
    ensure!(
        stamp == edit.post.as_ref().map(|(_, stamp)| *stamp),
        "The file changed after the turn. Undo would risk losing a later edit."
    );
    Ok(edit)
}

fn preview(
    store: &Store,
    checkpoint: Option<&Checkpoint>,
    path: &str,
    scope: Scope,
) -> Result<(Diff, Option<Plan>)> {
    ensure!(git::eligible(path), "This path is excluded from Git review");
    let (checkout, index) = git::anchor(&store.root)?;
    let root = Dir::open(&store.root)?;
    let mut reason = None;
    let mut verified_edit = None;
    let old = match scope {
        Scope::Staged => git::head(&checkout)?
            .get(path)
            .map(|blob| blob.image(&store.root))
            .transpose()?,
        Scope::Unstaged => index
            .get(path)
            .map(|blob| blob.image(&store.root))
            .transpose()?,
        Scope::Turn => {
            let point = checkpoint.context("No turn checkpoint available")?;
            let before = load(store, point)?;
            match checked_edit(store, point, &before, &checkout, &root, path) {
                Ok(edit) => verified_edit = Some(edit),
                Err(error) => reason = Some(format!("{error:#}")),
            }
            let source = verified_edit
                .as_ref()
                .map_or(path, |edit| edit.path.as_str());
            ensure!(
                proof::available(&before, source),
                "Path unavailable at the start of this turn"
            );
            before
                .files
                .get(source)
                .map(|entry| entry.image(&store.root))
                .transpose()?
        }
    };
    let source = verified_edit
        .as_ref()
        .map_or(path, |edit| edit.path.as_str());
    let destination = verified_edit
        .as_ref()
        .map_or(path, proof::Edit::destination);
    let new = if scope == Scope::Staged {
        index
            .get(path)
            .map(|blob| blob.image(&store.root))
            .transpose()?
    } else {
        if !index.contains_key(destination) && git::stamp(&root, destination)?.is_some() {
            ensure!(
                git::untracked(&store.root, destination)?,
                "File is ignored or unavailable."
            );
        }
        let live = git::live(&root, destination)?;
        if let Some(edit) = &verified_edit {
            let actual = live
                .as_ref()
                .map(|(image, stamp)| (digest(&image.content), *stamp));
            ensure!(
                actual == edit.post,
                "The file changed since the turn. Refresh changes."
            );
        }
        live.map(|(image, _)| image)
    };
    let (text, complete) = render(source, destination, old.as_ref(), new.as_ref())?;
    ensure!(
        checkout == git::anchor(&store.root)?.0,
        "Branch or staged files changed. Reopen this diff."
    );
    let mut diff = Diff {
        text,
        undo: None,
        reason,
    };
    let (Some(edit), Some(point)) = (verified_edit.as_ref(), checkpoint) else {
        return Ok((diff, None));
    };
    if !complete {
        diff.reason = Some("Undo needs a complete text preview.".into());
        return Ok((diff, None));
    }
    let mut plan = Plan {
        checkout,
        operation: operation(point, edit),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        modes: BTreeMap::new(),
    };
    if let Some(old) = old {
        plan.modes.insert(source.into(), old.mode);
        plan.before
            .insert(source.into(), (old.mode & 0o111 != 0, old.content));
    }
    if let Some(new) = new {
        plan.modes.entry(destination.into()).or_insert(new.mode);
        plan.after
            .insert(destination.into(), (new.mode & 0o111 != 0, new.content));
    }
    diff.undo = Some(Undo {
        point: point.clone(),
        path: path.into(),
        fingerprint: digest(&serde_json::to_vec(&(edit, &diff.text))?),
    });
    Ok((diff, Some(plan)))
}

pub fn diff(
    store: &Store,
    checkpoint: Option<&Checkpoint>,
    path: &str,
    scope: Scope,
) -> Result<Diff> {
    Ok(preview(store, checkpoint, path, scope)?.0)
}

pub fn confirm(store: &Store, point: &Checkpoint, undo: &Undo) -> Result<()> {
    ensure!(
        undo.point == *point,
        "The selected turn changed. Review the new diff first."
    );
    let _cache = store.turn_cache()?;
    ensure!(
        store.writers.active()?.is_empty(),
        "Wait for active work in this checkout to stop first."
    );
    let (diff, plan) = preview(store, Some(point), &undo.path, Scope::Turn)?;
    ensure!(
        diff.undo.as_ref() == Some(undo),
        "{}",
        diff.reason
            .as_deref()
            .unwrap_or("The preview changed. Reopen the diff before undoing.")
    );
    let plan = plan.context("Undo is unavailable for this path")?;
    store.restore_turn(
        &plan.checkout,
        plan.operation,
        plan.before,
        plan.after,
        plan.modes,
    )
}
