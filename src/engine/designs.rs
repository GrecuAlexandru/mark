//! Preview immutable source pairs. Only a native owner action may select
//! a revision. Tool callbacks and the browser bridge cannot make that choice.
use super::*;
use crate::{design::Design, project::Item};

impl Engine {
    fn design(&self, index: usize, id: &str) -> Result<&Design> {
        ensure!(
            !self.closing && self.project.is_available(index),
            "Conversation unavailable"
        );
        let task = self
            .tasks
            .get(&index)
            .filter(|task| task.local && !task.damaged)
            .context("No active conversation for this comparison")?;
        let design = task
            .designs
            .iter()
            .find(|d| d.summary.id == id)
            .context("This design comparison is no longer available")?;
        ensure!(
            design.summary.ids[0] == design.base.id
                && design.summary.ids[0] != design.summary.ids[1],
            "Saved design references changed"
        );
        Ok(design)
    }

    pub(crate) async fn design_pair(&mut self, index: usize, id: &str) -> Result<(Item, Pair)> {
        let design = self.design(index, id)?;
        let slug = design.summary.slug.clone();
        let profile = self
            .project
            .profile
            .clone()
            .context("Missing project profile")?;
        let source = self
            .project
            .profile_source()
            .context("Reopen the trusted project profile")?;
        self.project.verify_checkout()?;
        // A newly created component may not have reached the sidebar yet.
        let item = blocking(move || {
            source.verify()?;
            profile
                .read_inventory()?
                .into_iter()
                .find(|item| item.slug == slug)
                .context("The component is no longer in the local catalog")
        })
        .await?;
        Ok((
            item,
            Pair {
                store: self.store.clone(),
                ids: design.summary.ids.clone(),
                evidence: None,
            },
        ))
    }

    pub(crate) fn design_reviewed(
        &mut self,
        index: usize,
        id: &str,
        ids: &[String; 2],
    ) -> Result<()> {
        let design = self.design(index, id)?;
        ensure!(design.summary.ids == *ids, "Preview changed while opening");
        if !design.summary.reviewed {
            let task = self.tasks.get_mut(&index).unwrap();
            let entry = task
                .designs
                .iter_mut()
                .find(|d| d.summary.id == id)
                .unwrap();
            entry.summary.reviewed = true;
            self.save(index)?;
        }
        Ok(())
    }

    pub(crate) async fn keep_design(&mut self, index: usize, id: &str, keep_b: bool) -> Result<()> {
        ensure!(
            !self.working() && self.queue.is_empty() && !self.writes_blocked,
            "Wait until the project is idle and any checkout conflicts are resolved"
        );
        self.project.verify_checkout()?;
        self.load_conversation(index)?;
        let design = self.design(index, id)?.clone();
        ensure!(
            design.summary.reviewed && design.summary.kept.is_none(),
            "Open the comparison before choosing an undecided design"
        );
        let source = self
            .project
            .profile_source()
            .context("Reopen the trusted project profile")?;
        let store = self.store.clone();
        let name = design.summary.slug.clone();
        blocking(move || {
            source.verify()?;
            let [a, b] = &design.summary.ids;
            ensure!(
                store.changes(a, b)? == design.summary.files,
                "The reviewed file list has changed"
            );
            store.keep_design(&design.base, b, keep_b, &design.summary.id)
        })
        .await?;
        let task = self.tasks.get_mut(&index).unwrap();
        let entry = task
            .designs
            .iter_mut()
            .find(|d| d.summary.id == id)
            .unwrap();
        entry.summary.kept = Some(keep_b);
        let side = if keep_b { "B · Opus" } else { "A · Astra" };
        task.note(
            "system",
            "Design chosen",
            &format!("{name} · Kept {side}"),
            "",
        );
        self.save(index)
    }
}
