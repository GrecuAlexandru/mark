//! On-demand, checkout-local file and declaration search. The cache holds
//! names, locations and filesystem stamps, never source text or credentials.
//! Like Codex file-search, use one ignore-aware walk per session and rank
//! a bounded list. Unlike provider discovery this runs entirely in Mark.
use super::{Project, git};
use crate::{
    harness::Provider,
    snapshot::{Dir, allowed},
};
use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use std::{
    collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque},
    ffi::OsStr,
    fs::{File, Metadata},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "symbols.rs"]
mod symbols;
mod watch;

#[cfg(all(test, feature = "ui-tests"))]
mod bench;

const FILE_LIMIT: u64 = 512 * 1024;
const MAX_INPUT: u64 = 128 * 1024 * 1024;
const MAX_FILES: usize = 25_000;
const MAX_SYMBOLS: usize = 80_000;
const MAX_HITS: usize = 60;
const MAX_HOMES: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Checkout {
    project: String,
    root_id: (u64, u64),
    head: Vec<u8>,
    git_info: PathBuf,
}
impl Checkout {
    fn open(root: &Path) -> Result<(Self, Dir)> {
        ensure!(
            root.is_absolute() && root.canonicalize()? == root,
            "The project folder moved"
        );
        let dir = Dir::open(root)?;
        let metadata = dir.0.metadata()?;
        let dot_git = root.join(".git");
        let git_meta = dot_git
            .symlink_metadata()
            .context("Open the project root to search")?;
        ensure!(
            git_meta.is_dir() || Stamp::of(&git_meta).is_some(),
            "Open the project root to search"
        );
        ensure!(
            regular_rules(root),
            "Check the project's ignore files before searching"
        );
        // Linked worktrees and separate Git directories share excludes outside
        // the worktree. Resolve even relative gitdir pointers with Git itself.
        let common = if git_meta.is_dir() {
            dot_git
        } else {
            let raw = git(
                root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let path = PathBuf::from(OsStr::from_bytes(raw.strip_suffix(b"\n").unwrap_or(&raw)));
            ensure!(
                path.is_absolute() && path.canonicalize()? == path,
                "Check the project's Git directory before searching"
            );
            path
        };
        let git_info = common.join("info");
        let safe = match git_info.symlink_metadata() {
            Ok(meta) => meta.is_dir() && regular_rule(&git_info.join("exclude")),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        ensure!(
            safe,
            "Check the project's Git exclude file before searching"
        );
        // The ref name matters even when two branches point at the same commit.
        let head = git(root, &["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])?;
        Ok((
            Self {
                project: Project::root_id(root),
                root_id: (metadata.dev(), metadata.ino()),
                head,
                git_info,
            },
            dir,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stamp {
    dev: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn of(meta: &Metadata) -> Option<Self> {
        (meta.is_file() && meta.nlink() == 1 && meta.len() <= FILE_LIMIT).then(|| Self {
            dev: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// A pinned directory for each ancestor prevents a renamed parent or link
/// from redirecting a source read outside the checkout.
fn read(dir: &Dir, path: &str, stamp: Stamp) -> Option<String> {
    let parent = dir.parent(path, false).ok()??;
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(parent.at(path.rsplit('/').next()?))
        .ok()?;
    if Stamp::of(&file.metadata().ok()?)? != stamp {
        return None;
    }
    let mut text = String::new();
    file.by_ref()
        .take(FILE_LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 != stamp.bytes
        || Stamp::of(&file.metadata().ok()?)? != stamp
        || text.contains('\0')
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))
        || text.contains("PRIVATE KEY-----")
        || text
            .lines()
            .take(4)
            .any(|l| l.contains("@generated") || l.contains("DO NOT EDIT"))
    {
        return None;
    }
    Some(text)
}

// WalkBuilder reads ignore files as part of directory entry. Exclude an
// unsafe directory before it can read a linked, oversized or blocking file.
fn regular_rule(path: &Path) -> bool {
    match path.symlink_metadata() {
        Ok(meta) => Stamp::of(&meta).is_some(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

fn regular_rules(dir: &Path) -> bool {
    regular_rule(&dir.join(".gitignore")) && regular_rule(&dir.join(".ignore"))
}

fn searchable(path: &str) -> bool {
    if path.len() > 1024 || !allowed(path) || path.contains('`') {
        return false;
    }
    let Some(name) = path.rsplit('/').next() else {
        return false;
    };
    if name.starts_with('.') && name != ".claude" {
        return false;
    }
    let name = name.to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "vendor"
            | "build"
            | "generated"
            | "__generated__"
            | "__pycache__"
            | "venv"
            | "tmp"
            | "cache"
            | "coverage"
            | "artifacts"
            | "private"
            | "claude.local.md"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "cargo.lock"
    ) && !name.contains(".generated.")
        && !name.contains(".min.")
        && !matches!(
            name.rsplit_once('.').map(|(_, ext)| ext),
            Some(
                "sqlite"
                    | "db"
                    | "map"
                    | "png"
                    | "webp"
                    | "jpg"
                    | "jpeg"
                    | "ico"
                    | "gif"
                    | "woff"
                    | "woff2"
                    | "zip"
                    | "pdf"
                    | "wasm"
            )
        )
}

fn walker(root: &Path, git_info: &Path, only: Option<&str>) -> Result<ignore::Walk> {
    let base = root.to_path_buf();
    let metadata = git_info.parent().map(Path::to_owned);
    let wanted = only.map(PathBuf::from);
    let mut walk = WalkBuilder::new(root);
    // Keep ignored paths anchored at the project, even when the process cwd
    // is in another checkout. Register these in increasing priority so
    // .gitignore still overrides info/exclude, which overrides global rules.
    walk.current_dir(root).git_global(false).git_exclude(false);
    for path in [
        ignore::gitignore::gitconfig_excludes_path(),
        Some(git_info.join("exclude")),
    ]
    .into_iter()
    .flatten()
    .filter(|path| path.is_file())
    {
        ensure!(
            walk.add_ignore(path).is_none(),
            "Check ignore rules before searching this folder"
        );
    }
    walk.follow_links(false)
        .hidden(false)
        .parents(false)
        .max_depth(Some(48))
        .max_filesize(Some(FILE_LIMIT))
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let Ok(path) = entry.path().strip_prefix(&base) else {
                return false;
            };
            if metadata.as_deref() == Some(entry.path())
                || wanted
                    .as_ref()
                    .is_some_and(|target| !target.starts_with(path))
                || entry
                    .file_type()
                    .is_none_or(|t| t.is_symlink() || (!t.is_file() && !t.is_dir()))
            {
                return false;
            }
            let Some(name) = path.to_str() else {
                return false;
            };
            if path.ends_with(".claude") && !entry.file_type().is_some_and(|t| t.is_dir()) {
                return false;
            }
            if path.parent().is_some_and(|p| p.ends_with(".claude"))
                && !(entry.file_type().is_some_and(|t| t.is_file())
                    && (path.ends_with("CLAUDE.md") || name == ".claude/AGENTS.md"))
            {
                return false;
            }
            searchable(name)
                && (!entry.file_type().is_some_and(|t| t.is_dir())
                    || (entry
                        .path()
                        .join(".git")
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        && regular_rules(entry.path())))
        });
    Ok(walk.build())
}

struct Declaration {
    name: String,
    line: usize,
    folded: String,
}

impl From<symbols::Symbol> for Declaration {
    fn from(symbol: symbols::Symbol) -> Self {
        Self {
            folded: symbol.name.to_lowercase(),
            name: symbol.name,
            line: symbol.line,
        }
    }
}

#[derive(Clone)]
struct Entry {
    stamp: Stamp,
    folded: Arc<str>,
    declarations: Option<Arc<[Declaration]>>,
    nonempty: bool,
}
struct Index {
    checkout: Arc<Checkout>,
    entries: BTreeMap<String, Entry>,
    claude_local: BTreeSet<String>,
    scanned: Option<Instant>,
    limited: bool,
    symbols: bool,
    monitor: Option<watch::Watch>,
    #[cfg(test)]
    parsed: usize,
}

struct Slot {
    root: PathBuf,
    index: Mutex<Option<Index>>,
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Arc<Slot>>>);

#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub path: String,
    pub symbol: Option<String>,
    pub line: Option<usize>,
    pub guides: Vec<String>,
    checkout: Arc<Checkout>,
    stamp: Stamp,
}
#[derive(Default)]
pub(crate) struct Results {
    pub rows: Vec<Hit>,
    pub limited: bool,
}
fn active(cancelled: &AtomicBool) -> Result<()> {
    ensure!(!cancelled.load(Ordering::Acquire), "Search cancelled");
    Ok(())
}

impl Cache {
    /// Keep the LRU lock out of Git, directory walks, and symbol parsing.
    /// Switching roots can proceed while an earlier scan notices cancellation.
    fn slot(&self, root: &Path) -> Result<Arc<Slot>> {
        let mut slots = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Reopen search"))?;
        let slot = if let Some(pos) = slots.iter().position(|s| s.root == root) {
            slots.remove(pos).unwrap()
        } else {
            Arc::new(Slot {
                root: root.into(),
                index: Mutex::new(None),
            })
        };
        slots.push_front(slot.clone());
        // Free a large old generation and its watcher outside the LRU lock.
        let evicted = slots.remove(MAX_HOMES);
        drop(slots);
        drop(evicted);
        Ok(slot)
    }

    pub fn query(
        &self,
        root: &Path,
        input: &str,
        provider: Provider,
        fresh: bool,
        cancelled: &AtomicBool,
    ) -> Result<Results> {
        let symbols = input.starts_with('#');
        ensure!(symbols || input.starts_with('@'), "Choose a search scope");
        ensure!(input.len() <= 256, "Shorten the search to 256 bytes");
        active(cancelled)?;
        let slot = self.slot(root)?;
        let mut saved = slot
            .index
            .lock()
            .map_err(|_| anyhow::anyhow!("Reopen search"))?;
        active(cancelled)?;
        let (checkout, dir) = Checkout::open(root)?;
        active(cancelled)?;
        if saved
            .as_ref()
            .is_none_or(|index| *index.checkout != checkout)
        {
            *saved = Some(Index {
                checkout: Arc::new(checkout),
                entries: BTreeMap::new(),
                claude_local: BTreeSet::new(),
                scanned: None,
                limited: false,
                symbols: false,
                monitor: None,
                #[cfg(test)]
                parsed: 0,
            });
        }
        let index = saved.as_mut().unwrap();
        if fresh
            || symbols && !index.symbols
            || index.monitor.as_ref().is_none_or(watch::Watch::changed)
            || index
                .scanned
                .is_none_or(|at| at.elapsed() > Duration::from_secs(2))
        {
            index.refresh(root, &dir, symbols, || active(cancelled))?;
        }
        index.find(&input[1..], symbols, provider, cancelled)
    }
}

impl Index {
    fn refresh(
        &mut self,
        root: &Path,
        dir: &Dir,
        symbols: bool,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        check()?;
        self.scanned = None;
        // Build a bounded replacement and share unchanged declarations with
        // the last completed scan. On cancellation drop only the replacement.
        // The missing timestamp forces revalidation before any further use.
        let mut next = BTreeMap::new();
        let mut claude_local = BTreeSet::new();
        let mut monitor = watch::Watch::open(root, &self.checkout.git_info);
        let symbols = symbols || self.symbols;
        let mut bytes = 0;
        let mut count = 0;
        let mut limited = false;
        for result in walker(root, &self.checkout.git_info, None)? {
            check()?;
            let Ok(entry) = result else {
                limited = true;
                continue;
            };
            ensure!(
                entry.error().is_none(),
                "Check ignore rules before searching this folder"
            );
            if entry.file_type().is_some_and(|t| t.is_dir()) {
                // Private Claude instructions suppress AGENTS fallback. Only
                // check for a regular file. Never read or list its content.
                if entry
                    .path()
                    .join("CLAUDE.local.md")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
                    && let Some(path) = entry.path().strip_prefix(root).ok().and_then(Path::to_str)
                {
                    if claude_local.len() >= MAX_FILES {
                        limited = true;
                        break;
                    }
                    claude_local.insert(path.to_owned());
                }
                if entry.depth() != 0
                    && let Some(watch) = &mut monitor
                    && !watch.add(entry.path())
                {
                    // Fail closed to a fresh scan for each query when the
                    // platform or the directory count prevents full coverage.
                    monitor = None;
                }
                continue;
            }
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(path) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            let Some(stamp) = entry.metadata().ok().as_ref().and_then(Stamp::of) else {
                continue;
            };
            if next.len() >= MAX_FILES || bytes + stamp.bytes > MAX_INPUT {
                limited = true;
                break;
            }
            bytes += stamp.bytes;
            let need_symbols = symbols && count < MAX_SYMBOLS;
            let mut item = if let Some(saved) = self
                .entries
                .get(path)
                .filter(|s| s.stamp == stamp && (!need_symbols || s.declarations.is_some()))
            {
                saved.clone()
            } else {
                let Some(text) = read(dir, path, stamp) else {
                    continue;
                };
                #[cfg(test)]
                {
                    self.parsed += 1;
                }
                Entry {
                    stamp,
                    folded: path.to_lowercase().into(),
                    declarations: need_symbols.then(|| {
                        symbols::extract(path, &text)
                            .into_iter()
                            .map(Declaration::from)
                            .collect()
                    }),
                    nonempty: !text.trim().is_empty(),
                }
            };
            let found = item.declarations.as_ref().map_or(0, |v| v.len());
            if count + found > MAX_SYMBOLS {
                item.declarations = None;
                limited = true;
            } else {
                count += found;
                limited |= symbols && !need_symbols;
            }
            next.insert(path.to_owned(), item);
        }
        check()?;
        ensure!(
            *self.checkout == Checkout::open(root)?.0,
            "The project or branch changed. Search again."
        );
        check()?;
        self.entries = next;
        self.claude_local = claude_local;
        self.monitor = monitor;
        self.scanned = Some(Instant::now());
        self.symbols = symbols;
        self.limited = limited;
        Ok(())
    }

    fn guides(&self, path: &str, provider: Provider) -> Vec<String> {
        let mut guides = Vec::new();
        let mut parent = String::new();
        // These are discoverable, project-local guidance paths. Never import
        // their contents or assume a provider loaded every suggested file.
        let mut claude_fallback = false;
        for part in path.split('/') {
            let mut add = |filename: &str| {
                let name = format!("{parent}{filename}");
                let found = self.entries.get(&name).is_some_and(|e| e.nonempty);
                if found && name != path && guides.last() != Some(&name) {
                    guides.push(name);
                }
                found
            };
            match provider {
                Provider::Codex => {
                    if !add("AGENTS.override.md") {
                        add("AGENTS.md");
                    }
                }
                Provider::Claude => {
                    let primary = add("CLAUDE.md");
                    let alternate = add(".claude/CLAUDE.md");
                    let local = self.claude_local.contains(parent.trim_end_matches('/'));
                    let fallback = !primary && !alternate && !local;
                    if parent.is_empty() {
                        claude_fallback = fallback;
                    }
                    if claude_fallback && fallback {
                        add("AGENTS.md");
                        if parent.is_empty() {
                            add(".claude/AGENTS.md");
                        }
                    }
                }
                Provider::OpenCode => {
                    if !add("AGENTS.md") {
                        add("CLAUDE.md");
                    }
                }
            }
            parent.push_str(part);
            parent.push('/');
        }
        guides
    }

    fn find(
        &self,
        query: &str,
        symbols: bool,
        provider: Provider,
        cancelled: &AtomicBool,
    ) -> Result<Results> {
        let normalized = query.trim().to_lowercase();
        let words = normalized.split_whitespace().collect::<Vec<_>>();
        let mut matches = BinaryHeap::with_capacity(MAX_HITS);
        let mut limited = self.limited;
        for (path, entry) in &self.entries {
            active(cancelled)?;
            if symbols {
                for symbol in entry.declarations.as_deref().unwrap_or_default() {
                    let name = &symbol.folded;
                    if !words.is_empty() && !words.iter().any(|word| name.contains(*word)) {
                        continue;
                    }
                    if let Some(rank) = rank(&words, name, &entry.folded) {
                        limited |= keep_best(
                            &mut matches,
                            (rank, path, Some(symbol.line), Some(symbol.name.as_str())),
                        );
                    }
                }
            } else {
                let name = entry.folded.rsplit('/').next().unwrap_or_default();
                if let Some(rank) = rank(&words, name, &entry.folded) {
                    limited |= keep_best(&mut matches, (rank, path, None, None));
                }
            }
        }
        active(cancelled)?;
        let rows = matches
            .into_sorted_vec()
            .into_iter()
            .map(|(_, path, line, symbol)| Hit {
                path: path.clone(),
                line,
                symbol: symbol.map(str::to_owned),
                guides: self.guides(path, provider),
                stamp: self.entries[path].stamp,
                checkout: self.checkout.clone(),
            })
            .collect();
        Ok(Results { rows, limited })
    }
}

/// Return true when the query had more hits than the palette can display.
fn keep_best<T: Ord>(matches: &mut BinaryHeap<T>, hit: T) -> bool {
    if matches.len() < MAX_HITS {
        matches.push(hit);
        return false;
    }
    if let Some(mut worst) = matches.peek_mut()
        && hit < *worst
    {
        *worst = hit;
    }
    true
}

fn rank(words: &[&str], name: &str, path: &str) -> Option<(usize, usize)> {
    let mut rank = 0;
    for &word in words {
        rank += if name == word {
            0
        } else if name.starts_with(word) {
            1
        } else if name.contains(word) {
            2
        } else if path.contains(word) {
            3
        } else {
            return None;
        };
    }
    Some((rank, path.len()))
}

impl Hit {
    pub fn location(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }

    /// Recheck the checkout, ignore rules and the exact file identity again
    /// on selection. A snippet is read only after an explicit user gesture.
    pub fn insert(&self, root: &Path, excerpt: bool, cancelled: &AtomicBool) -> Result<String> {
        active(cancelled)?;
        let (checkout, dir) = Checkout::open(root)?;
        ensure!(
            *self.checkout == checkout,
            "The active checkout changed. Search again."
        );
        let mut tracked = false;
        for result in walker(root, &checkout.git_info, Some(&self.path))? {
            active(cancelled)?;
            let entry = result?;
            ensure!(
                entry.error().is_none(),
                "The ignore rules changed. Search again."
            );
            if entry.path() == root.join(&self.path) {
                tracked = Stamp::of(&entry.metadata()?) == Some(self.stamp);
                break;
            }
        }
        ensure!(
            tracked,
            "This file changed or is now ignored. Search again."
        );
        let text =
            read(&dir, &self.path, self.stamp).context("This file is no longer available")?;
        active(cancelled)?;
        ensure!(
            checkout == Checkout::open(root)?.0,
            "The checkout changed. Search again."
        );
        let mut output = format!("`{}`", self.location());
        if excerpt {
            let from = self.line.unwrap_or(1).saturating_sub(3);
            for (i, line) in text.lines().enumerate().skip(from).take(12) {
                let room = 2048usize.saturating_sub(output.len() + 16);
                if room == 0 {
                    break;
                }
                output.push_str(&format!(
                    "\n> {}  {}",
                    i + 1,
                    &line[..line.floor_char_boundary(line.len().min(room))]
                ));
                if line.len() > room {
                    break;
                }
            }
            output.push('\n');
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
