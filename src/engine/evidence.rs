//! A transcript link addresses one immutable measurement in its own task.
//! Checking the visible report never creates a snapshot or starts a server.
use super::*;
use crate::{snapshot, visual::Report};

use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeSet;

/// Only the visible conversation has a monitor. Notifications coalesce and
/// a single reader verifies the digest. A changed timestamp alone is never
/// evidence that a different revision is on disk.
pub(super) struct Watch {
    index: usize,
    key: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn current(root: &Path, report: &Report) -> bool {
    report.verify(&report.ids).is_ok()
        && snapshot::working(root, root)
            .is_ok_and(|files| snapshot::digest(&files) == report.ids[1])
}

fn listen(root: &Path, report: &Report, wake: mpsc::Sender<()>) -> Result<RecommendedWatcher> {
    let files = snapshot::working(root, root)?;
    let mut dirs = BTreeSet::new();
    dirs.insert(root.to_owned());
    for name in files.keys() {
        for parent in Path::new(name).ancestors().skip(1) {
            if !dirs.insert(root.join(parent)) {
                break;
            }
            ensure!(
                dirs.len() <= 2048,
                "Use timed verification for large projects"
            );
        }
    }
    drop(files);
    for image in &report.images {
        if let Some(parent) = image.parent() {
            dirs.insert(parent.to_owned());
        }
    }
    let mut watcher = RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            if event.is_err() || event.is_ok_and(|e| !e.kind.is_access() || e.need_rescan()) {
                let _ = wake.try_send(());
            }
        },
        Config::default()
            .with_follow_symlinks(false)
            .with_event_kinds(notify::EventKindMask::CORE),
    )?;
    for dir in dirs {
        ensure!(
            dir.canonicalize()? == dir,
            "The project changed while subscribing"
        );
        watcher.watch(&dir, RecursiveMode::NonRecursive)?;
    }
    Ok(watcher)
}

impl Engine {
    pub fn watch_evidence(&mut self, i: usize) {
        let latest = self
            .tasks
            .get(&i)
            .filter(|t| t.local && !self.closing)
            .and_then(|task| {
                task.visual.as_ref().filter(|r| {
                    !r.historical() && task.latest_pair().is_ok_and(|pair| pair == r.ids)
                })
            });
        let Some(report) = latest else {
            self.evidence_watch = None;
            return;
        };
        let key = report.key();
        if self
            .evidence_watch
            .as_ref()
            .is_some_and(|w| w.index == i && w.key == key)
        {
            return;
        }
        let root = self.store_root();
        let report = report.clone();
        let tx = self.tx.clone();
        let handle = tokio::spawn(async move {
            let (wake, mut changed) = mpsc::channel(1);
            let dir = root.clone();
            let source = report.clone();
            let watcher = blocking(move || listen(&dir, &source, wake)).await.ok();
            loop {
                // Check after registration too, covering the startup race.
                let dir = root.clone();
                let source = report.clone();
                if !blocking(move || Ok(current(&dir, &source)))
                    .await
                    .unwrap_or(false)
                {
                    let _ = tx.send(Request::StaleEvidence(i, report.key()));
                    return;
                }
                if watcher.is_some() {
                    // A long fallback catches missed events and additions in
                    // previously empty directories outside the source set.
                    if tokio::time::timeout(Duration::from_secs(60), changed.recv())
                        .await
                        .is_ok()
                    {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        while changed.try_recv().is_ok() {}
                    }
                } else {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        });
        self.evidence_watch = Some(Watch {
            index: i,
            key,
            handle,
        });
    }

    fn store_root(&self) -> PathBuf {
        self.project
            .profile
            .as_ref()
            .expect("claimed project")
            .root
            .clone()
    }

    pub fn evidence(&self, i: usize, key: String, token: Uuid) -> Result<()> {
        let task = self
            .tasks
            .get(&i)
            .context("No saved visual report in this conversation")?;
        let mut report = if let Some(latest) = task.visual.as_ref().filter(|r| r.key() == key) {
            latest.clone()
        } else {
            let body: String = self
                .db
                .query_row(
                    "SELECT body FROM evidence WHERE task=? AND report=?",
                    params![task.key, key],
                    |row| row.get(0),
                )
                .context("The saved views are unavailable. Run a new visual check.")?;
            let mut saved: Box<Report> = serde_json::from_str(&body)?;
            ensure!(saved.key() == key, "The saved visual report changed");
            saved.mark_stale();
            saved
        };
        if !task.local || !task.latest_pair().is_ok_and(|pair| pair == report.ids) {
            report.mark_stale();
        }
        let root = self.store_root();
        let tx = self.tx.clone();
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let verified = report.verify(&report.ids);
            if !report.historical()
                && (verified.is_err()
                    || !snapshot::working(&root, &root)
                        .is_ok_and(|files| snapshot::digest(&files) == report.ids[1]))
            {
                report.mark_stale();
                let _ = tx.send(Request::StaleEvidence(i, report.key()));
            }
            let _ = events.try_send(Event::Evidence(
                token,
                verified.map(|()| report).map_err(|e| format!("{e:#}")),
            ));
        });
        Ok(())
    }

    pub fn retire_evidence(&mut self, i: usize, key: &str) -> Result<()> {
        if let Some(report) = self
            .tasks
            .get_mut(&i)
            .and_then(|task| task.visual.as_mut())
            .filter(|r| r.key() == key && !r.historical())
        {
            report.mark_stale();
            self.save(i)?;
        }
        Ok(())
    }
}
