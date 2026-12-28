//! Goal editing is a reading-column view like history search. The action
//! that can start work always states its scope and needs an explicit click.
use super::*;
mod saved;
use crate::engine::goals::{Edit, Goal, State as GoalState};

pub(super) struct Editor {
    field: Entity<TextareaState>,
    turns: u32,
    budget: u64,
    native: bool,
    creating_for: Option<String>,
    confirm_cancel: bool,
    error: Option<String>,
    earlier: saved::Earlier,
}

fn token_limit(budget: u64) -> String {
    if budget == 0 {
        "No token limit".into()
    } else if budget.is_multiple_of(1000) {
        format!("{}k tokens", budget / 1000)
    } else {
        format!("{budget} tokens")
    }
}

impl Desk {
    pub(super) fn goal_attachment_field(&self) -> Option<&Entity<TextareaState>> {
        let editor = self.goal_editor.as_ref()?;
        (!editor.earlier.visible()
            && self
                .goal()
                .is_none_or(|g| editor.creating_for.as_ref() == Some(&g.id)))
        .then_some(&editor.field)
    }

    fn goal(&self) -> Option<&Goal> {
        self.agents.panels.get(&self.index)?.goal.as_deref()
    }

    pub(super) fn open_goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.profile.is_none()
            || self.view_only()
            || !self.loaded
            || self
                .agents
                .panels
                .get(&self.index)
                .is_some_and(|p| p.approval.is_some())
        {
            return;
        }
        let provider = self
            .agents
            .panels
            .get(&self.index)
            .and_then(|p| p.provider)
            .unwrap_or_else(|| self.agents.provider(self.index));
        let field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 9)
                .submit_on_enter(false)
        });
        if self.goal().is_none() {
            field.update(cx, |f, cx| f.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
        self.finder = None;
        self.git = None;
        self.extensions.close_menu();
        self.agents.confirm = None;
        self.goal_editor = Some(Editor {
            field,
            turns: 0,
            budget: 0,
            native: provider == Provider::Codex,
            creating_for: None,
            confirm_cancel: false,
            error: None,
            earlier: Default::default(),
        });
        self.restore_goal_draft(provider, window, cx);
        cx.notify();
    }

    pub(super) fn close_goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.upload = None;
        self.goal_editor = None;
        self.focus_composer(window, cx);
        cx.notify();
    }

    pub(super) fn goal_link(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.view_only() {
            return None;
        }
        let (summary, label, color) = if let Some(g) = self.goal().filter(|g| !g.state.finished()) {
            let label = if self.agents.panels.get(&self.index)?.goal_running {
                "Running"
            } else {
                g.state.label()
            };
            (
                uploads::display(&g.outcome),
                label,
                if g.state == GoalState::Blocked {
                    AMBER
                } else {
                    MUTED
                },
            )
        } else {
            (self.draft_outcome()?, "Draft goal", MUTED)
        };
        Some(
            item("open-goal", "Open goal", false)
                .test_support()
                .px_1()
                .child(icon(IconName::ListChecks, 14., MUTED))
                .child(text(summary, UI, BODY).min_w_0().flex_1().truncate())
                .child(text(label, META, color))
                .child(icon(IconName::ChevronRight, 12., MUTED))
                .on_click(cx.listener(|this, _, window, cx| this.open_goal(window, cx)))
                .into_any_element(),
        )
    }

    fn send_goal(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let key = self.goal().map(|g| g.id.clone());
        if let Some(editor) = &mut self.goal_editor {
            editor.error = None;
            editor.confirm_cancel = false;
        }
        self.command(Action::Goal(key, edit), cx);
    }

    fn save_goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.uploading() {
            return;
        }
        let Some(editor) = self.goal_editor.as_mut() else {
            return;
        };
        let outline = editor.field.read(cx).value();
        if outline.len() > crate::harness::MAX_MESSAGE_BYTES {
            editor.error = Some("This goal exceeds 1 MB. Shorten it before saving.".into());
            cx.notify();
            return;
        }
        if outline.trim().is_empty() {
            editor.error = Some("Enter a goal before saving.".into());
            cx.notify();
            return;
        }
        let edit = Edit::Create {
            outline: outline.to_string(),
            max_turns: editor.turns,
            token_budget: editor.budget,
            native: editor.native,
        };
        self.focus.focus(window, cx);
        self.send_goal(edit, cx);
    }

    pub(super) fn goal_view(&self, cx: &Context<Self>) -> Div {
        let editor = self.goal_editor.as_ref().unwrap();
        if editor.earlier.visible() {
            return self.earlier_goals(editor, cx);
        }
        let goal = self
            .goal()
            .filter(|g| editor.creating_for.as_ref() != Some(&g.id));
        let mut content = measure().gap_3().py_5().child(
            row()
                .child(heading(if goal.is_some() { "Goal" } else { "New goal" }))
                .child(div().flex_1())
                .when(editor.earlier.available(), |r| {
                    r.child(
                        action("earlier-goals", "Earlier goals")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(editor) = &mut this.goal_editor {
                                    editor.earlier.show();
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    tool("close-goal", IconName::X, "Back to conversation  Esc")
                        .on_click(cx.listener(|this, _, window, cx| this.close_goal(window, cx))),
                ),
        );
        if let Some(g) = goal {
            content = content.child(self.goal_details(g, editor, cx));
        } else {
            let field = self.goal_field(editor, "Describe the goal and its milestones", Some(cx));
            let run = if editor.turns == 0 {
                "No turn limit".into()
            } else {
                agent::count_label(editor.turns as usize, "turn")
            };
            let mut limits = row()
                .flex_wrap()
                .gap_2()
                .child(caption("Per run"))
                .child(
                    action("goal-turns", run)
                        .tooltip("Cycle through turn limits for each run")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(editor) = this.goal_editor.as_mut() {
                                editor.turns = match editor.turns {
                                    0 => 1,
                                    1 => 3,
                                    3 => 5,
                                    5 => 8,
                                    _ => 0,
                                };
                                this.save_goal_draft(cx);
                                cx.notify();
                            }
                        })),
                )
                .child(caption("Goal budget"))
                .child(
                    action("goal-budget", token_limit(editor.budget))
                        .tooltip("Cycle through token limits for the whole goal")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(editor) = this.goal_editor.as_mut() {
                                editor.budget = match editor.budget {
                                    0 => 10_000,
                                    10_000 => 25_000,
                                    25_000 => 50_000,
                                    50_000 => 100_000,
                                    100_000 => 250_000,
                                    250_000 => 500_000,
                                    _ => 0,
                                };
                                this.save_goal_draft(cx);
                                cx.notify();
                            }
                        })),
                );
            let codex = self
                .agents
                .panels
                .get(&self.index)
                .and_then(|p| p.provider)
                .unwrap_or_else(|| self.agents.provider(self.index))
                == Provider::Codex;
            if codex {
                limits = limits.child(
                    action(
                        "goal-mode",
                        if editor.native {
                            "Codex goal"
                        } else {
                            "Mark checklist"
                        },
                    )
                    .tooltip("Switch between a native Codex goal and a local checklist")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(e) = this.goal_editor.as_mut() {
                            e.native = !e.native;
                            this.save_goal_draft(cx);
                            cx.notify();
                        }
                    })),
                );
            }
            let draft = editor.field.read(cx).value();
            let grant = crate::harness::delegation::instruction(&draft).grant;
            let opus = codex && grant.reviews();
            content = content.child(text("Put the outcome on the first line. Add one verifiable milestone per line below it.", UI, BODY))
                .child(field.id("goal-drop").drag_over::<ExternalPaths>(|el, _, _, _| el.border_color(rgb(INK))).on_drop(cx.listener(Self::drop_files)))
                .children(self.attachment_note(&draft,cx))
                .child(limits)
                .when(opus, |el| el.child(composer::opus_access(grant.views())))
                .child(caption(if editor.turns == 0 && editor.budget == 0 {
                    "After you start it, Mark keeps working until the goal is complete, blocked or paused."
                } else {
                    "Saving starts no work. When you run the goal, Mark pauses at the selected limits."
                }))
                .child(row().justify_between()
                    .child(action("attach-goal", "Attach files").icon(Icon::new(IconName::Paperclip)).ghost().tooltip(uploads::HINT).disabled(self.uploading()).on_click(cx.listener(|this,_,window,cx| this.pick_files(window,cx))))
                    .child(action("save-goal", "Save goal").primary().disabled(self.uploading())
                    .on_click(cx.listener(|this, _, window, cx| this.save_goal(window, cx)))));
        }
        if let Some(error) = &editor.error {
            content = content.child(text(error.clone(), UI, WARN));
        }
        if let Some(p) = self.agents.panels.get(&self.index)
            && !p.status.is_empty()
            && !agent::active(p.phase)
            && !matches!(p.status.as_str(), "Goal checkpoint saved")
            && goal.is_none_or(|g| g.blocker.as_ref() != Some(&p.status))
        {
            content = content.child(text(p.status.clone(), UI, BODY));
        }
        column().size_full().child(
            div()
                .id("goal-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(content),
        )
    }

    fn goal_field(
        &self,
        editor: &Editor,
        name: &'static str,
        uploads: Option<&Context<Self>>,
    ) -> Div {
        column()
            .w_full()
            .p_2()
            .rounded(px(RADIUS_L))
            .bg(rgb(RAISED))
            .border_1()
            .border_color(rgb(EDGE))
            .gap_2()
            .children(
                uploads.and_then(|cx| self.upload_previews(&editor.field.read(cx).value(), cx)),
            )
            .child(
                Textarea::new(&editor.field)
                    .when_some(uploads, |input, cx| input.on_paste(Self::upload_paste(cx)))
                    .appearance(false)
                    .bordered(false)
                    .accessibility_id("goal-input")
                    .aria_label(name)
                    .text_size(px(READ))
                    .line_height(px(22.)),
            )
    }

    fn goal_details(&self, g: &Goal, editor: &Editor, cx: &Context<Self>) -> Div {
        let panel = &self.agents.panels[&self.index];
        let active = agent::active(panel.phase);
        let mode = if g.native {
            "Codex goal"
        } else {
            "Mark checklist"
        };
        let turns = if panel.unknown_owner.is_some() {
            1
        } else {
            g.max_turns
        };
        let state = if panel.goal_running {
            "Running"
        } else {
            g.state.label()
        };
        let mut facts = vec![mode.to_string(), state.into()];
        if g.turns > 0 {
            facts.push(agent::count_label(g.turns as usize, "turn"));
        }
        if g.token_budget == 0 {
            facts.push(
                if turns == 0 {
                    "No turn or token limit"
                } else {
                    "No token limit"
                }
                .into(),
            );
            if g.spent() > 0 {
                facts.push(format!("{} tokens used", insights::number(Some(g.spent()))));
            }
        } else if g.spent() > 0 {
            facts.push(format!(
                "{} / {}",
                insights::number(Some(g.spent())),
                token_limit(g.token_budget)
            ));
        } else {
            facts.push(format!("Budget of {}", token_limit(g.token_budget)));
        }
        if let Some(secs) = g.seconds.filter(|n| *n > 0) {
            facts.push(insights::duration(Some(secs.saturating_mul(1000))));
        }
        let mut content = column()
            .w_full()
            .gap_2()
            .child(title(uploads::display(&g.outcome)).line_height(px(23.)))
            .children(self.upload_previews(&g.outcome, cx))
            .child(caption(facts.join("  ·  ")))
            .when(g.team.enabled(), |content| {
                content.child(caption(g.team.summary()))
            })
            .when(g.team.reviews() && !g.state.finished(), |el| {
                el.child(composer::opus_access(g.team.views()))
            })
            .when(g.extra_tokens > 0, |content| {
                content.child(caption(format!(
                    "Includes {} measured tokens outside the Codex goal counter.",
                    insights::number(Some(g.extra_tokens))
                )))
            })
            .child(text(g.checkpoint.clone(), UI, BODY).line_height(px(20.)))
            .when(panel.replaces_goal, |r| {
                r.child(text("Running this goal replaces the completed goal in Codex. Mark keeps the earlier goal and its evidence.", UI, AMBER).line_height(px(20.)))
            })
            .when_some(g.blocker.clone(), |r, blocker| {
                r.child(text(blocker, UI, AMBER))
            })
            .child(separator().my_2());
        for (i, step) in g.milestones.iter().enumerate() {
            let mut row = row()
                .gap_2()
                .w_full()
                .child(
                    tool(
                        ("goal-check", i),
                        if step.checked {
                            IconName::CircleCheck
                        } else {
                            IconName::Square
                        },
                        if step.checked {
                            "Reopen milestone"
                        } else {
                            "Mark verified"
                        },
                    )
                    .disabled(active || g.state.finished())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_goal(Edit::Toggle(i), cx);
                    })),
                )
                .child(
                    text(
                        uploads::display(&step.title),
                        UI,
                        if step.checked { MUTED } else { INK },
                    )
                    .line_height(px(20.))
                    .flex_1()
                    .min_w_0(),
                );
            if !step.checked && step.reported {
                row = row.child(caption("Needs review"));
            } else if !step.checked && !g.native && g.next_step() == Some(i) && !g.state.finished()
            {
                row = row.child(caption(if panel.goal_running {
                    "Current"
                } else {
                    "Next"
                }));
            }
            content = content
                .child(row)
                .children(self.upload_previews(&step.title, cx));
        }
        let mut controls = row().gap_1().flex_wrap().pt_2();
        if g.state.finished() {
            controls = controls.child(action("new-goal", "New goal").disabled(active).on_click(
                cx.listener(|this, _, window, cx| {
                    let key = this.goal().map(|g| g.id.clone());
                    if let Some(editor) = this.goal_editor.as_mut() {
                        editor.creating_for = key;
                        editor.turns = 0;
                        editor.budget = 0;
                        editor.field.update(cx, |field, cx| field.focus(window, cx));
                        cx.notify();
                    }
                }),
            ));
        } else {
            if editor.confirm_cancel {
                controls =
                    controls
                        .child(caption("Cancel this goal?"))
                        .child(action("keep-goal", "Keep").ghost().on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(e) = &mut this.goal_editor {
                                    e.confirm_cancel = false;
                                    cx.notify();
                                }
                            },
                        )))
                        .child(action("cancel-goal-now", "Cancel goal").on_click(
                            cx.listener(|this, _, _, cx| this.send_goal(Edit::Cancel, cx)),
                        ));
            } else {
                if panel.goal_running {
                    controls =
                        controls.child(action("pause-goal", "Pause goal").primary().on_click(
                            cx.listener(|this, _, _, cx| this.send_goal(Edit::Pause, cx)),
                        ));
                } else if !panel.can_resume && !panel.can_start_goal && !active {
                    controls = controls.child(caption("Start a conversation to run the goal."));
                } else if !active {
                    let allowed = !panel.uncertain
                        && panel.pending.is_none()
                        && (g.native || g.next_step().is_some());
                    let label = if panel.replaces_goal {
                        "Replace and run"
                    } else if g.session.is_some() {
                        "Resume goal"
                    } else {
                        "Run goal"
                    };
                    let scope = match turns {
                        0 if g.token_budget == 0 => "continuous".to_string(),
                        0 => "no turn limit".to_string(),
                        1 => "1 turn".to_string(),
                        n => format!("up to {n} turns"),
                    };
                    let exhausted = g.budget_exhausted();
                    let unverified = panel.unknown_owner.is_some();
                    let can_unlimit = if unverified {
                        exhausted
                    } else {
                        g.max_turns > 0 || g.token_budget > 0
                    };
                    if !exhausted || !can_unlimit {
                        controls = controls.child(
                            action("run-goal", format!("{label} · {scope}"))
                                .primary()
                                .tooltip(
                                    "Authorize this run on your subscription while Mark is open",
                                )
                                .disabled(!allowed || exhausted)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.send_goal(Edit::Run, cx)),
                                ),
                        );
                    }
                    if can_unlimit {
                        let label = if unverified {
                            "Remove budget and run 1 turn"
                        } else if panel.replaces_goal {
                            "Replace and run without limits"
                        } else {
                            "Continue without limits"
                        };
                        let id = g.id.clone();
                        controls = controls.child(
                            action("unlimit-goal", label)
                                .when(exhausted, |button| button.primary())
                                .tooltip(if unverified { "Confirm the session owner before running one turn without a token budget" } else { "Remove this goal’s turn and token limits and start work on your subscription" })
                                .disabled(!allowed)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.goal().is_some_and(|g| g.id == id) {
                                        this.send_goal(Edit::Unlimit, cx);
                                    }
                                })),
                        );
                    }
                }
                controls = controls
                    .child(
                        action("finish-goal", "Mark complete")
                            .ghost()
                            .disabled(active)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.send_goal(Edit::Complete, cx)),
                            ),
                    )
                    .child(
                        action("cancel-goal", "Cancel…")
                            .ghost()
                            .disabled(active && !panel.goal_running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(e) = &mut this.goal_editor {
                                    e.confirm_cancel = true;
                                    cx.notify();
                                }
                            })),
                    );
            }
            if g.native
                && !g.reconcile
                && !active
                && (g.state == GoalState::Blocked
                    || panel.provider.is_some_and(|p| p != Provider::Codex))
            {
                controls = controls.child(
                    action("use-checklist", "Use Mark checklist")
                        .ghost()
                        .on_click(
                            cx.listener(|this, _, _, cx| this.send_goal(Edit::Checklist, cx)),
                        ),
                );
            }
        }
        content = content
            .child(controls)
            .child(separator().my_2())
            .child(title("Evidence and checkpoints"));
        if !g.state.finished() {
            content = content
                .child(self.goal_field(
                    editor,
                    "Record a check or explain how a blocker was resolved",
                    None,
                ))
                .child(row().justify_end().child(
                    action("goal-evidence", "Save checkpoint").on_click(cx.listener(
                        |this, _, window, cx| {
                            let Some(editor) = this.goal_editor.as_mut() else {
                                return;
                            };
                            let value = editor.field.read(cx).value().trim().to_owned();
                            if value.is_empty() || value.len() > 1000 {
                                editor.error =
                                    Some("Enter a short checkpoint of up to 1,000 bytes.".into());
                                cx.notify();
                                return;
                            }
                            this.focus.focus(window, cx);
                            this.send_goal(Edit::Evidence(value), cx);
                        },
                    )),
                ));
        }
        for item in g.evidence.iter().rev() {
            content = content.child(text(item.clone(), UI, BODY).line_height(px(20.)).py_1());
        }
        content
    }
}
