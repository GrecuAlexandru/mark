//! Read checkout state off the worker's control loop. Writes require an
//! exact preview token and an idle project, and serialize with new turns.
use super::*;
use crate::checkout::{self, Diff, Overview, Scope, Undo};

#[derive(Debug)]
pub enum Query {
    Overview,
    Diff(String, Scope),
    Confirm(Undo),
}

#[derive(Debug)]
pub enum Response {
    Overview(Overview),
    Diff(Diff),
    Restored,
}

impl Engine {
    pub async fn checkout(
        &mut self,
        i: usize,
        token: Uuid,
        query: Query,
        reviewing: bool,
    ) -> Result<()> {
        ensure!(
            i < self.project.items.len() && !self.closing,
            "Workspace closed"
        );
        self.project.verify_checkout()?;
        let task = self.tasks.get(&i);
        let point = task.filter(|t| t.local).and_then(|t| t.checkpoint.clone());
        let note = task.and_then(|t| t.checkpoint_error.clone());
        let events = self.events.clone();
        let store = self.store.clone();
        if let Query::Confirm(undo) = query {
            ensure!(
                !self.working() && self.queue.is_empty() && !reviewing && !self.writes_blocked,
                "Stop active work and close review before undoing a file"
            );
            self.load_conversation(i)?;
            let checkpoint = point.context("No turn checkpoint here")?;
            // No other request can pass the idle gate between the comparison
            // and the journaled exchange. The checkout layer still rechecks
            // concurrent editor saves, branch, index, mode and file identity.
            let outcome = blocking(move || checkout::confirm(&store, &checkpoint, &undo)).await;
            if let Err(e) = outcome {
                self.writes_blocked = !self
                    .store
                    .recover()
                    .is_ok_and(|ops| ops.iter().all(|(_, phase)| phase != "conflict"));
                return Err(e);
            }
            if let Some(task) = self.tasks.get_mut(&i) {
                task.note("system","Local undo","Restored the selected change to its pre-turn content. The index was left intact.","done");
                if let Some(report) = &mut task.visual {
                    report.mark_stale();
                }
                self.save(i)?;
            }
            let _ = events.try_send(Event::Checkout(token, Ok(Response::Restored)));
            return Ok(());
        }
        let labels = task.map(|t| {
            let people = t
                .participants
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect::<HashMap<_, _>>();
            (
                t.storage.as_ref().unwrap_or(&t.key).clone(),
                t.provider,
                t.session.clone(),
                people,
            )
        });
        tokio::spawn(async move {
            let result = blocking(move || match query {
                Query::Overview => {
                    let mut view = checkout::overview(&store, point.as_ref())?;
                    if let Some(reason) = note {
                        view.notice = Some(format!("Turn checkpoint unavailable · {reason}"));
                    }
                    if let Some((storage, provider, session, people)) = labels {
                        for file in &mut view.files {
                            if let Some(id) = &file.agent {
                                let key = Task::participant_key(&storage, provider, id);
                                file.agent = Some(if session.as_ref() == Some(id) {
                                    "Orchestrator".to_owned()
                                } else {
                                    people
                                        .get(&key)
                                        .cloned()
                                        .unwrap_or_else(|| "Agent".to_owned())
                                });
                            }
                        }
                    }
                    Ok(Response::Overview(view))
                }
                Query::Diff(path, scope) => Ok(Response::Diff(checkout::diff(
                    &store,
                    point.as_ref(),
                    &path,
                    scope,
                )?)),
                Query::Confirm(_) => unreachable!(),
            })
            .await;
            let _ = events.try_send(Event::Checkout(token, result.map_err(|e| format!("{e:#}"))));
        });
        Ok(())
    }
}
