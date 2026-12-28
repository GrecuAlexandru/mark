//! Per-attempt events have provider-local IDs. Use the attempt + ID as the
//! journal key so resuming or switching clients cannot rewrite an older turn.
use super::*;
use crate::{flow::Line, harness::Activity};
use std::sync::Arc;

mod search;
pub(super) use search::HistorySearch;
#[cfg(test)]
use search::search_page;
#[cfg(test)]
mod tests;

const WINDOW: usize = 600;
const MAX_BODY: usize = 96 * 1024;
const MAX_VIEW: usize = 2 * 1024 * 1024;
const MAX_PARTICIPANTS: usize = 256;

/// Updates to older entries stay out of the visible window. They share the
/// checkpoint transaction with the visible rows and keep their original seq.
#[derive(Clone, Debug, Default)]
pub(super) struct LiveHistory {
    older: HashMap<String, Arc<Line>>,
    dirty_bytes: usize,
    root_reply: Option<Uuid>,
    review: Option<Review>,
}

#[derive(Clone, Debug)]
struct Review {
    scope: String,
    provider: Provider,
    activity: Arc<Line>,
}

fn running(status: &str) -> bool {
    matches!(
        status.split(" · ").next().unwrap_or_default(),
        "running" | "pending" | "starting" | "inProgress" | "streaming"
    )
}

fn entry_key(epoch: Uuid, key: &str) -> String {
    if key.is_empty() {
        format!("{epoch}/{}", new_key())
    } else if key.len() > 320 || key.starts_with('~') {
        // Two long provider IDs frequently have the same prefix.
        format!("{epoch}/~{}", blake3::hash(key.as_bytes()))
    } else {
        format!("{epoch}/{key}")
    }
}

fn decode(entry: &str, body: &str) -> Result<Line> {
    // JSON can escape a byte as six bytes. A sent message is the user's
    // record of an irreversible request and must not be clipped like output.
    ensure!(
        body.len() <= 6 * harness::MAX_MESSAGE_BYTES + 32 * 1024,
        "Oversized saved conversation entry"
    );
    let line: Line = serde_json::from_str(body)?;
    ensure!(
        body.len() <= MAX_VIEW
            || (line.kind == "user" && line.text.len() <= harness::MAX_MESSAGE_BYTES),
        "Oversized saved conversation entry"
    );
    ensure!(line.key == entry, "Saved conversation entry ID changed");
    Ok(line)
}

fn update_text(body: &mut String, text: &str, append: bool) {
    if !append {
        body.clear();
    }
    let len = body.len() + text.len();
    if len <= MAX_BODY {
        body.push_str(text);
        return;
    }
    // Clip before copying. A single very large provider frame must not leave
    // its original allocation attached to a small visible excerpt.
    let cut = len - MAX_BODY + 64;
    let marker = "[Earlier output clipped]\n";
    if cut >= body.len() {
        let start = text.ceil_char_boundary(cut - body.len());
        body.clear();
        body.push_str(marker);
        body.push_str(&text[start..]);
    } else {
        body.replace_range(..body.ceil_char_boundary(cut), marker);
        body.push_str(text);
    }
}

impl Task {
    fn actor_scope(&self) -> (&str, Option<Provider>) {
        if let Some(review) = &self.history.review {
            return (&review.scope, Some(review.provider));
        }
        (self.storage.as_deref().unwrap_or(&self.key), self.provider)
    }

    pub(super) fn actor_key(&self, actor: &str) -> String {
        if actor.is_empty() {
            return String::new();
        }
        let (storage, provider) = self.actor_scope();
        Self::participant_key(storage, provider, actor)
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
        self.history.review = None;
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
    fn observe_participant(
        &mut self,
        epoch: Uuid,
        a: &Activity,
        id: &str,
        parent: String,
        lifecycle: bool,
    ) -> String {
        if id.is_empty() {
            return String::new();
        }
        let now = crate::subscriptions::now();
        let known = self.participants.iter().position(|v| v.id == id);
        let pos = if let Some(i) = known {
            i
        } else {
            if self.participants.len() >= MAX_PARTICIPANTS {
                let retired = self.participants.iter().position(|child| {
                    child.ended.is_some()
                        && child.id != parent
                        && !self.tickets.iter().any(|(actor, _)| actor == &child.id)
                        && !self.participants.iter().any(|p| p.parent == child.id)
                });
                let Some(i) = retired else {
                    // Preserve live controls and the ancestry of other agents.
                    // Additional actors still have fully attributed rows.
                    return parent;
                };
                self.participants.remove(i);
            }
            self.participants.push(crate::flow::Participant {
                id: id.into(),
                started: now,
                status: "running".into(),
                ..Default::default()
            });
            self.participants.len() - 1
        };
        // A nested tool can speak before the delegation arrives. Fill missing
        // ancestry once, without reparenting a known child or creating cycles.
        if self.participants[pos].parent.is_empty()
            && !parent.is_empty()
            && self.accepts_parent(id, &parent)
        {
            if known.is_some() {
                for line in self
                    .timeline
                    .iter_mut()
                    .chain(self.history.older.values_mut())
                {
                    if line.actor == id && line.parent.is_empty() {
                        Arc::make_mut(line).parent.clone_from(&parent);
                        if self.changed.insert(line.key.clone()) {
                            self.history.dirty_bytes += line.text.len() + line.title.len();
                        }
                    }
                }
            }
            self.participants[pos].parent = parent;
        }
        let provider = self.actor_scope().1;
        let child = &mut self.participants[pos];
        if !a.agent.is_empty() && (child.name.is_empty() || lifecycle) {
            child.name = limit(&a.agent, 200);
        }
        if lifecycle {
            if !a.title.is_empty() {
                child.assignment = limit(&a.title, 1200);
            }
            if !a.status.is_empty() {
                child.status = limit(&a.status, 64);
                if running(&child.status) {
                    if child.ended.take().is_some() {
                        child.started = now;
                    }
                } else {
                    child.ended.get_or_insert(now);
                }
            }
            if child.ended.is_some() {
                child.target = None;
            } else if provider == Some(Provider::Codex)
                && harness::identifier(&a.actor)
                && harness::identifier(&a.live_turn)
            {
                child.target = Some(crate::flow::ChildTarget {
                    epoch,
                    thread: a.actor.clone(),
                    turn: a.live_turn.clone(),
                    direct: a.direct_input,
                });
            }
        }
        child.parent.clone()
    }

    fn accepts_parent(&self, id: &str, parent: &str) -> bool {
        let mut ancestor = parent;
        for _ in 0..=self.participants.len() {
            if ancestor == id {
                return false;
            }
            let Some(next) = self.participants.iter().find(|p| p.id == ancestor) else {
                return true;
            };
            ancestor = &next.parent;
        }
        false
    }

    fn known_parents(&self) -> HashMap<String, String> {
        self.participants
            .iter()
            .filter(|child| !child.parent.is_empty())
            .map(|child| (child.id.clone(), child.parent.clone()))
            .collect()
    }
    pub(super) fn restore_messages(&mut self, db: &Connection) -> Result<()> {
        // Never replace edits still waiting for a checkpoint. Install the
        // new window only once all its rows have decoded successfully.
        if !self.changed.is_empty() {
            return Ok(());
        }
        let mut stmt = db.prepare_cached(
            "SELECT entry,body FROM transcript WHERE task=? ORDER BY seq DESC LIMIT ?",
        )?;
        let mut rows = stmt.query(params![self.key, WINDOW as i64])?;
        let mut timeline = crate::flow::Timeline::default();
        let mut changed = std::collections::HashSet::new();
        let parents = self.known_parents();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let mut line = decode(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?)?;
            if line.parent.is_empty()
                && let Some(parent) = parents.get(&line.actor)
            {
                line.parent.clone_from(parent);
            }
            if running(&line.status) {
                line.status = "interrupted".into();
                changed.insert(line.key.clone());
            }
            bytes += line.text.len() + line.title.len();
            timeline.push(line.into());
            if bytes >= MAX_VIEW {
                break;
            }
        }
        timeline.reverse();
        self.timeline = timeline;
        self.changed = changed;
        self.history = LiveHistory::default();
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
        for l in self.timeline.iter().chain(self.history.older.values()) {
            if self.changed.contains(&l.key) {
                stmt.execute(params![self.key, l.key, serde_json::to_string(&**l)?])?;
            }
        }
        Ok(())
    }
    pub(super) fn history_needs_checkpoint(&self) -> bool {
        // A timer alone cannot bound the number or size of events received in
        // a single provider burst. Count each dirty row once, even for deltas.
        self.changed.len() >= 128 || self.history.dirty_bytes >= MAX_VIEW / 4
    }
    pub(super) fn trim_after_save(&mut self) {
        self.changed.clear();
        self.history.older.clear();
        self.history.dirty_bytes = 0;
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
    /// Local annotations have fresh keys. A provider can update any entry in
    /// the current attempt, including ones no longer in the live window.
    pub(super) fn record(&mut self, epoch: Uuid, a: Activity) {
        let key = entry_key(epoch, &a.key);
        let index = self.timeline.iter().rposition(|v| v.key == key);
        self.merge_record(epoch, key, index, a);
    }
    pub(super) fn record_in(&mut self, db: &Connection, epoch: Uuid, a: Activity) -> Result<()> {
        let key = entry_key(epoch, &a.key);
        let index = self.timeline.iter().rposition(|v| v.key == key);
        if index.is_none() && !a.key.is_empty() && !self.history.older.contains_key(&key) {
            let mut stmt =
                db.prepare_cached("SELECT body FROM transcript WHERE task=? AND entry=?")?;
            let mut rows = stmt.query(params![self.key, key])?;
            if let Some(row) = rows.next()? {
                let line = decode(&key, row.get_ref(0)?.as_str()?)?;
                self.history.older.insert(key.clone(), line.into());
            }
        }
        self.merge_record(epoch, key, index, a);
        Ok(())
    }
    fn merge_record(&mut self, epoch: Uuid, key: String, index: Option<usize>, mut a: Activity) {
        let prior = index
            .map(|i| &self.timeline[i])
            .or_else(|| self.history.older.get(&key));
        let mut actor = self.actor_key(&a.actor);
        let mut parent = self.actor_key(&a.parent);
        let mut lifecycle = a.kind == "subagent";
        if let Some(line) = prior {
            if !line.actor.is_empty() {
                if !actor.is_empty() && actor != line.actor {
                    // A conflicting notification cannot move an existing
                    // command, its output or its controls to another agent.
                    if !self.changed.contains(&key) {
                        self.history.older.remove(&key);
                    }
                    return;
                }
                actor.clone_from(&line.actor);
            }
            if !line.parent.is_empty() {
                parent.clone_from(&line.parent);
            }
            if a.kind.is_empty() {
                lifecycle = line.kind == "subagent";
            }
            if !line.status.is_empty()
                && !running(&line.status)
                && running(&a.status)
                && a.live_turn.is_empty()
            {
                a.status.clear();
            }
        } else if a.kind.is_empty() && a.title.is_empty() && a.text.is_empty() {
            // A standalone completion has no content or identity to display.
            return;
        }
        let parent = self.observe_participant(epoch, &a, &actor, parent, lifecycle);
        let line = if let Some(i) = index {
            &mut self.timeline[i]
        } else if let Some(saved) = self.history.older.get_mut(&key) {
            saved
        } else {
            self.timeline.push(
                Line {
                    key: key.clone(),
                    at: crate::subscriptions::now(),
                    ..Default::default()
                }
                .into(),
            );
            self.timeline.last_mut().unwrap()
        };
        let row = Arc::make_mut(line);
        if !self.changed.insert(key) {
            self.history.dirty_bytes = self
                .history
                .dirty_bytes
                .saturating_sub(row.text.len() + row.title.len());
        }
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
        if row.kind == "user"
            && !a.append
            && !a.text.is_empty()
            && a.text.len() <= harness::MAX_MESSAGE_BYTES
        {
            row.text = a.text;
        } else if !a.text.is_empty() {
            update_text(&mut row.text, &a.text, a.append);
        }
        if row.kind == "assistant" && row.actor.is_empty() {
            self.history.root_reply = Some(epoch);
        }
        self.history.dirty_bytes += row.text.len() + row.title.len();
    }
    pub(super) fn review_activity(&mut self, epoch: Uuid, c: &Choice, status: &str) {
        if let Some(review) = &self.history.review
            && !self.timeline.iter().any(|l| l.key == review.activity.key)
        {
            self.history
                .older
                .insert(review.activity.key.clone(), review.activity.clone());
        }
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
        if status == "running" {
            // The review runs in a new provider session and never resumes.
            // Its isolated scope must not replace the primary chat session.
            self.history.review = Some(Review {
                scope: format!("review-{epoch}"),
                provider: c.provider,
                activity: self.timeline.last().unwrap().clone(),
            });
        }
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
        let mut message = self.history.root_reply == Some(epoch);
        for line in self
            .timeline
            .iter_mut()
            .chain(self.history.older.values_mut())
        {
            if !line.key.starts_with(&prefix) {
                continue;
            }
            if line.kind == "assistant"
                && line.actor.is_empty()
                && line.agent == reviewer.as_deref().unwrap_or_default()
            {
                message = true;
            }
            if running(&line.status) {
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
    /// A task may contain only an unstarted local goal. In that case the
    /// first-message field, not the follow-up field, is visible.
    pub fn has_transcript(&self, index: usize) -> bool {
        self.tasks.get(&index).is_some_and(|t| {
            t.damaged
                || !t.local
                || t.base.is_some()
                || !t.objective.is_empty()
                || t.session.is_some()
                || t.queued.is_some()
                || t.dispatched.is_some()
        })
    }

    // Restore only the public conversation IDs before constructing the UI and
    // worker catalogs. The body of each task is read under the workspace lock.
    pub fn restore_chats(project: &mut Project) -> Result<()> {
        ensure!(project.profile.is_some(), "Select a project");
        let state = history::private_dir("XDG_STATE_HOME", ".local/state")?;
        project.bind_checkout(&state)?;
        let id = project.id();
        let file = state.join(&id).join("tasks.sqlite3");
        // Keep task order and append draft-only conversations once, without
        // rescanning the catalog for every restored chat.
        let mut known: std::collections::HashSet<_> = project
            .items
            .iter()
            .filter(|item| item.is_chat())
            .map(|item| item.slug.clone())
            .collect();
        let mut restore = |slug: String| {
            if known.insert(slug.clone())
                && let Ok(item) = crate::project::Item::chat(slug)
            {
                project.items.push(item);
            }
        };
        if file.try_exists()? {
            let db = Connection::open_with_flags(
                file,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            if history::has_task_schema(&db)? {
                let mut statement =
                    db.prepare("SELECT slug FROM tasks WHERE slug LIKE '@chat-%' ORDER BY rowid")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    if let Ok(slug) = row.get::<_, String>(0) {
                        restore(slug);
                    }
                }
            }
        }
        let journal = Journal::open(id, false)?;
        for slug in journal.unsent_chats()? {
            restore(slug);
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
