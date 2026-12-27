//! Validate successful structured edits against the checkpoint and the final
//! file. Do not scrape display labels, summaries or terminal output.
use super::{Before, Dir, FILE_LIMIT, Path, digest, git};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Proof {
    pub agent: String,
    pub item: String,
    pub path: String,
    pub kind: String,
    pub moved_to: Option<String>,
    pub diff: String,
}

#[derive(Default, Debug)]
pub struct Proofs {
    items: Vec<Proof>,
    bytes: usize,
    incomplete: bool,
}

impl Proofs {
    pub fn push(&mut self, edit: Proof) {
        if self.incomplete || self.items.contains(&edit) {
            return;
        }
        let size = edit.diff.len()
            + edit.path.len()
            + edit.kind.len()
            + edit.agent.len()
            + edit.item.len()
            + edit.moved_to.as_ref().map_or(0, String::len);
        self.bytes = self.bytes.saturating_add(size);
        if self.items.len() >= 256 || self.bytes > 2 * 1024 * 1024 {
            self.incomplete = true;
            self.items.clear();
        } else {
            self.items.push(edit);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Verdict {
    Verified(Edit),
    Refused(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Edit {
    pub agent: String,
    items: Vec<String>,
    pub path: String,
    pub moved_to: Option<String>,
    pub post: Option<(String, git::Stamp)>,
}

impl Edit {
    pub(super) fn destination(&self) -> &str {
        self.moved_to.as_deref().unwrap_or(&self.path)
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.path.as_str()).chain(self.moved_to.as_deref())
    }
}

fn relative(root: &Path, path: &str) -> Result<String> {
    let relative = Path::new(path)
        .strip_prefix(root)
        .unwrap_or_else(|_| Path::new(path))
        .to_str()
        .context("Expected a UTF-8 path")?;
    let relative = relative.strip_prefix("./").unwrap_or(relative);
    ensure!(
        git::eligible(relative),
        "An edit used a path outside the allowed source files"
    );
    Ok(relative.to_owned())
}

pub(super) fn available(before: &Before, path: &str) -> bool {
    Path::new(path).ancestors().all(|p| {
        !before
            .excluded
            .contains(&digest(p.as_os_str().as_encoded_bytes()))
    })
}

pub(super) fn verify(
    before: &Before,
    proofs: Proofs,
    edits: &mut BTreeMap<String, Verdict>,
) -> Result<()> {
    ensure!(
        !proofs.incomplete,
        "Too many edits for an unambiguous change record"
    );
    let root = Dir::open(&before.checkout.root)?;
    let mut groups: BTreeMap<String, Vec<Proof>> = BTreeMap::new();
    let mut targets = BTreeMap::new();
    for mut item in proofs.items {
        ensure!(
            !item.item.is_empty()
                && item.item.len() <= 512
                && !item.agent.is_empty()
                && item.agent.len() <= 512
                && !item.agent.chars().any(char::is_control),
            "An edit has no stable agent or tool identity"
        );
        item.path = relative(&before.checkout.root, &item.path)?;
        if let Some(target) = &mut item.moved_to {
            // The v2 app-server includes a display footer for moves. Only
            // remove it when it repeats the structured destination exactly.
            let footer = format!("\n\nMoved to: {target}");
            if item.diff.ends_with(&footer) {
                item.diff.truncate(item.diff.len() - footer.len());
            }
            *target = relative(&before.checkout.root, target)?;
            ensure!(
                targets.insert(target.clone(), item.path.clone()).is_none(),
                "More than one move writes to the same destination"
            );
        }
        groups.entry(item.path.clone()).or_default().push(item);
    }
    ensure!(
        !targets.keys().any(|name| groups.contains_key(name)),
        "An edit overlaps a move destination"
    );
    for (name, group) in groups {
        let verdict = match verify_path(before, &root, &name, &group) {
            Ok(edit) => Verdict::Verified(edit),
            Err(error) => Verdict::Refused(format!("{error:#}")),
        };
        if let Some(path) = group.iter().find_map(|p| p.moved_to.as_ref()) {
            edits.insert(path.clone(), verdict.clone());
        }
        edits.insert(name, verdict);
    }
    Ok(())
}

fn verify_path(before: &Before, root: &Dir, name: &str, group: &[Proof]) -> Result<Edit> {
    let first = &group[0];
    ensure!(
        group.iter().all(|item| item.agent == first.agent),
        "Two agents touched this file. Their edits cannot be separated safely."
    );
    let mut seen = BTreeSet::new();
    ensure!(
        group.iter().all(|item| seen.insert(&item.item)),
        "The provider reported conflicting edits for one tool call."
    );
    ensure!(
        group.len() == 1
            || (group.len() <= 16
                && group
                    .iter()
                    .all(|p| p.kind == "update" && p.moved_to.is_none())),
        "Cannot separate overlapping file operations."
    );
    let destination = first.moved_to.as_deref().unwrap_or(name);
    ensure!(
        available(before, name) && available(before, destination),
        "The source or destination was excluded from this checkpoint."
    );
    let original = before
        .files
        .get(name)
        .map(|entry| entry.image(&before.checkout.root))
        .transpose()?;
    let after = git::live(root, destination)?;
    let old_text = original
        .as_ref()
        .map(|value| as_text(&value.content))
        .transpose()?;
    let actual = after
        .as_ref()
        .map(|(value, _)| as_text(&value.content))
        .transpose()?;
    let mismatch =
        "Provider changes do not exactly explain this file. A concurrent save may be present.";
    match first.kind.as_str() {
        "add" => {
            ensure!(
                original.is_none() && first.moved_to.is_none(),
                "File already existed before the turn."
            );
            ensure!(actual == Some(first.diff.as_str()), mismatch);
        }
        "delete" => {
            ensure!(
                actual.is_none() && first.moved_to.is_none(),
                "File still exists after deletion."
            );
            ensure!(old_text == Some(first.diff.as_str()), mismatch);
        }
        "update" => {
            let mut expected = old_text
                .context("The original file is unavailable.")?
                .to_owned();
            let current = actual.context("The edited file is no longer available.")?;
            if first.moved_to.is_some() {
                ensure!(
                    !before.files.contains_key(destination) && git::live(root, name)?.is_none(),
                    "A move endpoint has other changes."
                );
            } else {
                ensure!(
                    original.as_ref().unwrap().mode == after.as_ref().unwrap().0.mode,
                    "File permissions changed during this edit."
                );
            }
            for edit in group {
                if edit.diff.is_empty() && edit.moved_to.is_some() {
                    continue;
                }
                expected = apply(&expected, &edit.diff).context(mismatch)?;
            }
            ensure!(current == expected, mismatch);
            ensure!(
                first.moved_to.is_some() || old_text != actual,
                "The file has no net change."
            );
        }
        _ => bail!("This provider supplied no verifiable patch."),
    }
    Ok(Edit {
        agent: first.agent.clone(),
        items: group.iter().map(|edit| edit.item.clone()).collect(),
        path: name.into(),
        moved_to: first.moved_to.clone(),
        post: after.map(|(image, stamp)| (digest(&image.content), stamp)),
    })
}

pub(super) fn as_text(bytes: &[u8]) -> Result<&str> {
    ensure!(!bytes.contains(&0), "Binary changes cannot be undone here.");
    std::str::from_utf8(bytes).context("Only UTF-8 text edits can be undone here.")
}

// Validate both hunk coordinates and counts. No fuzzy matching or line-ending
// normalization is allowed. Only compare the result in memory; on undo the
// stored original supplies all bytes.
fn range(raw: &str) -> Result<(usize, usize)> {
    let (from, count) = raw.split_once(',').unwrap_or((raw, "1"));
    let from = from.parse::<usize>()?;
    let count = count.parse::<usize>()?;
    let offset = from
        .checked_sub(usize::from(count > 0))
        .context("Invalid hunk start")?;
    Ok((offset, count))
}

fn apply(old: &str, patch: &str) -> Result<String> {
    ensure!(
        !patch.is_empty() && patch.ends_with('\n'),
        "Missing complete unified diff"
    );
    let mut old_lines = old.split_inclusive('\n');
    let mut patch_lines = patch.split_inclusive('\n').peekable();
    let (mut consumed, mut emitted) = (0, 0);
    let mut output = String::new();
    while let Some(header) = patch_lines.next() {
        let (left, right) = header
            .strip_prefix("@@ -")
            .and_then(|h| h.strip_suffix(" @@\n"))
            .and_then(|h| h.split_once(" +"))
            .context("Expected a single-file unified hunk")?;
        let (source, mut removed) = range(left)?;
        let (target, mut added) = range(right)?;
        ensure!(source >= consumed, "Overlapping hunks");
        while consumed < source {
            output.push_str(
                old_lines
                    .next()
                    .context("Hunk lies beyond the original file")?,
            );
            consumed += 1;
            emitted += 1;
        }
        ensure!(emitted == target, "Unexpected hunk destination");
        let mut changed = false;
        while removed > 0 || added > 0 {
            let line = patch_lines.next().context("Incomplete patch")?;
            let (sign, mut value) = line.split_at_checked(1).context("Invalid patch line")?;
            ensure!(matches!(sign, " " | "+" | "-"), "Unknown patch line");
            if patch_lines.peek() == Some(&"\\ No newline at end of file\n") {
                patch_lines.next();
                value = value.strip_suffix('\n').context("Incomplete patch line")?;
            }
            if sign != "+" {
                removed = removed
                    .checked_sub(1)
                    .context("Incorrect source line count")?;
                ensure!(old_lines.next() == Some(value), "Original lines differ");
                consumed += 1;
            }
            if sign != "-" {
                added = added
                    .checked_sub(1)
                    .context("Incorrect destination line count")?;
                ensure!(
                    output.is_empty() || output.ends_with('\n'),
                    "Missing newline between lines"
                );
                output.push_str(value);
                emitted += 1;
            }
            changed |= sign != " ";
        }
        ensure!(changed, "Hunk contained no edit");
    }
    for line in old_lines {
        ensure!(
            output.is_empty() || output.ends_with('\n'),
            "Unexpected end of output"
        );
        output.push_str(line);
    }
    ensure!(output.len() <= FILE_LIMIT, "Patched file too large");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_coordinates_no_newline_crlf_and_adjacent_hunks() -> Result<()> {
        for (old, new) in [
            ("", "a\n"),
            ("a\n", ""),
            ("first\nold", "first\nnew"),
            ("a\r\nb\r\n", "a\r\nc\r\n"),
            ("a\nb\nc\nd\ne\nf\ng\n", "A\nb\nc\nd\ne\nf\nG\n"),
            ("a\nb\n", "a\nb\nc\n"),
        ] {
            let diff = similar::TextDiff::from_lines(old, new);
            let patch = diff.unified_diff().context_radius(1).to_string();
            assert_eq!(apply(old, &patch)?, new);
        }
        for bad in [
            "@@ -1 +2 @@\n-a\n+b\n",
            "@@ -1 +1 @@\n-wrong\n+b\n",
            "@@ -1 +1 @@\n-a\n+b",
            "@@ -1,2 +1 @@\n-a\n+b\n",
            "@@ -1 +1 @@\n-a\n+b\n@@ -1 +1 @@\n-a\n+c\n",
        ] {
            assert!(apply("a\n", bad).is_err());
        }
        Ok(())
    }
}
