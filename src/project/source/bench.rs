//! Release timings for a disposable project with mixed-language declarations.
use super::*;
use crate::ui::bench::{BATCH, report};
use std::fs;

#[test]
#[ignore = "prints timings"]
fn bench_project_search() -> Result<()> {
    let _batch = BATCH.lock().unwrap();
    let home = tests::sample()?;
    let root = home.path();
    let (files, runs) = if cfg!(debug_assertions) {
        (128, 2)
    } else {
        (1536, 8)
    };
    for n in 0..files {
        let package = root.join(format!("src/group_{:02}", n / 48));
        if n % 48 == 0 {
            fs::create_dir(&package)?;
        }
        let (ext, prefix) = if n % 2 == 0 {
            ("rs", "pub fn")
        } else {
            ("tsx", "export function")
        };
        let body = (0..12)
            .map(|i| format!("{prefix} render_{n:04}_{i:02}() {{}}\n"))
            .collect::<String>();
        fs::write(package.join(format!("widget_{n:04}.{ext}")), body)?;
    }
    println!(
        "Local search · {files} Rust / TSX files · {} declarations",
        files * 12
    );
    let active = AtomicBool::new(false);
    let search =
        |cache: &Cache, text: &str, fresh| cache.query(root, text, Provider::Codex, fresh, &active);
    let mut cold = Vec::new();
    let mut cache = Cache::default();
    for _ in 0..runs {
        cache = Cache::default();
        let start = Instant::now();
        let results = search(&cache, "#render_0000_00", true)?;
        cold.push(start.elapsed());
        assert_eq!(results.rows.len(), 1);
    }
    report("Cold symbol index", cold);

    for (name, query, expected) in [
        ("Warm file search", "@widget_0000", 1),
        ("Warm symbol search", "#render", MAX_HITS),
    ] {
        let mut warm = Vec::new();
        for _ in 0..runs * 6 {
            let start = Instant::now();
            let results = search(&cache, query, false)?;
            warm.push(start.elapsed());
            assert_eq!(results.rows.len(), expected);
            assert_eq!(results.limited, expected == MAX_HITS);
        }
        report(name, warm);
    }

    let slot = cache.slot(root)?;
    let parsed = || slot.index.lock().unwrap().as_ref().unwrap().parsed;
    let mut edits = Vec::new();
    let mut cancelled = Vec::new();
    let mut resumed = Vec::new();
    for i in 0..runs * 2 {
        let before = parsed();
        let symbol = format!("changed_{i:04}");
        let query = format!("#{symbol}");
        fs::write(
            root.join("src/group_00/widget_0000.rs"),
            format!("pub fn {symbol}() {{}}"),
        )?;
        let start = Instant::now();
        let results = search(&cache, &query, true)?;
        edits.push(start.elapsed());
        assert_eq!(results.rows.len(), 1);
        assert_eq!(parsed(), before + 1);

        let start = Instant::now();
        tests::cancel_refresh(&cache, root, files / 4)?;
        cancelled.push(start.elapsed());
        let start = Instant::now();
        let results = search(&cache, &query, false)?;
        resumed.push(start.elapsed());
        assert_eq!(results.rows.len(), 1);
        assert_eq!(parsed(), before + 1);
    }
    report("Single edit + requery", edits);
    report("Refresh to 25% + cancel", cancelled);
    report("Requery after cancellation", resumed);
    Ok(())
}
