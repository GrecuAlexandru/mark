use super::*;
use std::{collections::HashSet, fs, os::unix::fs::symlink};

pub(super) fn sample() -> Result<tempfile::TempDir> {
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

pub(super) fn cancel_refresh(cache: &Cache, root: &Path, stop: usize) -> Result<()> {
    let slot = cache.slot(root)?;
    let mut saved = slot.index.lock().unwrap();
    let index = saved.as_mut().unwrap();
    let before = (index.entries.len(), index.parsed);
    let mut checks = 0;
    let interrupted = index.refresh(root, &Dir::open(root)?, true, || {
        checks += 1;
        ensure!(checks < stop, "Search cancelled");
        Ok(())
    });
    assert_eq!(interrupted.unwrap_err().to_string(), "Search cancelled");
    assert!(index.scanned.is_none());
    assert_eq!((index.entries.len(), index.parsed), before);
    Ok(())
}

#[test]
fn interrupted_scans_keep_unvisited_declarations_and_revalidate_before_reuse() -> Result<()> {
    let dir = sample()?;
    let root = dir.path();
    let cache = Cache::default();
    for n in 0..80 {
        fs::write(
            root.join(format!("src/entry{n}.rs")),
            format!("fn render_{n}() {{}}"),
        )?;
    }
    let hits = query(&cache, root, "#render_7")?;
    assert_eq!(hits[0].symbol.as_deref(), Some("render_7"));
    let slot = cache.slot(root)?;
    let stats = || {
        let saved = slot.index.lock().unwrap();
        let index = saved.as_ref().unwrap();
        (
            index.parsed,
            index.entries["src/entry79.rs"]
                .declarations
                .clone()
                .unwrap(),
        )
    };
    let (parsed, previous) = stats();
    for stop in [7, 25, 48, 12] {
        cancel_refresh(&cache, root, stop)?;
    }
    fs::write(root.join("src/entry7.rs"), "fn changed_7() {}")?;
    let hits = cache.query(
        root,
        "#changed",
        Provider::Codex,
        false,
        &AtomicBool::new(false),
    )?;
    assert_eq!(hits.rows[0].location(), "src/entry7.rs:1");
    let (after, current) = stats();
    assert_eq!(after, parsed + 1);
    assert!(Arc::ptr_eq(&previous, &current));
    Ok(())
}

#[test]
fn ranking_keeps_late_exact_matches_and_reports_truncation() -> Result<()> {
    let dir = sample()?;
    let root = dir.path();
    let functions = (0..MAX_HITS + 10)
        .map(|n| format!("fn renderer_{n}() {{}}\n"))
        .collect::<String>();
    fs::write(root.join("src/a.rs"), functions)?;
    fs::write(root.join("src/z.rs"), "fn render() {}")?;
    let cache = Cache::default();
    let hits = cache.query(
        root,
        "#RENDER",
        Provider::Codex,
        true,
        &AtomicBool::new(false),
    )?;
    assert!(hits.limited);
    assert_eq!(hits.rows.len(), MAX_HITS);
    assert_eq!(hits.rows[0].location(), "src/z.rs:1");
    assert_eq!(hits.rows[MAX_HITS - 1].line, Some(MAX_HITS - 1));
    Ok(())
}

#[test]
fn warm_queries_notice_nested_changes_excludes_and_same_commit_branch_renames() -> Result<()> {
    let home = sample()?;
    let root = home.path();
    let cache = Cache::default();
    let active = AtomicBool::new(false);
    let search = |q: &str| cache.query(root, q, Provider::Codex, false, &active);
    let wait_for_change = || -> Result<()> {
        let slot = cache.slot(root)?;
        let saved = slot.index.lock().unwrap();
        if let Some(watch) = &saved.as_ref().unwrap().monitor {
            let start = Instant::now();
            while !watch.changed() {
                ensure!(
                    start.elapsed() < Duration::from_secs(2),
                    "No file notification"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // An unsupported watcher falls back to a walk on every query.
        Ok(())
    };
    fs::write(root.join("src/old.rs"), "fn edit_before() {}")?;
    let original = search("#edit_before")?.rows.remove(0);
    fs::write(root.join("src/old.rs"), "fn edit_second() {}")?;
    wait_for_change()?;
    assert_eq!(search("#edit_second")?.rows.len(), 1);
    assert!(original.insert(root, true, &active).is_err());
    fs::rename(root.join("src/old.rs"), root.join("src/moved.rs"))?;
    wait_for_change()?;
    assert_eq!(search("#edit_second")?.rows[0].path, "src/moved.rs");
    fs::write(root.join("src/AGENTS.md"), "Use this directory")?;
    wait_for_change()?;
    let hit = search("#edit_second")?.rows.remove(0);
    assert_eq!(hit.guides, ["src/AGENTS.md"]);
    git(root, &["branch", "-m", "renamed"])?;
    assert!(hit.insert(root, true, &active).is_err());
    let updated = search("#edit_second")?.rows.remove(0);
    assert_ne!(hit.checkout, updated.checkout);
    fs::write(root.join(".git/info/exclude"), "/src/moved.rs\n")?;
    wait_for_change()?;
    assert!(search("#edit_second")?.rows.is_empty());
    assert!(updated.insert(root, false, &active).is_err());
    Ok(())
}

#[test]
fn independent_project_slots_obey_lru_capacity() -> Result<()> {
    let cache = Cache::default();
    let home = sample()?;
    let second = sample()?;
    let first = cache.slot(home.path())?;
    let held = first.index.lock().unwrap();
    assert_eq!(query(&cache, second.path(), "@model")?.len(), 1);
    let second_slot = Arc::downgrade(&cache.slot(second.path())?);
    assert!(Arc::ptr_eq(&first, &cache.slot(home.path())?));
    drop(held);
    for n in 0..MAX_HOMES - 1 {
        cache.slot(&home.path().join(format!("another-{n}")))?;
    }
    assert!(second_slot.upgrade().is_none());
    assert!(Arc::ptr_eq(&first, &cache.slot(home.path())?));
    assert_eq!(cache.0.lock().unwrap().len(), MAX_HOMES);
    Ok(())
}

#[test]
fn guidance_fallbacks_are_scope_specific_and_do_not_list_private_settings() -> Result<()> {
    let home = sample()?;
    let root = home.path();
    let cache = Cache::default();
    let active = AtomicBool::new(false);
    fs::create_dir(root.join(".claude"))?;
    fs::create_dir(root.join("src/ui"))?;
    for file in [
        "AGENTS.md",
        ".claude/AGENTS.md",
        "src/AGENTS.md",
        "src/ui/CLAUDE.md",
    ] {
        fs::write(root.join(file), "project")?;
    }
    fs::write(root.join(".claude/settings.json"), "{}")?;
    fs::write(root.join("src/ui/card.tsx"), "export const Card = 1")?;
    let refs = |provider| -> Result<_> {
        let hit = cache
            .query(root, "#card", provider, true, &active)?
            .rows
            .remove(0);
        assert_eq!(hit.insert(root, false, &active)?, "`src/ui/card.tsx:1`");
        Ok(hit.guides)
    };
    assert_eq!(refs(Provider::Codex)?, ["AGENTS.md", "src/AGENTS.md"]);
    assert_eq!(
        refs(Provider::Claude)?,
        [
            "AGENTS.md",
            ".claude/AGENTS.md",
            "src/AGENTS.md",
            "src/ui/CLAUDE.md"
        ]
    );
    assert_eq!(
        refs(Provider::OpenCode)?,
        ["AGENTS.md", "src/AGENTS.md", "src/ui/CLAUDE.md"]
    );
    fs::write(root.join("CLAUDE.local.md"), "# confidential")?;
    assert_eq!(refs(Provider::Claude)?, ["src/ui/CLAUDE.md"]);
    fs::write(root.join(".claude/CLAUDE.md"), "public")?;
    assert_eq!(
        refs(Provider::Claude)?,
        [".claude/CLAUDE.md", "src/ui/CLAUDE.md"]
    );
    assert!(query(&cache, root, "@settings")?.is_empty());
    assert!(query(&cache, root, "@local")?.is_empty());
    assert!(query(&cache, root, "#confidential")?.is_empty());
    Ok(())
}

#[test]
fn search_honors_ignores_and_refuses_links_secrets_binary_generated_and_late_changes() -> Result<()>
{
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
fn relative_git_directory_honors_shared_excludes_and_refuses_linked_rules() -> Result<()> {
    let home = sample()?;
    let root = home.path();
    let cache = Cache::default();
    fs::rename(root.join(".git"), root.join("repository-meta"))?;
    fs::write(root.join(".git"), "gitdir: repository-meta\n")?;
    let exclude = root.join("repository-meta/info/exclude");
    fs::write(&exclude, "/src/*.rs\n")?;
    fs::write(root.join(".gitignore"), "!/src/main.rs\n")?;
    fs::write(root.join("src/main.rs"), "fn allowed_entry() {}")?;
    fs::write(root.join("src/local.rs"), "fn hidden_entry() {}")?;
    let hits = query(&cache, root, "#entry")?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/main.rs");
    assert!(query(&cache, root, "@repository-meta")?.is_empty());
    fs::remove_file(&exclude)?;
    symlink(root.join("model.ts"), &exclude)?;
    assert!(query(&cache, root, "#entry").is_err());
    assert!(hits[0].insert(root, true, &AtomicBool::new(false)).is_err());
    Ok(())
}

#[test]
fn same_size_rewrites_renames_branch_switches_and_root_interleave_invalidate_results() -> Result<()>
{
    let first = sample()?;
    let second = sample()?;
    let (a, b) = (first.path(), second.path());
    let path = "src/entry.rs";
    fs::write(a.join(path), "pub fn from_a(){}")?;
    fs::write(b.join(path), "pub fn from_b(){}")?;
    let cache = Cache::default();
    let result = query(&cache, a, "#from")?.remove(0);
    let parsed = || {
        cache
            .slot(a)
            .unwrap()
            .index
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .parsed
    };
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
