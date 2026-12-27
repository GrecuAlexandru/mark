//! Per-attempt events have provider-local IDs. Use the attempt + ID as the
//! journal key so resuming or switching clients cannot rewrite an older turn.
use super::*;
use crate::{flow::Line, harness::Activity};
use std::sync::Arc;

const WINDOW: usize = 600;
const MAX_BODY: usize = 96 * 1024;
const MAX_VIEW: usize = 2 * 1024 * 1024;

impl Task {
    pub(super) fn actor_key(&self, actor: &str) -> String {
        if actor.is_empty() {
            return String::new();
        }
        Self::participant_key(
            self.storage.as_deref().unwrap_or(&self.key),
            self.provider,
            actor,
        )
    }
    pub(super) fn participant_key(
        storage: &str,
        provider: Option<Provider>,
        actor: &str,
    ) -> String {
        let id = format!("{storage}/{provider:?}/{actor}");
        blake3::hash(id.as_bytes()).to_string()
    }
    pub(super) fn disarm(&mut self) {
        self.approval = None;
        self.tickets.clear();
        for child in &mut self.participants {
            child.target = None;
        }
    }
    pub(super) fn end_participants(&mut self, interrupted: bool) {
        for child in &mut self.participants {
            child.target = None;
            if child.ended.is_none() {
                child.status = if interrupted { "interrupted" } else { "ended" }.into();
                child.ended = Some(crate::subscriptions::now());
            }
        }
    }
    pub(super) fn permission(&mut self, title: &str, body: &str, status: &str) {
        let actor = self
            .tickets
            .first()
            .map(|(actor, _)| actor.clone())
            .unwrap_or_default();
        let name = self
            .participants
            .iter()
            .find(|c| c.id == actor)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        self.note("system", title, body, status);
        if let Some(line) = self.timeline.last_mut() {
            let line = Arc::make_mut(line);
            line.agent = name;
            line.actor = actor;
        }
    }
    fn observe_participant(&mut self, epoch: Uuid, a: &Activity) -> (String, String) {
        let id = self.actor_key(&a.actor);
        if id.is_empty() {
            return (id, String::new());
        }
        let parent = self.actor_key(&a.parent);
        let now = crate::subscriptions::now();
        let pos = self
            .participants
            .iter()
            .position(|v| v.id == id)
            .unwrap_or_else(|| {
                if self.participants.len() >= 256
                    && let Some(i) = self.participants.iter().position(|c| c.ended.is_some())
                {
                    self.participants.remove(i);
                }
                self.participants.push(crate::flow::Participant {
                    id: id.clone(),
                    parent: parent.clone(),
                    name: limit(&a.agent, 200),
                    started: now,
                    status: "running".into(),
                    ..Default::default()
                });
                self.participants.len() - 1
            });
        let child = &mut self.participants[pos];
        if !parent.is_empty() && parent != id {
            child.parent.clone_from(&parent);
        }
        if !a.agent.is_empty() && (child.name.is_empty() || a.kind == "subagent") {
            child.name = limit(&a.agent, 200);
        }
        if a.kind == "subagent" {
            if !a.title.is_empty() {
                child.assignment = limit(&a.title, 1200);
            }
            if !a.status.is_empty() {
                child.status = limit(&a.status, 64);
                if matches!(
                    child.status.as_str(),
                    "running" | "pending" | "starting" | "inProgress" | "streaming"
                ) {
                    if child.ended.take().is_some() {
                        child.started = now;
                    }
                } else {
                    child.ended.get_or_insert(now);
                }
            }
            child.target = (child.ended.is_none()
                && !a.live_turn.is_empty()
                && self.provider == Some(Provider::Codex))
            .then(|| crate::flow::ChildTarget {
                epoch,
                thread: a.actor.clone(),
                turn: a.live_turn.clone(),
                direct: a.direct_input,
            });
        }
        (id, child.parent.clone())
    }
    pub(super) fn restore_messages(&mut self, db: &Connection) -> Result<()> {
        let mut stmt =
            db.prepare("SELECT body FROM transcript WHERE task=? ORDER BY seq DESC LIMIT ?")?;
        let mut rows = stmt.query(params![self.key, WINDOW as i64])?;
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let body: String = row.get(0)?;
            let mut line: Line = serde_json::from_str(&body)?;
            if matches!(
                line.status.split(" · ").next().unwrap_or_default(),
                "running" | "pending" | "starting" | "inProgress" | "streaming"
            ) {
                line.status = "interrupted".into();
                self.changed.insert(line.key.clone());
            }
            bytes += line.text.len() + line.title.len();
            self.timeline.push(line.into());
            if bytes >= MAX_VIEW {
                break;
            }
        }
        self.timeline.reverse();
        Ok(())
    }

    pub(super) fn store_messages(&self, db: &Connection) -> Result<()> {
        if self.changed.is_empty() {
            return Ok(());
        }
        let mut stmt = db.prepare_cached(
            "INSERT INTO transcript(task,entry,body) VALUES (?,?,?)
            ON CONFLICT(task,entry) DO UPDATE SET body=excluded.body",
        )?;
        for l in self.timeline.iter() {
            if self.changed.contains(&l.key) {
                stmt.execute(params![self.key, l.key, serde_json::to_string(&**l)?])?;
            }
        }
        Ok(())
    }
    pub(super) fn trim_after_save(&mut self) {
        self.changed.clear();
        let mut total = 0;
        let mut keep = 0;
        for l in self.timeline.iter().rev() {
            total += l.text.len() + l.title.len();
            keep += 1;
            if total >= MAX_VIEW || keep >= WINDOW {
                break;
            }
        }
        let extra = self.timeline.len() - keep;
        self.timeline.drain(..extra);
    }
    pub(super) fn note(&mut self, kind: &str, title: &str, body: &str, status: &str) {
        self.record(
            Uuid::nil(),
            Activity {
                key: new_key(),
                kind: kind.into(),
                title: title.into(),
                text: body.into(),
                status: status.into(),
                ..Default::default()
            },
        );
    }
    pub(super) fn user(&mut self, body: &str) {
        if !body.trim().is_empty() {
            self.note("user", "You", body, "");
        }
    }
    pub(super) fn record(&mut self, epoch: Uuid, a: Activity) {
        let key = format!(
            "{epoch}/{}",
            if a.key.is_empty() {
                new_key()
            } else {
                limit(&a.key, 320)
            }
        );
        let (actor, parent) = self.observe_participant(epoch, &a);
        self.changed.insert(key.clone());
        let index = if let Some(ix) = self.timeline.iter().rposition(|v| v.key == key) {
            ix
        } else {
            self.timeline.push(
                Line {
                    key,
                    at: crate::subscriptions::now(),
                    ..Default::default()
                }
                .into(),
            );
            self.timeline.len() - 1
        };
        let row = Arc::make_mut(&mut self.timeline[index]);
        if !a.kind.is_empty() {
            row.kind = limit(&a.kind, 32);
        }
        if !a.title.is_empty() {
            row.title = if a.title.len() > MAX_BODY {
                format!("{}… [clipped]", limit(&a.title, 4096))
            } else {
                a.title
            };
        }
        if !actor.is_empty() {
            row.actor = actor;
            row.parent = parent;
        }
        if !a.agent.is_empty() {
            row.agent = limit(&a.agent, 200);
        }
        if !a.status.is_empty() {
            row.status = limit(&a.status, 64);
        }
        if !a.cwd.is_empty() {
            row.cwd = limit(&a.cwd, 1024);
        }
        if !a.text.is_empty() {
            if !a.append {
                row.text.clear();
            }
            row.text.push_str(&a.text);
            if row.text.len() > MAX_BODY {
                let cut = row.text.ceil_char_boundary(row.text.len() - MAX_BODY + 64);
                row.text.replace_range(..cut, "[Earlier output clipped]\n");
            }
        }
    }
    pub(super) fn review_activity(&mut self, epoch: Uuid, c: &Choice, status: &str) {
        self.record(
            epoch,
            Activity {
                key: "visual-review".into(),
                kind: "subagent".into(),
                title: "Review desktop and mobile layouts".into(),
                agent: format!("Visual · {:?}", c.provider),
                text: format!("{} · {} · read-only", c.model, c.effort),
                status: status.into(),
                ..Default::default()
            },
        );
    }
    /// What a finished turn took and changed, kept with it so that earlier
    /// turns can still say so. Only measured or reported values are stated.
    pub(super) fn turn_summary(&mut self, epoch: Uuid) {
        if self.metrics.elapsed_ms == 0 {
            return;
        }
        let prefix = format!("{epoch}/");
        let mut files = std::collections::HashSet::new();
        let mut summary = crate::flow::Summary {
            elapsed_ms: self.metrics.elapsed_ms,
            model: self.model.clone(),
            effort: self.effort.clone(),
            tokens: self.metrics.last.total,
            ..Default::default()
        };
        for line in &*self.timeline {
            if line.key.starts_with(&prefix)
                && line.kind == "file"
                && line.status.starts_with("done")
                && !line.title.starts_with("Read ")
            {
                let (added, removed) = crate::flow::changed_lines(&line.text);
                summary.added += added;
                summary.removed += removed;
                files.extend(line.title.split(", ").map(str::to_owned));
            }
        }
        summary.files = files.len();
        self.record(
            epoch,
            Activity {
                key: "turn".into(),
                kind: "turn".into(),
                text: serde_json::to_string(&summary).unwrap_or_default(),
                status: "done".into(),
                ..Default::default()
            },
        );
    }
    pub(super) fn finish_messages(
        &mut self,
        epoch: Uuid,
        interrupted: bool,
        reviewer: Option<String>,
    ) {
        let prefix = format!("{epoch}/");
        let mut message = false;
        for line in self.timeline.iter_mut() {
            if !line.key.starts_with(&prefix) {
                continue;
            }
            if line.kind == "assistant" && line.agent == reviewer.as_deref().unwrap_or_default() {
                message = true;
            }
            if matches!(
                line.status.split(" · ").next().unwrap_or_default(),
                "running" | "pending" | "starting" | "inProgress" | "streaming"
            ) {
                Arc::make_mut(line).status = if interrupted {
                    "interrupted"
                } else if line.kind == "assistant" {
                    "done"
                } else {
                    "ended"
                }
                .into();
                self.changed.insert(line.key.clone());
            }
        }
        if !message && !self.text.trim().is_empty() {
            let body = self.text.clone();
            let title = reviewer
                .clone()
                .unwrap_or_else(|| format!("{:?}", self.provider.expect("Agent turn")));
            self.record(
                epoch,
                Activity {
                    kind: "assistant".into(),
                    title,
                    text: body,
                    agent: reviewer.unwrap_or_default(),
                    status: if interrupted { "interrupted" } else { "done" }.into(),
                    ..Default::default()
                },
            );
        }
    }
}

impl Engine {
    // Restore only the public conversation IDs before constructing the UI and
    // worker catalogs. The body of each task is read under the workspace lock.
    pub fn restore_chats(project: &mut Project) -> Result<()> {
        let state = history::private_dir("XDG_STATE_HOME", ".local/state")?;
        let file = state.join(project.id()).join("tasks.sqlite3");
        if file.is_file() {
            let db = Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut statement =
                db.prepare("SELECT slug FROM tasks WHERE slug LIKE '@chat-%' ORDER BY rowid")?;
            for slug in statement.query_map([], |r| r.get::<_, String>(0))? {
                project.push_chat(slug?)?;
            }
        }
        let journal = Journal::open(project.id(), false)?;
        for slug in journal.unsent_chats()? {
            if project.items.iter().all(|i| i.slug != slug) {
                project.push_chat(slug)?;
            }
        }
        Ok(())
    }
    pub fn add_chat(&mut self, index: usize, slug: String) -> Result<()> {
        ensure!(
            index == self.project.items.len(),
            "Unexpected conversation index"
        );
        self.project.push_chat(slug)?;
        Ok(())
    }
}

use crate::flow::Page;

impl Engine {
    pub fn search(&self, index: usize, token: Uuid, query: String, before: i64) -> Result<()> {
        let task = self.tasks.get(&index).context("No conversation here")?;
        // Include deltas not yet due for the periodic checkpoint. The next
        // checkpoint can safely upsert the same records.
        if !task.changed.is_empty() {
            let tx = self.db.unchecked_transaction()?;
            task.store_messages(&tx)?;
            tx.commit()?;
        }
        let file = self.state.join("tasks.sqlite3");
        let key = task.key.clone();
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let page =
                Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(anyhow::Error::from)
                    .and_then(|db| search_page(&db, &key, &query, before))
                    .map_err(|e| format!("{e:#}"));
            let _ = events.try_send(Event::Results(token, page));
        });
        Ok(())
    }
}

fn search_page(db: &Connection, task: &str, query: &str, before: i64) -> Result<Page> {
    let query = query.trim().to_lowercase();
    let mut statement =
        db.prepare("SELECT seq,body FROM transcript WHERE task=? AND seq<? ORDER BY seq DESC")?;
    let mut rows = statement.query(params![task, before])?;
    let mut page = Page::default();
    let mut last = before;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let line: Line = serde_json::from_str(&row.get::<_, String>(1)?)?;
        // A turn's own summary is not something anyone said or ran.
        if line.kind == "turn" {
            continue;
        }
        if !query.is_empty()
            && ![
                &line.title,
                &line.text,
                &line.agent,
                &line.actor,
                &line.kind,
                &line.status,
            ]
            .iter()
            .any(|s| s.to_lowercase().contains(&query))
        {
            continue;
        }
        if page.entries.len() >= 24 || bytes >= 512 * 1024 {
            page.older = Some(last);
            break;
        }
        last = row.get(0)?;
        bytes += line.text.len() + line.title.len();
        page.entries.push(line.into());
    }
    Ok(page)
}

#[cfg(test)]
#[test]
fn saved_activity_paging_is_scoped_and_survives_live_window_trimming() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE transcript(seq INTEGER PRIMARY KEY,task TEXT,entry TEXT,body TEXT,UNIQUE(task,entry));")?;
    let mut task = Task {
        key: "first".into(),
        ..Default::default()
    };
    task.user("A vintage question about café menus");
    for n in 0..WINDOW + 1 {
        task.record(
            Uuid::nil(),
            Activity {
                agent: "Ada".into(),
                kind: "command".into(),
                title: "test --all".into(),
                text: format!("output {n}"),
                ..Default::default()
            },
        );
    }
    task.store_messages(&db)?;
    task.trim_after_save();
    assert_eq!(task.timeline.len(), WINDOW);
    assert!(task.timeline.iter().all(|l| l.kind == "command"));
    task.key = "second".into();
    task.user("another café");
    task.store_messages(&db)?;
    let result = search_page(&db, "first", "CAFÉ", i64::MAX)?;
    assert_eq!(result.entries.len(), 1);
    assert!(result.entries[0].text.contains("vintage"));
    let first = search_page(&db, "first", "ada", i64::MAX)?;
    assert_eq!(first.entries.len(), 24);
    let next = search_page(&db, "first", "--all", first.older.unwrap())?;
    assert_eq!(next.entries[0].text, format!("output {}", WINDOW - 24));
    assert_eq!(
        search_page(&db, "first", "output 500", i64::MAX)?
            .entries
            .len(),
        1
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn opening_does_not_wait_for_transcripts_and_survives_a_broken_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    std::fs::create_dir(&root)?;
    std::fs::write(root.join("notes.md"), "Fixture\n")?;
    crate::tests::init(&root)?;
    let mut git = std::process::Command::new("git");
    git.arg("-C").arg(&root).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "Fixture",
    ]);
    ensure!(git.status()?.success());
    let mut project = Project::folder(&root)?;
    let chats = [0, 1].map(|_| format!("@chat-{}", Uuid::new_v4()));
    for slug in &chats {
        project.push_chat(slug.clone())?;
    }
    let first = project.items.len() - 2;
    let state = dir.path().join("state");
    let open = || {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let (events, rx) = async_channel::unbounded();
        Engine::claim(project.clone(), tx, events, state.clone()).map(|engine| (engine, rx))
    };
    {
        let (engine, _) = open()?;
        for (n, slug) in chats.iter().enumerate() {
            let task = Task {
                key: Uuid::new_v4().to_string(),
                local: true,
                phase: Phase::Ready,
                objective: format!("Conversation {n}"),
                ..Default::default()
            };
            let line = serde_json::to_string(&Line {
                key: "a".into(),
                kind: "assistant".into(),
                text: "Saved words".into(),
                status: "running".into(),
                ..Default::default()
            })?;
            engine.db.execute(
                "INSERT INTO tasks VALUES(?,?)",
                params![slug, serde_json::to_string(&task)?],
            )?;
            engine.db.execute(
                "INSERT INTO transcript(task,entry,body) VALUES(?,?,?)",
                params![task.key, "a", if n == 1 { "{" } else { &line }],
            )?;
        }
    }
    let (mut engine, rx) = open()?;
    ensure!(engine.tasks.values().all(|t| t.timeline.is_empty()) && rx.is_empty());
    // A second window must still be refused before anything is shown.
    ensure!(open().is_err());
    engine.announce();
    ensure!(engine.restore().is_err());
    let mut titles = std::collections::HashSet::new();
    let mut words = false;
    while let Ok(event) = rx.try_recv() {
        if let crate::worker::Event::Flow(i, panel) = event {
            titles.insert(i);
            words |= i == first && panel.timeline.iter().any(|l| l.status == "interrupted");
        }
    }
    ensure!(words && titles == [first, first + 1].into());
    Ok(())
}
