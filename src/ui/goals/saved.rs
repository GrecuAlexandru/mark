//! Unsubmitted fields live in the project journal. Earlier *saved* goals
//! are loaded in small read-only pages from the conversation ledger.
use super::*;
use crate::engine::goals::Archive;
use uuid::Uuid;

#[derive(serde::Serialize, serde::Deserialize)]
struct Draft {
    target: Option<String>,
    creating: bool,
    text: String,
    turns: u32,
    budget: u64,
    native: bool,
}

#[derive(Default)]
pub(super) struct Earlier {
    request: Option<Uuid>,
    page: Archive,
    cursors: Vec<i64>,
    expanded: Option<usize>,
    visible: bool,
}

impl Desk {
    pub(super) fn draft_outcome(&self) -> Option<String> {
        let raw = self.goal_drafts.get(&self.index)?;
        let draft: Draft = serde_json::from_str(raw).ok()?;
        if draft.creating && draft.target.as_ref() == self.goal().map(|g| &g.id) {
            draft
                .text
                .trim()
                .lines()
                .next()
                .map(|line| uploads::title_preview(line, 120))
        } else {
            None
        }
    }

    pub(in crate::ui) fn leave_goal_history(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(editor) = &mut self.goal_editor
            && editor.earlier.visible
        {
            editor.earlier.visible = false;
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn restore_goal_draft(
        &mut self,
        provider: Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.index;
        let key = self.goal().map(|g| g.id.clone());
        let finished = self.goal().is_some_and(|g| g.state.finished());
        let Some(editor) = &mut self.goal_editor else {
            return;
        };
        if let Some(raw) = self.goal_drafts.get(&index) {
            match serde_json::from_str::<Draft>(raw) {
                Ok(draft) if draft.target == key && draft.budget <= i64::MAX as u64 => {
                    editor.turns = draft.turns;
                    editor.budget = draft.budget;
                    editor.native = provider == Provider::Codex && draft.native;
                    if draft.creating && finished {
                        editor.creating_for = key.clone();
                    }
                    editor.field.update(cx, |field, cx| {
                        field.set_value(uploads::content(draft.text), window, cx)
                    });
                }
                Ok(_) => (), // A completed or archived goal cannot retarget a draft.
                Err(_) => editor.error = Some("The local goal draft could not be read.".into()),
            }
        }
        let field = editor.field.clone();
        cx.subscribe(&field, move |this, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && this.index == index
                && this.goal_editor.as_ref().is_some_and(|e| e.field == field)
            {
                uploads::refresh(&field, cx);
                this.save_goal_draft(cx);
            }
        })
        .detach();
        if key.is_some() {
            self.goal_page(0, cx);
        }
    }

    pub(super) fn save_goal_draft(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.goal_editor else {
            return;
        };
        let text = editor.field.read(cx).value().to_string();
        let data = if text.is_empty() {
            if self.goal_drafts.remove(&self.index).is_none() {
                return;
            }
            String::new()
        } else {
            let draft = Draft {
                target: self.goal().map(|g| g.id.clone()),
                creating: self.goal().is_none() || editor.creating_for.is_some(),
                text,
                turns: editor.turns,
                budget: editor.budget,
                native: editor.native,
            };
            let Ok(raw) = serde_json::to_string(&draft) else {
                return;
            };
            if self.goal_drafts.get(&self.index) == Some(&raw) {
                return;
            }
            self.goal_drafts.insert(self.index, raw.clone());
            raw
        };
        if self.tx.send(Request::GoalDraft(self.index, data)).is_err() {
            self.save_error =
                Some("Could not save your goal draft. Copy it before leaving.".into());
        }
        cx.notify();
    }

    pub(in crate::ui) fn goal_committed(
        &mut self,
        index: usize,
        saved: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only clear the field the worker accepted. A newer edit may have
        // arrived while the SQLite checkpoint was being written.
        if let Some(text) = &saved
            && let Some(local) = self.goal_drafts.get(&index)
            && let Ok(draft) = serde_json::from_str::<Draft>(local)
            // Goal outlines preserve whitespace. Checkpoint evidence is trimmed.
            && (if draft.creating { draft.text.as_str() } else { draft.text.trim() }) != text
        {
            return;
        }
        self.goal_drafts.remove(&index);
        if index == self.index
            && let Some(editor) = &mut self.goal_editor
        {
            let created = editor.creating_for.take().is_some();
            if saved.is_none_or(|text| editor.field.read(cx).value().trim() == text.trim()) {
                editor
                    .field
                    .update(cx, |field, cx| field.set_value("", window, cx));
            }
            if created {
                self.goal_page(0, cx);
            }
        }
    }

    fn goal_page(&mut self, direction: i8, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.goal_editor else {
            return;
        };
        let history = &mut editor.earlier;
        match direction {
            0 => history.cursors = vec![i64::MAX],
            1 if history.page.older.is_some() => history.cursors.push(history.page.older.unwrap()),
            -1 if history.cursors.len() > 1 => {
                history.cursors.pop();
            }
            _ => return,
        }
        let request = Uuid::new_v4();
        history.request = Some(request);
        if self
            .tx
            .send(Request::GoalHistory(
                self.index,
                request,
                *history.cursors.last().unwrap(),
            ))
            .is_err()
        {
            editor.error = Some("The local history worker closed.".into());
            history.request = None;
        }
        cx.notify();
    }

    pub(in crate::ui) fn received_goals(&mut self, token: Uuid, page: Result<Archive, String>) {
        let Some(editor) = self
            .goal_editor
            .as_mut()
            .filter(|e| e.earlier.request == Some(token))
        else {
            return;
        };
        let history = &mut editor.earlier;
        history.request = None;
        match page {
            Ok(page) => {
                history.page = page;
                history.expanded = None;
            }
            Err(error) => editor.error = Some(error),
        }
    }

    pub(super) fn earlier_goals(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let history = &editor.earlier;
        let mut content = measure().gap_3().py_5().child(
            row()
                .child(heading("Earlier goals"))
                .child(div().flex_1())
                .child(
                    action("back-to-goal", "Current goal")
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.leave_goal_history(cx);
                        })),
                ),
        );
        for (i, goal) in history.page.items.iter().enumerate() {
            let open = history.expanded == Some(i);
            let outcome = uploads::display(&goal.outcome);
            content = content.child(
                item(("earlier-goal", i), outcome.clone(), open)
                    .test_support()
                    .child(icon(
                        if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        14.,
                        MUTED,
                    ))
                    .when(open, |row| row.h_auto().py_1())
                    .child(
                        text(outcome, UI, INK)
                            .min_w_0()
                            .flex_1()
                            .when(!open, |t| t.truncate())
                            .when(open, |t| t.line_height(px(20.))),
                    )
                    .child(caption(goal.state.label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = &mut this.goal_editor {
                            editor.earlier.expanded = (!open).then_some(i);
                            cx.notify();
                        }
                    })),
            );
            if open {
                let mut facts = vec![if goal.native {
                    "Codex goal".to_string()
                } else {
                    "Mark checklist".to_string()
                }];
                if goal.turns > 0 {
                    facts.push(agent::count_label(goal.turns as usize, "turn"));
                }
                if goal.spent() > 0 {
                    facts.push(format!("{} tokens", insights::number(Some(goal.spent()))));
                }
                let mut detail = column()
                    .gap_2()
                    .px_3()
                    .pb_2()
                    .child(caption(facts.join("  ·  ")))
                    .child(text(goal.checkpoint.clone(), UI, BODY));
                for step in &goal.milestones {
                    detail = detail.child(
                        row()
                            .gap_2()
                            .child(icon(
                                if step.checked {
                                    IconName::CircleCheck
                                } else {
                                    IconName::Square
                                },
                                14.,
                                MUTED,
                            ))
                            .child(
                                text(uploads::display(&step.title), UI, BODY)
                                    .min_w_0()
                                    .flex_1(),
                            )
                            .when(step.reported && !step.checked, |r| {
                                r.child(caption("Reported"))
                            }),
                    );
                }
                if !goal.evidence.is_empty() {
                    detail = detail
                        .child(separator().my_1())
                        .child(caption("Evidence and checkpoints"));
                    for note in goal.evidence.iter().rev() {
                        detail = detail.child(text(note.clone(), UI, BODY).line_height(px(20.)));
                    }
                }
                content = content.child(detail);
            }
        }
        if let Some(error) = &editor.error {
            content = content.child(text(error.clone(), UI, WARN));
        }
        let can_page = history.request.is_none();
        let navigation = row()
            .gap_1()
            .when(history.cursors.len() > 1, |r| {
                r.child(
                    action("newer-goals", "Newer")
                        .ghost()
                        .disabled(!can_page)
                        .on_click(cx.listener(|this, _, _, cx| this.goal_page(-1, cx))),
                )
            })
            .child(div().flex_1())
            .when(history.page.older.is_some(), |r| {
                r.child(
                    action("older-goals", "Older")
                        .ghost()
                        .disabled(!can_page)
                        .on_click(cx.listener(|this, _, _, cx| this.goal_page(1, cx))),
                )
            });
        column().size_full().child(
            div()
                .size_full()
                .id("previous-goals-scroll")
                .overflow_y_scroll()
                .child(content.child(navigation)),
        )
    }
}

impl Earlier {
    pub(super) fn visible(&self) -> bool {
        self.visible
    }
    pub(super) fn available(&self) -> bool {
        !self.page.items.is_empty()
    }
    pub(super) fn show(&mut self) {
        self.visible = true;
    }
}
