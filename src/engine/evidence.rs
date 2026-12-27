//! A transcript link addresses one immutable measurement in its own task.
//! Checking the visible report never creates a snapshot or starts a server.
use super::*;
use crate::{snapshot, visual::Report};

impl Engine {
    pub fn evidence(&self, i: usize, request: Option<(String, Uuid)>) -> Result<()> {
        let Some(task) = self.tasks.get(&i) else {
            ensure!(
                request.is_none(),
                "No saved visual report in this conversation"
            );
            return Ok(());
        };
        let latest = task.visual.as_ref();
        let (mut report, token) = if let Some((key, token)) = request {
            let report = if let Some(latest) = latest.filter(|r| r.key() == key) {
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
            (report, Some(token))
        } else {
            let Some(current) = latest.filter(|r| !r.historical()) else {
                return Ok(());
            };
            (current.clone(), None)
        };
        if !task.local || !task.latest_pair().is_ok_and(|pair| pair == report.ids) {
            report.mark_stale();
        }
        let root = self
            .project
            .profile
            .as_ref()
            .context("No local project")?
            .root
            .clone();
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
            if let Some(token) = token {
                let _ = events.try_send(Event::Evidence(
                    token,
                    verified.map(|()| report).map_err(|e| format!("{e:#}")),
                ));
            }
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
