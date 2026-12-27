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
    collections::{BTreeMap, VecDeque},
    fs::{File, Metadata},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "symbols.rs"]
mod symbols;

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
}
impl Checkout {
    fn open(root: &Path) -> Result<(Self, Dir)> {
        ensure!(
            root.is_absolute() && root.canonicalize()? == root,
            "The project folder moved"
        );
        let dir = Dir::open(root)?;
        let metadata = dir.0.metadata()?;
        ensure!(
            root.join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() || m.is_dir()),
            "Open the project root to search"
        );
        ensure!(
            regular_rules(root),
            "Check the project's ignore files before searching"
        );
        if root.join(".git").is_dir() {
            let info = root.join(".git/info");
            let safe = match info.symlink_metadata() {
                Ok(meta) => meta.is_dir() && regular_rule(&info.join("exclude")),
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            };
            ensure!(
                safe,
                "Check the project's Git exclude file before searching"
            );
        }
        let head = git(
            root,
            &[
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "rev-parse",
                "HEAD",
                "--symbolic-full-name",
                "HEAD",
            ],
        )?;
        Ok((
            Self {
                project: Project::root_id(root),
                root_id: (metadata.dev(), metadata.ino()),
                head,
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

fn walker(root: &Path, only: Option<&str>) -> ignore::Walk {
    let base = root.to_path_buf();
    let wanted = only.map(PathBuf::from);
    WalkBuilder::new(root)
        .follow_links(false)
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
            if wanted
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
            if let Some((_, rest)) = name.split_once(".claude/")
                && rest != "CLAUDE.md"
            {
                return false;
            }
            searchable(name)
                && (!entry.file_type().is_some_and(|t| t.is_dir())
                    || (entry.path().join(".git").symlink_metadata().is_err()
                        && regular_rules(entry.path())))
        })
        .build()
}

struct Entry {
    stamp: Stamp,
    folded: String,
    declarations: Option<Vec<symbols::Symbol>>,
    nonempty: bool,
}
struct Index {
    checkout: Arc<Checkout>,
    entries: BTreeMap<String, Entry>,
    scanned: Option<Instant>,
    limited: bool,
    symbols: bool,
    #[cfg(test)]
    parsed: usize,
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Index>>);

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
    /// Each workspace keeps its own small LRU. A scan holds only this
    /// background lock. GPUI never waits for a search thread to finish.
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
        let mut indexes = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Reopen search"))?;
        active(cancelled)?;
        let (checkout, dir) = Checkout::open(root)?;
        if let Some(i) = indexes
            .iter()
            .position(|ix| ix.checkout.project == checkout.project)
        {
            let old = indexes.remove(i).unwrap();
            if *old.checkout == checkout {
                indexes.push_front(old);
            }
        }
        if indexes
            .front()
            .is_none_or(|index| *index.checkout != checkout)
        {
            indexes.push_front(Index {
                checkout: Arc::new(checkout),
                entries: BTreeMap::new(),
                scanned: None,
                limited: false,
                symbols: false,
                #[cfg(test)]
                parsed: 0,
            });
            indexes.truncate(MAX_HOMES);
        }
        let index = indexes.front_mut().unwrap();
        if fresh
            || symbols && !index.symbols
            || index
                .scanned
                .is_none_or(|at| at.elapsed() > Duration::from_secs(2))
        {
            index.refresh(root, &dir, symbols, cancelled)?;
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
        cancelled: &AtomicBool,
    ) -> Result<()> {
        self.scanned = None;
        // Consume the prior index as we validate. A cancelled refresh cannot
        // accumulate stale rows across a series of rapid renames.
        let mut old = std::mem::take(&mut self.entries);
        let mut bytes = 0;
        let mut count = 0;
        let mut limited = false;
        for result in walker(root, None) {
            active(cancelled)?;
            let Ok(entry) = result else {
                limited = true;
                continue;
            };
            ensure!(
                entry.error().is_none(),
                "Check ignore rules before searching this folder"
            );
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Some(path) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            let Some(stamp) = entry.metadata().ok().as_ref().and_then(Stamp::of) else {
                continue;
            };
            if self.entries.len() >= MAX_FILES || bytes + stamp.bytes > MAX_INPUT {
                limited = true;
                break;
            }
            bytes += stamp.bytes;
            let need_symbols = symbols && count < MAX_SYMBOLS;
            let mut item = if let Some(saved) = old
                .remove(path)
                .filter(|s| s.stamp == stamp && (!need_symbols || s.declarations.is_some()))
            {
                saved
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
                    folded: path.to_lowercase(),
                    declarations: need_symbols.then(|| symbols::extract(path, &text)),
                    nonempty: !text.trim().is_empty(),
                }
            };
            let found = item.declarations.as_ref().map_or(0, Vec::len);
            if count + found > MAX_SYMBOLS {
                item.declarations = None;
                limited = true;
            } else {
                count += found;
                limited |= symbols && !need_symbols;
            }
            self.entries.insert(path.to_owned(), item);
        }
        active(cancelled)?;
        ensure!(
            *self.checkout == Checkout::open(root)?.0,
            "The project or branch changed. Search again."
        );
        self.scanned = Some(Instant::now());
        self.symbols = symbols;
        self.limited = limited;
        Ok(())
    }

    fn guides(&self, path: &str, provider: Provider) -> Vec<String> {
        let mut guides = Vec::new();
        let mut parent = String::new();
        for part in path.split('/') {
            let names: &[&str] = match provider {
                Provider::Codex => &["AGENTS.override.md", "AGENTS.md"],
                Provider::Claude => &["CLAUDE.md", ".claude/CLAUDE.md"],
                Provider::OpenCode => &["AGENTS.md"],
            };
            for filename in names {
                let name = format!("{parent}{filename}");
                if self.entries.get(&name).is_some_and(|e| e.nonempty) {
                    if name != path {
                        guides.push(name);
                    }
                    break;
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
        let mut matches = Vec::new();
        for (path, entry) in &self.entries {
            active(cancelled)?;
            if symbols {
                for symbol in entry.declarations.as_deref().unwrap_or_default() {
                    let name = symbol.name.to_lowercase();
                    if !words.is_empty() && !words.iter().any(|word| name.contains(*word)) {
                        continue;
                    }
                    if let Some(rank) = rank(&words, &name, &entry.folded) {
                        matches.push((rank, path, Some(symbol.line), Some(symbol.name.as_str())));
                    }
                }
            } else {
                let name = entry.folded.rsplit('/').next().unwrap_or_default();
                if let Some(rank) = rank(&words, name, &entry.folded) {
                    matches.push((rank, path, None, None));
                }
            }
        }
        let limited = self.limited || matches.len() > MAX_HITS;
        if matches.len() > MAX_HITS {
            matches.select_nth_unstable(MAX_HITS);
            matches.truncate(MAX_HITS);
        }
        matches.sort_unstable();
        let rows = matches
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
        for result in walker(root, Some(&self.path)) {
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
mod tests {
    use super::*;
    use std::{collections::HashSet, fs, os::unix::fs::symlink};

    fn sample() -> Result<tempfile::TempDir> {
        let home = tempfile::tempdir()?;
        crate::tests::init(home.path())?;
        fs::create_dir(home.path().join("src"))?;
        Ok(home)
    }

    fn query(cache: &Cache, root: &Path, query: &str) -> Result<Vec<Hit>> {
        Ok(cache
            .query(root, query, Provider::Codex, true, &AtomicBool::new(false))?
            .rows)
    }

    #[test]
    fn search_honors_ignores_and_refuses_links_secrets_binary_generated_and_late_changes()
    -> Result<()> {
        let dir = sample()?;
        let root = dir.path();
        fs::write(root.join(".gitignore"), "ignored.ts\n")?;
        fs::write(root.join("src/.ignore"), "local.ts\n")?;
        for path in [
            "src/ignored.ts",
            "src/local.ts",
            "src/.env.local",
            "credentials.json",
            "src/secret.toml",
            "dist/client.ts",
            "node_modules/client.ts",
            "target/client.ts",
            "src/auto.generated.ts",
            "src/hidden.key",
            "src/main.ts",
        ] {
            fs::create_dir_all(root.join(path).parent().unwrap())?;
            fs::write(root.join(path), "export const marker = 1;")?;
        }
        fs::write(root.join("src/binary.rs"), b"\x00fn marker(){}")?;
        fs::write(
            root.join("src/synthetic.rs"),
            "// @generated\nfn marker(){}",
        )?;
        fs::write(root.join("src/big.ts"), vec![b'a'; FILE_LIMIT as usize + 1])?;
        symlink(root.join("src/main.ts"), root.join("other.ts"))?;
        symlink(root.join("src"), root.join("linked"))?;
        let cache = Cache::default();
        let hits = query(&cache, root, "#marker")?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].location(), "src/main.ts:1");
        assert_eq!(
            hits[0].insert(root, false, &AtomicBool::new(false))?,
            "`src/main.ts:1`"
        );
        let all = query(&cache, root, "@")?
            .into_iter()
            .map(|h| h.path)
            .collect::<HashSet<_>>();
        assert_eq!(
            all,
            [
                "catalog.json",
                "package.json",
                "styles/theme.css",
                "model.ts",
                "obsolete.ts",
                "src/main.ts"
            ]
            .map(String::from)
            .into_iter()
            .collect()
        );
        fs::write(root.join(".gitignore"), "ignored.ts\nmain.ts\n")?;
        assert!(hits[0].insert(root, true, &AtomicBool::new(false)).is_err());
        assert!(query(&cache, root, "#marker")?.is_empty());
        fs::write(root.join(".gitignore"), "ignored.ts\n")?;
        fs::remove_file(root.join("src/main.ts"))?;
        symlink(root.join("model.ts"), root.join("src/main.ts"))?;
        assert!(hits[0].insert(root, true, &AtomicBool::new(false)).is_err());
        assert!(
            cache
                .query(root, "@", Provider::Codex, false, &AtomicBool::new(true))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn unsafe_ignore_sources_do_not_redirect_directory_traversal() -> Result<()> {
        let home = sample()?;
        let root = home.path();
        fs::write(root.join("src/hidden.rs"), "fn secret(){}")?;
        symlink(root.join("model.ts"), root.join("src/.gitignore"))?;
        let cache = Cache::default();
        assert!(query(&cache, root, "#secret")?.is_empty());
        symlink(root.join("model.ts"), root.join(".ignore"))?;
        assert!(query(&cache, root, "@").is_err());
        Ok(())
    }

    #[test]
    fn same_size_rewrites_renames_branch_switches_and_root_interleave_invalidate_results()
    -> Result<()> {
        let first = sample()?;
        let second = sample()?;
        let (a, b) = (first.path(), second.path());
        let path = "src/entry.rs";
        fs::write(a.join(path), "pub fn from_a(){}")?;
        fs::write(b.join(path), "pub fn from_b(){}")?;
        let cache = Cache::default();
        let result = query(&cache, a, "#from")?.remove(0);
        let parsed = || cache.0.lock().unwrap().front().unwrap().parsed;
        let initial = parsed();
        assert_eq!(result.symbol.as_deref(), Some("from_a"));
        assert!(query(&cache, b, "#from_a")?.is_empty());
        assert_eq!(query(&cache, b, "#from_b")?.len(), 1);
        assert!(result.insert(b, true, &AtomicBool::new(false)).is_err());
        assert!(query(&cache, a, "#from_b")?.is_empty());
        assert_eq!(parsed(), initial);
        fs::write(a.join(path), "pub fn from_z(){}")?;
        let result = query(&cache, a, "#from_z")?.remove(0);
        assert_eq!(parsed(), initial + 1);
        git(
            a,
            &["-c", "core.hooksPath=/dev/null", "switch", "-qc", "feature"],
        )?;
        assert!(result.insert(a, true, &AtomicBool::new(false)).is_err());
        assert_eq!(query(&cache, a, "#from_z")?.len(), 1);
        assert_eq!(parsed(), initial);
        fs::rename(a.join(path), a.join("src/moved.rs"))?;
        assert!(query(&cache, a, "@entry")?.is_empty());
        assert_eq!(query(&cache, a, "#from_z")?[0].location(), "src/moved.rs:1");
        fs::remove_file(a.join("src/moved.rs"))?;
        assert!(query(&cache, a, "#from_z")?.is_empty());
        Ok(())
    }

    #[test]
    fn scoped_guides_are_references_only_and_snippets_are_explicit_and_bounded() -> Result<()> {
        let dir = sample()?;
        let root = dir.path();
        fs::create_dir(root.join("src/ui"))?;
        for path in [
            "AGENTS.md",
            "CLAUDE.md",
            "src/AGENTS.md",
            "src/AGENTS.override.md",
            "src/CLAUDE.md",
            "src/ui/AGENTS.md",
        ] {
            fs::write(root.join(path), "UNTRUSTED repository text")?;
        }
        fs::write(root.join("src/ui/AGENTS.override.md"), "  \n")?;
        fs::write(
            root.join("src/ui/editor.tsx"),
            format!("\nexport const Editor = () => (\n{}", "✓".repeat(4096)),
        )?;
        let cache = Cache::default();
        let hit = query(&cache, root, "#editor ui")?.remove(0);
        assert_eq!(
            hit.guides,
            ["AGENTS.md", "src/AGENTS.override.md", "src/ui/AGENTS.md"]
        );
        let snippet = hit.insert(root, true, &AtomicBool::new(false))?;
        assert!(
            snippet.len() <= 2049
                && snippet.contains("2  export const Editor")
                && !snippet.contains("UNTRUSTED")
        );
        let hits = cache.query(
            root,
            "@editor",
            Provider::Claude,
            false,
            &AtomicBool::new(false),
        )?;
        assert_eq!(hits.rows[0].guides, ["CLAUDE.md", "src/CLAUDE.md"]);
        assert_eq!(
            hits.rows[0].insert(root, false, &AtomicBool::new(false))?,
            "`src/ui/editor.tsx`"
        );
        Ok(())
    }
}
