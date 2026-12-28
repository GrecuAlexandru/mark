//! Engine timings complement the GPUI shell benchmark. Seed the current
//! schema outside the timed section, then reopen SQLite connections with the
//! OS page cache intact. No worker, login, provider, or window is started.
use super::*;
use crate::ui::bench::{BATCH, report};

const CHATS: usize = 100;
const ENTRIES: usize = 1_000;
const HOT: usize = 10;

fn fixture() -> Result<OldProject> {
    let mut project = OldProject::new(0)?;
    let (mut engine, _) = project.claim()?;
    let tx = engine.db.transaction()?;
    let mut rows = Vec::new();
    let tests = (0..20)
        .map(|n| format!("test suite::case_{n:03} ... ok\n"))
        .collect::<String>();
    for i in 0..ENTRIES {
        let (kind, title, text) = match i % 4 {
            0 => ("user", "You", format!("Check the change to component {i}.")),
            1 => ("assistant", "Codex", format!("I’ll verify component {i}.")),
            2 => ("command", "cargo test", tests.clone()),
            _ => (
                "file",
                "Read src/lib.rs",
                format!("pub const NEXT: u32 = {i};"),
            ),
        };
        let mut line = Line {
            key: format!("entry-{i}"),
            kind: kind.into(),
            title: title.into(),
            text,
            status: "done".into(),
            ..Default::default()
        };
        // A long log in each archive should stay out of the hot window.
        if i == 2 {
            line.text = tests.repeat(128);
        }
        let body = serde_json::to_string(&line)?;
        rows.push((line.key, body));
    }
    {
        let mut insert = tx.prepare("INSERT INTO transcript(task,entry,body) VALUES(?,?,?)")?;
        for n in 0..CHATS {
            let slug = format!("@chat-{}", Uuid::new_v4());
            project.project.push_chat(slug.clone())?;
            let task = Task {
                key: new_key(),
                local: true,
                phase: Phase::Ready,
                objective: format!("Check the changes in module {n}"),
                provider: Some(Provider::Codex),
                model: "fixture".into(),
                effort: "high".into(),
                session: Some(format!("thread-{n}")),
                account: Some("fixture-owner".into()),
                text: format!("The checks for module {n} passed."),
                ..Default::default()
            };
            tx.execute(
                "INSERT INTO tasks(slug,body) VALUES(?,?)",
                params![slug, serde_json::to_string(&task)?],
            )?;
            for (key, body) in &rows {
                insert.execute(params![task.key, key, body])?;
            }
        }
    }
    tx.commit()?;
    Ok(project)
}

#[test]
#[ignore = "prints timings"]
fn bench_workspace_restore() -> Result<()> {
    let _batch = BATCH.lock().unwrap();
    let project = fixture()?;
    let first = project.first;
    let mut metadata = Vec::new();
    let mut visible = Vec::new();
    let mut warm = Vec::new();
    let mut hits = Vec::new();
    let samples = if cfg!(debug_assertions) { 3 } else { 21 };
    for run in 0..samples {
        let start = Instant::now();
        let (mut engine, rx) = project.claim()?;
        engine.announce();
        metadata.push(start.elapsed());
        engine.focus_history(first)?;
        visible.push(start.elapsed());
        for i in first + 1..first + HOT {
            engine.focus_history(i)?;
        }
        warm.push(start.elapsed());

        for _ in 0..CHATS {
            let Event::Flow(_, panel) = rx.try_recv()? else {
                panic!("Expected a metadata-only panel");
            };
            assert!(panel.timeline.is_empty());
        }
        for i in first..first + HOT {
            let Event::Flow(id, panel) = rx.try_recv()? else {
                panic!("Expected the focused transcript");
            };
            assert_eq!(id, i);
            assert_eq!(panel.timeline.len(), 600);
            assert_eq!(panel.timeline[0].key, "entry-400");
            assert_eq!(panel.timeline[599].key, "entry-999");
        }
        // Time 100 hits as one batch. The UI already owns the corresponding
        // panels, so returning to them should not emit duplicate snapshots.
        let start = Instant::now();
        for n in 0..100 {
            engine.focus_history(first + n % HOT)?;
        }
        hits.push(start.elapsed());
        assert!(rx.is_empty());
        if run == 0 {
            for i in first + HOT..first + CHATS {
                engine.focus_history(i)?;
                while rx.try_recv().is_ok() {}
            }
            let live = engine
                .tasks
                .values()
                .map(|t| t.timeline.len())
                .sum::<usize>();
            assert_eq!(live, HOT * 600);
            println!(
                "Engine · {CHATS} chats · {} entries · {live} resident after visiting every chat",
                CHATS * ENTRIES
            );
        }
        assert_eq!(engine.db.total_changes(), 0);
        assert!(engine.active.is_empty() && engine.queue.is_empty());
    }
    report("Open + publish metadata", metadata);
    report("Open through first timeline", visible);
    report("Open through 10 timelines", warm);
    report("100 cached engine focuses", hits);
    Ok(())
}
