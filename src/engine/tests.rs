//! Use copies of the old two-column SQLite format and never a real profile.
use super::*;

#[cfg(feature = "ui-tests")]
mod startup;
mod team;
use crate::{flow::Line, worker::Events};

struct OldProject {
    _tmp: tempfile::TempDir,
    project: Project,
    state: PathBuf,
    first: usize,
    file: PathBuf,
}

impl OldProject {
    fn new(count: usize) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("repo");
        fs::create_dir(&root)?;
        crate::tests::init(&root)?;
        let mut project = Project::folder(&root)?;
        let first = project.items.len();
        let file = tmp.path().join("before.sqlite3");
        let db = Connection::open(&file)?;
        db.execute_batch(
            "CREATE TABLE tasks(slug TEXT PRIMARY KEY,body TEXT NOT NULL);
        CREATE TABLE transcript(seq INTEGER PRIMARY KEY,task TEXT NOT NULL, entry TEXT NOT NULL,
            body TEXT NOT NULL,UNIQUE(task,entry));",
        )?;
        for n in 0..count {
            let slug = format!("@chat-{}", Uuid::new_v4());
            project.push_chat(slug.clone())?;
            let key = new_key();
            let mut task = serde_json::json!({
                "key":key, "phase":"Ready", "objective":format!("Chat {n}"),
                "status":"", "provider":"Codex", "versions":[], "model":"fixture","effort":"high",
                "text":"", "session":format!("thread-{n}")
            });
            // A missing local field denotes a retired private draft. The
            // remaining tasks predate account verification and goals.
            if n > 0 {
                task["local"] = true.into();
            }
            if n == 2 {
                task["phase"] = "Running".into();
                task["queued"] = serde_json::json!({"Turn":["Unsent during the crash",true]});
                task["pending"] = "Newer unsent text".into();
            }
            db.execute(
                "INSERT INTO tasks VALUES(?,?)",
                params![slug, task.to_string()],
            )?;
            let line = Line {
                key: "one".into(),
                kind: "user".into(),
                title: "You".into(),
                text: format!("Private text {n}"),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO transcript(task,entry,body) VALUES(?,?,?)",
                params![key, "one", serde_json::to_string(&line)?],
            )?;
        }
        drop(db);
        let state = tmp.path().join("copy");
        fs::create_dir(&state)?;
        fs::copy(&file, state.join("tasks.sqlite3"))?;
        Ok(Self {
            _tmp: tmp,
            project,
            state,
            first,
            file,
        })
    }

    fn claim(&self) -> Result<(Engine, Events)> {
        let (tx, _) = mpsc::unbounded_channel();
        let (events, rx) = async_channel::unbounded();
        Ok((
            Engine::claim(self.project.clone(), tx, events, self.state.clone())?,
            rx,
        ))
    }
}

#[test]
fn migrate_a_copy_preserving_private_drafts_and_never_arming_an_unverified_resume() -> Result<()> {
    let old = OldProject::new(4)?;
    let first = old.first;
    let original = fs::read(&old.file)?;
    let prior;
    {
        let (mut e, rx) = old.claim()?;
        assert!(old.claim().is_err());
        assert_eq!(
            e.db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
            2
        );
        e.announce();
        for _ in 0..4 {
            let Event::Flow(_, panel) = rx.try_recv()? else {
                panic!("Expected one metadata panel per conversation")
            };
            assert!(panel.timeline.is_empty());
        }
        e.focus_history(first)?;
        let legacy = e.panel(first);
        assert!(legacy.legacy && !legacy.can_resume && !legacy.can_compact);
        assert_eq!(legacy.timeline[0].text, "Private text 0");
        assert!(
            e.action(first, Action::Resume("Unsafe".into()), None)
                .is_err()
        );
        let interrupted = e.panel(first + 2);
        assert_eq!(interrupted.phase, Phase::Paused);
        assert_eq!(
            interrupted.pending.as_deref(),
            Some("Unsent during the crash\n\nNewer unsent text")
        );
        assert!(!interrupted.scheduled && !e.waiting() && !e.working());
        let i = first + 1;
        prior = e.panel(i).unknown_owner.unwrap();
        for action in [
            Action::Resume("Retry".into()),
            Action::Compact,
            Action::Goal(None, goals::Edit::Run),
        ] {
            assert!(
                e.action(i, action, None)
                    .unwrap_err()
                    .to_string()
                    .contains("account is unknown")
            );
        }
        assert!(
            e.action_with(
                first + 3,
                Action::Resume("Wrong task".into()),
                None,
                None,
                Some(prior)
            )
            .is_err()
        );
        assert!(e.queue.is_empty() && e.active.is_empty());
    }
    {
        let (mut e, _) = old.claim()?;
        let i = first + 1;
        let current = e.panel(i).unknown_owner.unwrap();
        assert_ne!(prior, current);
        let action = || Action::Resume("Reviewed once".into());
        assert!(e.action_with(i, action(), None, None, Some(prior)).is_err());
        e.action_with(i, action(), None, None, Some(current))?;
        assert_eq!(e.queue, [i]);
        assert_eq!(e.panel(i).timeline[0].text, "Private text 1");
        e.action(i, Action::Stop, None)?;
        assert!(e.queue.is_empty() && !e.working());
        assert_eq!(e.panel(i).pending.as_deref(), Some("Reviewed once"));
        assert!(
            e.action_with(i, action(), None, None, Some(current))
                .is_err()
        );
    }
    {
        let (e, _) = old.claim()?;
        assert!(!e.working() && !e.waiting());
        assert_eq!(e.panel(first + 1).pending.as_deref(), Some("Reviewed once"));
    }
    assert_eq!(fs::read(&old.file)?, original);
    Ok(())
}

#[test]
fn clean_transcripts_load_on_focus_only_stay_bounded_and_do_not_rewrite_sqlite() -> Result<()> {
    let old = OldProject::new(22)?;
    let (mut e, rx) = old.claim()?;
    let changes = e.db.total_changes();
    for offset in 0..22 {
        let i = old.first + offset;
        e.focus_history(i)?;
        assert_eq!(
            e.panel(i).timeline[0].text,
            format!("Private text {offset}")
        );
        assert!(e.tasks.values().filter(|t| !t.timeline.is_empty()).count() <= 10);
        assert_eq!(e.db.total_changes(), changes);
    }
    assert!(e.tasks[&old.first].timeline.is_empty());
    assert_eq!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|event| matches!(event, Event::Evicted(_)))
            .count(),
        12
    );
    let restored = old.first + 1;
    e.focus_history(restored)?;
    assert_eq!(e.panel(restored).timeline[0].text, "Private text 1");
    assert_eq!(e.db.total_changes(), changes);
    let protected = e.panel(restored).unknown_owner.unwrap();
    e.action_with(
        restored,
        Action::Resume("Authorized".into()),
        None,
        None,
        Some(protected),
    )?;
    for index in old.first + 3..old.first + 22 {
        e.focus_history(index)?;
    }
    assert!(!e.tasks[&restored].timeline.is_empty());
    e.shutdown();
    assert_eq!(e.panel(restored).pending.as_deref(), Some("Authorized"));
    assert_eq!(
        e.db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    Ok(())
}

#[test]
fn archived_goals_page_within_the_original_conversation_and_project_only() -> Result<()> {
    let old = OldProject::new(4)?;
    let (mut e, _) = old.claim()?;
    let i = old.first + 1;
    let other = i + 2;
    let mut previous = None;
    for n in 0..11 {
        e.action(
            i,
            Action::Goal(
                previous,
                goals::Edit::Create {
                    outline: format!("Outcome {n}\nVerify result"),
                    max_turns: 3,
                    token_budget: 25000,
                    native: false,
                },
            ),
            None,
        )?;
        previous = Some(e.panel(i).goal.unwrap().id);
        e.action(
            i,
            Action::Goal(
                previous.clone(),
                goals::Edit::Evidence(format!("Observed {n}")),
            ),
            None,
        )?;
        e.action(
            i,
            Action::Goal(previous.clone(), goals::Edit::Complete),
            None,
        )?;
    }
    drop(e);
    let (e, _) = old.claim()?;
    let changes = e.db.total_changes();
    let first = e.goal_history(i, i64::MAX)?;
    assert_eq!(first.items.len(), 8);
    assert_eq!(first.items[0].outcome, "Outcome 9");
    assert_eq!(first.items[0].evidence, ["You · Observed 9"]);
    let last = e.goal_history(i, first.older.unwrap())?;
    assert_eq!(last.items.len(), 2);
    assert_eq!(last.items[0].outcome, "Outcome 1");
    assert_eq!(last.items[1].outcome, "Outcome 0");
    assert_eq!(last.older, None);
    assert!(e.goal_history(other, i64::MAX)?.items.is_empty());
    assert_eq!(changes, e.db.total_changes());
    assert!(!e.working() && e.queue.is_empty());
    e.db.execute(
        "UPDATE goal_history SET task=? WHERE id=?",
        params![e.tasks[&other].key, last.items[0].id],
    )?;
    assert!(e.goal_history(other, i64::MAX).is_err());
    Ok(())
}

#[test]
fn rejected_dispatch_checkpoint_reclaims_input_and_releases_the_composer() -> Result<()> {
    let old = OldProject::new(4)?;
    let (mut e, _) = old.claim()?;
    let i = old.first + 1;
    let nonce = e.panel(i).unknown_owner;
    e.db.execute_batch("PRAGMA query_only=ON")?;
    let text = "Do not forget this change.";
    assert!(
        e.action_with(i, Action::Resume(text.into()), None, None, nonce)
            .is_err()
    );
    let panel = e.panel(i);
    assert_eq!(panel.phase, Phase::Ready);
    assert!(panel.pending.is_none());
    assert!(!panel.timeline.iter().any(|entry| entry.text == text));
    assert!(panel.can_resume && !e.working() && e.queue.is_empty());
    e.db.execute_batch("PRAGMA query_only=OFF")?;
    let fresh = e.panel(i).unknown_owner;
    e.action_with(i, Action::Resume(text.into()), None, None, fresh)?;
    assert_eq!(e.queue, [i]);
    e.shutdown();
    assert_eq!(e.panel(i).pending.as_deref(), Some(text));
    Ok(())
}

#[test]
fn damaged_or_duplicate_records_cannot_block_neighbors_or_overwrite_original_rows() -> Result<()> {
    let old = OldProject::new(6)?;
    let db = Connection::open(old.state.join("tasks.sqlite3"))?;
    db.execute(
        "UPDATE tasks SET body='unreadable original' WHERE rowid=2",
        [],
    )?;
    db.execute(
        "UPDATE tasks SET body=(SELECT body FROM tasks WHERE rowid=4) WHERE rowid=5",
        [],
    )?;
    let dump = |db: &Connection| -> Result<Vec<String>> {
        Ok(db
            .prepare("SELECT body FROM tasks ORDER BY rowid")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let original = dump(&db)?;
    let (mut engine, _) = old.claim()?;
    for offset in [1, 3, 4] {
        let i = old.first + offset;
        engine.focus_history(i)?;
        let slot = engine.panel(i);
        assert!(slot.problem && slot.phase == Phase::Conflict && slot.timeline.is_empty());
        assert!(!slot.can_resume && !slot.can_compact && slot.workspace.is_none());
        for action in [
            Action::Resume("no".into()),
            Action::New,
            Action::Chat(Provider::Codex, "no".into()),
        ] {
            assert!(engine.action(i, action, None).is_err());
        }
        assert!(engine.save(i).is_err());
    }
    let valid = old.first + 5;
    engine.focus_history(valid)?;
    assert_eq!(engine.panel(valid).timeline[0].text, "Private text 5");
    assert_eq!(original, dump(&db)?);
    Ok(())
}

#[test]
fn a_workspace_reservation_is_exclusive_before_git_validation_and_rejects_future_schemas()
-> Result<()> {
    let old = OldProject::new(2)?;
    let reserved = Engine::reserve_in(old.state.clone())?;
    assert!(old.claim().is_err());
    assert!(!old.state.join("revisions").exists());
    drop(reserved);
    let db = Connection::open(old.state.join("tasks.sqlite3"))?;
    db.pragma_update(None, "user_version", 100)?;
    assert!(Engine::reserve_in(old.state.clone()).is_err());
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
        100
    );
    db.pragma_update(None, "user_version", 0)?;
    let (engine, _) = old.claim()?;
    assert!(!engine.working());
    Ok(())
}

#[test]
fn empty_database_recovers_after_reservation_but_invalid_schema_never_becomes_a_new_project()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    drop(Engine::reserve_in(state.clone())?);
    let db = Connection::open(state.join("tasks.sqlite3"))?;
    assert!(!history::has_task_schema(&db)?);
    db.pragma_update(None, "user_version", 1)?;
    assert!(Engine::reserve_in(state.clone()).is_err());
    db.pragma_update(None, "user_version", 0)?;
    // The underscore in SQLite's reserved prefix must be literal.
    db.execute_batch("CREATE TABLE sqliteXuser(id PRIMARY KEY)")?;
    assert!(Engine::reserve_in(state.clone()).is_err());
    assert!(db.prepare("SELECT slug FROM tasks").is_err());
    Ok(())
}

#[test]
fn invalid_schema_releases_its_workspace_even_during_a_concurrent_fork() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().to_path_buf();
    let db = Connection::open(state.join("tasks.sqlite3"))?;
    db.pragma_update(None, "user_version", 100)?;
    // A dup and a descriptor inherited between fork and exec refer to the
    // same open file description. Hold it through a failed reservation.
    let inherited = File::create(state.join("workspace.lock"))?;
    assert!(Engine::reserve_file(state.clone(), inherited.try_clone()?).is_err());
    db.pragma_update(None, "user_version", 0)?;
    let reservation = Engine::reserve_in(state.clone())?;
    assert!(Engine::reserve_in(state).is_err());
    drop(reservation);
    drop(inherited);
    Ok(())
}

#[test]
fn closing_the_client_withdraws_steering_before_the_local_checkpoint_is_sealed() -> Result<()> {
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    e.focus_history(i)?;
    let epoch = Uuid::new_v4();
    let (controls, mut rx) = mpsc::unbounded_channel();
    let mut active = Active::new(epoch, controls, Job::Turn(String::new(), true));
    active.steerable = true;
    active.sent = true;
    active.account = Some("fixture".into());
    e.active.insert(i, active);
    let task = e.tasks.get_mut(&i).unwrap();
    task.phase = Phase::Running;
    task.dispatched = Some(epoch.to_string());
    let target = crate::flow::ChildTarget {
        epoch,
        thread: "writer".into(),
        turn: "work".into(),
        direct: true,
    };
    task.participants.push(crate::flow::Participant {
        id: "writer".into(),
        target: Some(target.clone()),
        ..Default::default()
    });
    let count = task.timeline.len();
    assert!(e.panel(i).can_steer && e.panel(i).can_queue);

    // A window can still be displaying the previous frame. A stale input
    // must return to the composer without a false transcript entry.
    rx.close();
    for action in [
        Action::Steer("Late input".into()),
        Action::Child(target, Some("Late child input".into())),
    ] {
        assert!(e.action(i, action, None).is_err());
        assert_eq!(e.panel(i).timeline.len(), count);
    }
    assert!(!e.panel(i).can_steer);
    e.update(Update {
        index: i,
        epoch,
        message: Message::Signal(Signal::ClientFinished { success: true }),
    })?;
    let panel = e.panel(i);
    assert!(!panel.can_steer && panel.can_queue);
    assert!(panel.participants[0].target.is_none());
    assert!(e.tasks[&i].dispatched.is_none());
    e.action(i, Action::Enqueue("Follow up".into()), None)?;
    assert!(e.panel(i).scheduled);
    e.action(i, Action::Stop, None)?;
    assert!(!e.panel(i).scheduled);
    assert_eq!(e.panel(i).pending.as_deref(), Some("Follow up"));
    Ok(())
}

#[test]
fn failed_client_holds_the_queue_and_preserves_the_uncertain_receipt_during_cleanup() -> Result<()>
{
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    e.focus_history(i)?;
    let epoch = Uuid::new_v4();
    let (controls, mut rx) = mpsc::unbounded_channel();
    let mut active = Active::new(epoch, controls, Job::Turn(String::new(), true));
    active.steerable = true;
    active.sent = true;
    active.account = Some("fixture".into());
    e.active.insert(i, active);
    let task = e.tasks.get_mut(&i).unwrap();
    task.phase = Phase::Running;
    task.dispatched = Some(epoch.to_string());
    e.action(i, Action::Enqueue("Keep this for later".into()), None)?;
    assert!(e.panel(i).scheduled);
    rx.close();
    e.update(Update {
        index: i,
        epoch,
        message: Message::Signal(Signal::ClientFinished { success: false }),
    })?;
    let panel = e.panel(i);
    assert!(!panel.can_steer && !panel.scheduled && panel.meter_at.is_none());
    assert_eq!(panel.pending.as_deref(), Some("Keep this for later"));
    assert_eq!(e.tasks[&i].dispatched, Some(epoch.to_string()));
    e.action(i, Action::Dequeue, None)?;
    assert!(!e.panel(i).can_queue);
    Ok(())
}
