//! A workspace has a single conversation finder. Keep at most one running
//! SQLite reader and one replacement query, even when requests arrive faster
//! than a scan can complete.
use super::*;
use crate::flow::Page;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

struct Search {
    file: PathBuf,
    task: String,
    parents: HashMap<String, String>,
    query: String,
    before: i64,
    token: Uuid,
    events: async_channel::Sender<Event>,
}

#[derive(Default)]
struct Pending {
    running: bool,
    next: Option<Search>,
}

#[derive(Default)]
struct Reader {
    generation: AtomicU64,
    pending: Mutex<Pending>,
}

#[derive(Default)]
pub(in crate::engine) struct HistorySearch(Arc<Reader>);

impl HistorySearch {
    pub(in crate::engine) fn cancel(&self) {
        let mut pending = self.0.pending.lock().unwrap();
        self.0.generation.fetch_add(1, Ordering::Relaxed);
        pending.next = None;
    }

    fn submit(&self, search: Search) {
        let mut pending = self.0.pending.lock().unwrap();
        self.0.generation.fetch_add(1, Ordering::Relaxed);
        pending.next = Some(search);
        if pending.running {
            return;
        }
        pending.running = true;
        let reader = self.0.clone();
        tokio::task::spawn_blocking(move || {
            loop {
                let mut pending = reader.pending.lock().unwrap();
                let Some(search) = pending.next.take() else {
                    pending.running = false;
                    return;
                };
                let generation = reader.generation.load(Ordering::Relaxed);
                drop(pending);
                let stale = || {
                    reader.generation.load(Ordering::Relaxed) != generation
                        || search.events.is_closed()
                };
                let page = search.run(stale).map_err(|e| format!("{e:#}"));
                if !stale() {
                    let _ = search.events.try_send(Event::Results(search.token, page));
                }
            }
        });
    }
}

impl Drop for HistorySearch {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Search {
    fn run(&self, stale: impl Fn() -> bool) -> Result<Page> {
        let db =
            Connection::open_with_flags(&self.file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_millis(100))?;
        let mut page = scan(&db, &self.task, &self.query, self.before, stale)?;
        // A delegation can arrive after this child's early rows have left
        // the live window. Resolve their parent without rewriting the archive.
        for line in &mut page.entries {
            if line.parent.is_empty()
                && let Some(parent) = self.parents.get(&line.actor)
            {
                Arc::make_mut(line).parent.clone_from(parent);
            }
        }
        Ok(page)
    }
}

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
        self.history_search.submit(Search {
            file: self.state.join("tasks.sqlite3"),
            task: task.key.clone(),
            parents: task.known_parents(),
            query,
            before,
            token,
            events: self.events.clone(),
        });
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn search_page(db: &Connection, task: &str, query: &str, before: i64) -> Result<Page> {
    scan(db, task, query, before, || false)
}

pub(super) fn scan(
    db: &Connection,
    task: &str,
    query: &str,
    mut before: i64,
    stale: impl Fn() -> bool,
) -> Result<Page> {
    let query = query.trim().to_lowercase();
    let mut statement = db.prepare(
        "SELECT seq,entry,body FROM transcript
         WHERE task=? AND seq<? ORDER BY seq DESC LIMIT 128",
    )?;
    let mut page = Page::default();
    let mut bytes = 0;
    // Drop the read snapshot between batches so a sparse match cannot pin the
    // WAL for an entire conversation. The keyset cursor always moves backwards.
    loop {
        let mut rows = statement.query(params![task, before])?;
        let mut batch = 0;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            ensure!(!stale(), "Search cancelled");
            before = row.get(0)?;
            let body = row.get_ref(2)?.as_str()?;
            let line = decode(row.get_ref(1)?.as_str()?, body)?;
            batch += body.len();
            count += 1;
            if matches_query(&line, &query) {
                if page.entries.len() >= 24 || bytes >= 512 * 1024 {
                    // This is the first result for the next page. Skip any
                    // nonmatching rows we have already scanned on its behalf.
                    page.older = Some(before + 1);
                    return Ok(page);
                }
                bytes += line.text.len() + line.title.len();
                page.entries.push(line.into());
            }
            if batch >= MAX_VIEW {
                break;
            }
        }
        if count < 128 && batch < MAX_VIEW {
            return Ok(page);
        }
    }
}

fn matches_query(line: &Line, query: &str) -> bool {
    // A turn summary is not something anyone said or ran.
    line.kind != "turn"
        && (query.is_empty()
            || [
                &line.title,
                &line.agent,
                &line.actor,
                &line.kind,
                &line.status,
                &line.cwd,
                &line.text,
            ]
            .iter()
            .any(|s| s.to_lowercase().contains(query)))
}

#[cfg(test)]
#[test]
fn queued_searches_are_replaced_and_cancelled_per_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("tasks.sqlite3");
    let db = Connection::open(&file)?;
    super::tests::schema(&db)?;
    let mut task = Task {
        key: new_key(),
        ..Default::default()
    };
    task.record(
        Uuid::new_v4(),
        Activity {
            kind: "command".into(),
            actor: "nested".into(),
            title: "Test".into(),
            ..Default::default()
        },
    );
    task.store_messages(&db)?;
    let (events, rx) = async_channel::unbounded();
    let request = |token| Search {
        file: file.clone(),
        task: task.key.clone(),
        parents: HashMap::from([(task.actor_key("nested"), task.actor_key("planner"))]),
        query: "Test".into(),
        before: i64::MAX,
        token,
        events: events.clone(),
    };
    let first = HistorySearch::default();
    let other = HistorySearch::default();
    let expected = [Uuid::new_v4(), Uuid::new_v4()];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()?;
    runtime.block_on(async {
        // Hold the only reader thread until all requests have been queued.
        let (ready, wait) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = ready.send(());
            let _ = gate.recv();
        });
        wait.await?;
        first.submit(request(Uuid::new_v4()));
        other.submit(request(expected[1]));
        first.cancel();
        first.submit(request(Uuid::new_v4()));
        first.submit(request(expected[0]));
        release.send(())?;
        blocker.await?;
        let mut received = std::collections::HashSet::new();
        for _ in 0..2 {
            let result = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await??;
            let Event::Results(id, Ok(page)) = result else {
                bail!("Missing history response");
            };
            assert_eq!(page.entries[0].parent, task.actor_key("planner"));
            received.insert(id);
        }
        assert_eq!(received, std::collections::HashSet::from(expected));
        Ok::<(), anyhow::Error>(())
    })?;
    drop(runtime);
    assert!(rx.is_empty());
    Ok(())
}
