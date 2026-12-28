use super::*;

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE transcript(seq INTEGER PRIMARY KEY,task TEXT NOT NULL,entry TEXT NOT NULL,
         body TEXT NOT NULL,UNIQUE(task,entry));
         CREATE INDEX transcript_by_task ON transcript(task,seq DESC);",
    )?;
    Ok(())
}

fn checkpoint(task: &mut Task, db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    task.store_messages(&tx)?;
    tx.commit()?;
    task.trim_after_save();
    assert!(!task.history_needs_checkpoint());
    Ok(())
}

#[test]
fn late_output_preserves_evicted_commands_by_count_and_bytes() -> Result<()> {
    for (count, size) in [(WINDOW + 1, 1), (MAX_VIEW / MAX_BODY + 2, MAX_BODY)] {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("tasks.sqlite3");
        let db = Connection::open(&file)?;
        schema(&db)?;
        let mut task = Task {
            key: new_key(),
            provider: Some(Provider::Codex),
            ..Default::default()
        };
        let epoch = Uuid::new_v4();
        let child = Activity {
            key: "delegate".into(),
            kind: "subagent".into(),
            actor: "nested".into(),
            agent: "Ada".into(),
            parent: "planner".into(),
            title: "Verify".into(),
            status: "running · 2s".into(),
            live_turn: "turn2".into(),
            direct_input: true,
            ..Default::default()
        };
        task.record_in(&db, epoch, child)?;
        task.record_in(
            &db,
            epoch,
            Activity {
                key: "command".into(),
                kind: "command".into(),
                actor: "nested".into(),
                agent: "Ada".into(),
                title: "check workspace".into(),
                text: "early output".into(),
                cwd: "/fixture".into(),
                status: "running".into(),
                ..Default::default()
            },
        )?;
        Arc::make_mut(&mut task.timeline[1]).at = 17;
        assert!(task.participants[0].target.is_some());
        for n in 0..count {
            task.record_in(
                &db,
                epoch,
                Activity {
                    key: format!("item-{n}"),
                    kind: "tool".into(),
                    status: "done".into(),
                    text: "f".repeat(size),
                    ..Default::default()
                },
            )?;
            if task.history_needs_checkpoint() {
                checkpoint(&mut task, &db)?;
            }
        }
        checkpoint(&mut task, &db)?;
        assert!(task.timeline.iter().all(|l| l.kind == "tool"));
        let newest = task.timeline.last().unwrap().key.clone();
        let delta = Activity {
            key: "command".into(),
            append: true,
            text: " + late output".into(),
            ..Default::default()
        };
        task.record_in(&db, epoch, delta.clone())?;
        // A conflicting actor must not discard an already buffered update.
        task.record_in(
            &db,
            epoch,
            Activity {
                actor: "wrong-child".into(),
                text: "misrouted".into(),
                ..delta
            },
        )?;
        task.record_in(
            &db,
            epoch,
            Activity {
                key: "command".into(),
                text: " + footer".into(),
                append: true,
                ..Default::default()
            },
        )?;
        checkpoint(&mut task, &db)?;
        for (key, status) in [("command", "done · Exit 0"), ("delegate", "done")] {
            task.record_in(
                &db,
                epoch,
                Activity {
                    key: key.into(),
                    status: status.into(),
                    ..Default::default()
                },
            )?;
        }
        assert_eq!(task.history.older.len(), 2);
        assert!(task.participants[0].target.is_none());
        checkpoint(&mut task, &db)?;
        assert!(task.history.older.is_empty());
        assert_eq!(task.timeline.last().unwrap().key, newest);
        drop(db);
        let db = Connection::open(&file)?;
        let mut restored: Task = serde_json::from_str(&serde_json::to_string(&task)?)?;
        restored.restore_messages(&db)?;
        assert_eq!(restored.timeline.len(), task.timeline.len());
        assert_eq!(restored.participants[0].status, "done");
        assert_eq!(restored.participants[0].parent, task.actor_key("planner"));
        for term in ["check workspace", "early output", "late output", "/fixture"] {
            let page = search_page(&db, &task.key, term, i64::MAX)?;
            assert_eq!(page.entries.len(), 1);
            let row = &page.entries[0];
            assert_eq!(row.text, "early output + late output + footer");
            assert_eq!(row.title, "check workspace");
            assert_eq!(row.status, "done · Exit 0");
            assert_eq!(row.at, 17);
            assert_eq!(row.actor, task.actor_key("nested"));
            assert_eq!(row.parent, task.actor_key("planner"));
            assert_eq!(row.agent, "Ada");
        }
        let seq: i64 = db.query_row(
            "SELECT seq FROM transcript WHERE task=? AND entry=?",
            params![task.key, entry_key(epoch, "command")],
            |r| r.get(0),
        )?;
        assert_eq!(seq, 2);
    }
    Ok(())
}

#[test]
fn restore_is_repeatable_and_keeps_good_data_after_partial_reads() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        ..Default::default()
    };
    task.user("First");
    task.note("command", "Test", "Second", "running · 3s");
    checkpoint(&mut task, &db)?;
    task.timeline.clear();
    task.restore_messages(&db)?;
    assert_eq!(task.timeline[1].status, "interrupted");
    assert_eq!(task.changed.len(), 1);
    task.restore_messages(&db)?;
    assert_eq!(task.timeline.len(), 2);
    checkpoint(&mut task, &db)?;
    task.restore_messages(&db)?;
    task.restore_messages(&db)?;
    assert_eq!(task.timeline.len(), 2);
    assert!(task.changed.is_empty());
    db.execute("UPDATE transcript SET body='{' WHERE seq=1", [])?;
    assert!(task.restore_messages(&db).is_err());
    assert_eq!(task.timeline[0].text, "First");
    assert_eq!(task.timeline[1].text, "Second");
    assert!(task.changed.is_empty());
    task.user("Unsaved");
    task.restore_messages(&db)?;
    assert_eq!(task.timeline.last().unwrap().text, "Unsaved");
    Ok(())
}

#[test]
fn invalid_evicted_entry_cannot_overwrite_a_different_row() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        ..Default::default()
    };
    task.user("Original");
    checkpoint(&mut task, &db)?;
    task.timeline.clear();
    let epoch = Uuid::new_v4();
    db.execute(
        "UPDATE transcript SET entry=?",
        [entry_key(epoch, "wrong-id")],
    )?;
    let correction = Activity {
        key: "wrong-id".into(),
        status: "done".into(),
        ..Default::default()
    };
    assert!(task.record_in(&db, epoch, correction).is_err());
    assert!(task.changed.is_empty() && task.timeline.is_empty());
    checkpoint(&mut task, &db)?;
    let body: String = db.query_row("SELECT body FROM transcript", [], |r| r.get(0))?;
    assert_eq!(serde_json::from_str::<Line>(&body)?.text, "Original");
    Ok(())
}

fn participant(id: &str, parent: &str) -> Activity {
    Activity {
        key: format!("agent/{id}"),
        actor: id.into(),
        parent: parent.into(),
        agent: "Same name".into(),
        kind: "subagent".into(),
        status: "running".into(),
        ..Default::default()
    }
}

#[test]
fn nested_ancestry_arriving_after_output_is_stable_across_restart() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        provider: Some(Provider::Claude),
        ..Default::default()
    };
    let epoch = Uuid::new_v4();
    let nested = task.actor_key("nested");
    let owner = task.actor_key("owner");
    let early = Activity {
        key: "early".into(),
        kind: "command".into(),
        text: "early fragment".into(),
        actor: "nested".into(),
        ..Default::default()
    };
    task.record_in(&db, epoch, early)?;
    checkpoint(&mut task, &db)?;
    task.record_in(&db, epoch, participant("nested", "owner"))?;
    task.record_in(&db, epoch, participant("owner", ""))?;
    task.record_in(&db, epoch, participant("nested", "stranger"))?;
    task.record_in(&db, epoch, participant("owner", "nested"))?;
    assert_eq!(task.participants.len(), 2);
    assert_eq!(task.participants[0].parent, owner);
    assert!(task.participants[1].parent.is_empty());
    assert_eq!(task.timeline[0].parent, owner);
    assert!(
        task.timeline
            .iter()
            .filter(|l| l.actor == nested)
            .all(|l| l.parent == owner)
    );
    task.end_participants(false);
    checkpoint(&mut task, &db)?;
    let mut restored: Task = serde_json::from_str(&serde_json::to_string(&task)?)?;
    restored.restore_messages(&db)?;
    assert_eq!(restored.timeline[0].actor, nested);
    assert_eq!(restored.timeline[0].parent, owner);
    assert_eq!(restored.actor_key("nested"), nested);
    restored.storage = Some(new_key());
    assert_ne!(restored.actor_key("nested"), nested);
    restored.storage = None;
    restored.provider = Some(Provider::Codex);
    assert_ne!(restored.actor_key("nested"), nested);
    Ok(())
}

#[test]
fn review_children_and_tickets_use_an_isolated_identity() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        storage: Some(new_key()),
        provider: Some(Provider::Claude),
        ..Default::default()
    };
    let main = task.actor_key("worker");
    task.record(Uuid::new_v4(), participant("worker", ""));
    task.end_participants(false);
    let choice = Choice {
        login: None,
        provider: Provider::Codex,
        model: "review".into(),
        effort: "medium".into(),
    };
    let epoch = Uuid::new_v4();
    task.review_activity(epoch, &choice, "running");
    let review = task.actor_key("worker");
    assert_ne!(main, review);
    task.record_in(
        &db,
        epoch,
        Activity {
            live_turn: "turn2".into(),
            ..participant("worker", "")
        },
    )?;
    assert_eq!(task.participants.len(), 2);
    assert_eq!(task.participants[1].id, review);
    assert_eq!(task.participants[1].target.as_ref().unwrap().epoch, epoch);
    task.tickets
        .push((task.actor_key("worker"), "question".into()));
    task.permission("Permission", "Read", "requested");
    assert_eq!(task.timeline.last().unwrap().actor, review);
    checkpoint(&mut task, &db)?;
    task.timeline.clear();
    task.review_activity(epoch, &choice, "done");
    task.disarm();
    task.end_participants(false);
    assert_eq!(task.actor_key("worker"), main);
    assert!(task.timeline.is_empty());
    checkpoint(&mut task, &db)?;
    let page = search_page(&db, &task.key, "Review desktop", i64::MAX)?;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].status, "done");
    let restored: Task = serde_json::from_str(&serde_json::to_string(&task)?)?;
    assert_eq!(restored.actor_key("worker"), main);
    assert!(restored.participants.iter().all(|p| p.target.is_none()));
    Ok(())
}

#[test]
fn participant_limit_protects_active_agents_and_their_ancestors() {
    let epoch = Uuid::new_v4();
    let mut task = Task::default();
    task.record(epoch, participant("owner", ""));
    task.record(epoch, participant("nested", "owner"));
    task.record(
        epoch,
        Activity {
            status: "done".into(),
            ..participant("owner", "")
        },
    );
    for n in 0..MAX_PARTICIPANTS {
        task.record(epoch, participant(&format!("worker-{n}"), ""));
    }
    assert_eq!(task.participants.len(), MAX_PARTICIPANTS);
    assert_eq!(task.participants[0].id, task.actor_key("owner"));
    assert_eq!(task.participants[1].parent, task.actor_key("owner"));
    let last = format!("worker-{}", MAX_PARTICIPANTS - 1);
    assert_eq!(task.timeline.last().unwrap().actor, task.actor_key(&last));
    task.record(
        epoch,
        Activity {
            status: "failed".into(),
            ..participant("worker-0", "")
        },
    );
    task.record(epoch, participant("replacement", "owner"));
    assert_eq!(task.participants.len(), MAX_PARTICIPANTS);
    assert_eq!(
        task.participants.last().unwrap().id,
        task.actor_key("replacement")
    );
}

#[test]
fn large_deltas_and_long_ids_stay_bounded_and_distinct() {
    let mut task = Task::default();
    let epoch = Uuid::new_v4();
    let prefix = "key".repeat(200);
    for n in 0..6 {
        task.record(
            epoch,
            Activity {
                key: format!("{prefix}-{n}"),
                kind: "command".into(),
                text: format!("{}marker-{n}", "🦀".repeat(MAX_BODY)),
                ..Default::default()
            },
        );
    }
    assert!(task.history_needs_checkpoint());
    assert_eq!(task.timeline.len(), 6);
    assert!(
        task.timeline
            .iter()
            .all(|l| l.text.len() <= MAX_BODY && l.text.capacity() <= MAX_BODY * 2)
    );
    assert!(task.timeline[5].text.ends_with("marker-5"));
    task.record(
        epoch,
        Activity {
            key: format!("{prefix}-0"),
            append: true,
            text: "🦀".repeat(100),
            ..Default::default()
        },
    );
    assert_eq!(task.timeline.len(), 6);
    assert!(task.timeline[0].text.contains("marker-0"));
    assert!(task.timeline[0].text.len() <= MAX_BODY);
}

#[test]
fn scanning_cancels_inside_a_batch_and_keeps_sparse_page_boundaries() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        ..Default::default()
    };
    task.user("Match at start");
    for _ in 0..257 {
        task.note("tool", "Test", "Other output", "done");
    }
    for _ in 0..24 {
        task.user("Recent match");
    }
    checkpoint(&mut task, &db)?;
    let count = std::cell::Cell::new(0);
    let cancelled = search::scan(&db, &task.key, "absent", i64::MAX, || {
        count.set(count.get() + 1);
        count.get() == 130
    });
    assert!(cancelled.is_err());
    assert_eq!(count.get(), 130);
    let first = search_page(&db, &task.key, "maTch", i64::MAX)?;
    assert_eq!(first.entries.len(), 24);
    let last = search_page(&db, &task.key, "match", first.older.unwrap())?;
    assert_eq!(last.entries.len(), 1);
    assert_eq!(last.entries[0].text, "Match at start");
    assert!(last.older.is_none());
    Ok(())
}

#[test]
fn authoritative_answer_replaces_a_clipped_evicted_stream_without_a_duplicate() -> Result<()> {
    let db = Connection::open_in_memory()?;
    schema(&db)?;
    let mut task = Task {
        key: new_key(),
        provider: Some(Provider::Codex),
        text: "partial text".into(),
        ..Default::default()
    };
    let epoch = Uuid::new_v4();
    task.record_in(
        &db,
        epoch,
        Activity {
            key: "answer".into(),
            kind: "assistant".into(),
            text: "partial ".repeat(MAX_BODY / 4),
            status: "streaming".into(),
            append: true,
            ..Default::default()
        },
    )?;
    checkpoint(&mut task, &db)?;
    task.timeline.clear();
    task.record_in(
        &db,
        epoch,
        Activity {
            key: "answer".into(),
            text: "Corrected".into(),
            status: "done".into(),
            ..Default::default()
        },
    )?;
    checkpoint(&mut task, &db)?;
    task.finish_messages(epoch, false, None);
    checkpoint(&mut task, &db)?;
    let page = search_page(&db, &task.key, "", i64::MAX)?;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].text, "Corrected");
    assert_eq!(page.entries[0].status, "done");
    Ok(())
}
