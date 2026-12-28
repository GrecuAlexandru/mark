//! Everything docked below a conversation: a pending decision, the draft, and
//! the one field used for first messages, follow-ups and review briefs.
use super::agent::{Confirm, Followup, active, editable};
use super::*;
use gpui::component::menu::DropdownMenu;

mod team;

/// Visible before sending a team message or starting a saved goal. The
/// visual workflow keeps Opus's proposal separate for comparison.
pub(super) fn opus_access(views: bool) -> impl IntoElement + use<> {
    let scope = if views {
        "Astra designs first. Opus can propose a second version for you to compare."
    } else {
        "Opus can read and edit project files and run commands."
    };
    caption(scope)
        .line_height(px(18.))
        .id("opus-access")
        .test_support()
        .role(Role::Status)
        .aria_label(scope)
}

/// Share the space left by the action rows between the scrollable parts of
/// the dock. Keeping the editor's own row limit in sync preserves caret
/// scrolling when a permission arrives in the middle of a long draft.
#[derive(Clone, Copy)]
struct DockLimits {
    rows: usize,
    question: Pixels,
    queued: Pixels,
}

impl DockLimits {
    const FULL: Self = Self {
        rows: 10,
        question: px(180.),
        queued: px(120.),
    };

    fn fit(height: f32, approval: bool, expanded_queue: bool) -> Self {
        let total =
            220. + if approval { 180. } else { 0. } + if expanded_queue { 120. } else { 0. };
        let fraction = (height / total).clamp(0., 1.);
        Self {
            rows: ((10. * fraction).floor() as usize).max(1),
            question: px((9. * fraction).floor().max(2.) * 20.),
            queued: px((6. * fraction).floor().max(2.) * 20.),
        }
    }
}

const STARTERS: [(&str, IconName, &str); 3] = [
    (
        "Explore project",
        IconName::Search,
        "Give me a short tour of this project. Point to its entry points, conventions and test commands. Keep the files unchanged.",
    ),
    (
        "Plan a change",
        IconName::ListChecks,
        "Help me plan the following change before editing any files. Identify the affected code, tradeoffs and the smallest useful test.\n\n",
    ),
    (
        "Review code",
        IconName::FileCode,
        "Review the following code for correctness, edge cases and missing tests. Include file references and explain the impact of each issue. Leave the files unchanged.\n\n",
    ),
];

/// The primary control of the composer. Round when its icon says it all.
fn send(id: &'static str, glyph: IconName, name: &'static str, hint: &'static str) -> Button {
    Button::new(id)
        .primary()
        .icon(Icon::new(glyph).size(px(16.)))
        .size(px(ROW))
        .p_0()
        .rounded(px(ROW / 2.))
        .cursor_pointer()
        .tooltip(hint)
        .accessibility_label(name)
}

impl Desk {
    /// An unsent conversation: the field, and nothing to read first.
    pub(super) fn fresh_view(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let welcome = self
            .project
            .profile
            .as_ref()
            .map(|p| p.ui.welcome.trim().to_owned())
            .filter(|s| !s.is_empty());
        let status = self
            .agents
            .panels
            .get(&self.index)
            .filter(|p| !p.status.is_empty())
            .map(|p| {
                text(p.status.clone(), UI, agent::status(p).1)
                    .id("agent-status")
                    .role(Role::Status)
                    .aria_label(p.status.clone())
                    .test_support()
            });
        column()
            .size_full()
            .justify_center()
            // Optically centered: the title bar already weighs on the top.
            .pb(px(2. * chrome::HEIGHT))
            .child(
                measure()
                    .gap_3()
                    .children(self.welcome_accounts(cx))
                    .when_some(welcome.filter(|_| !self.unconnected(cx)), |el, s| {
                        el.child(heading(s).pb_1())
                    })
                    .children(status)
                    .children(self.designs_link(cx))
                    .children(self.goal_link(cx))
                    .children(self.problem(cx))
                    .child(self.composer(DockLimits::FULL, window, cx)),
            )
    }

    pub(super) fn dock(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let designs = self.designs_link(cx);
        let goal = self.goal_link(cx);
        let problem = self.problem(cx);
        let draft = self.draft_bar(cx);
        let panel = self.agents.panels.get(&self.index);
        let approval = panel.is_some_and(|p| p.approval.is_some());
        let queued = panel.is_some_and(|p| p.pending.is_some());
        let expanded = queued && self.agents.thread.pending_open;
        let height = f32::from(chrome::content_size(window).height) - chrome::HEIGHT;
        let details = if designs.is_some() || goal.is_some() || problem.is_some() || draft.is_some()
        {
            let mut max = 0_f32;
            if designs.is_some() {
                max += ROW + 8.;
            }
            if goal.is_some() {
                max += ROW + 8.;
            }
            if problem.is_some() {
                max += 88.;
            }
            if draft.is_some() {
                max += if self.agents.thread.draft_open {
                    326.
                } else {
                    46.
                };
            }
            Some(max.min(height * if approval || queued { 0.15 } else { 0.4 }))
        } else {
            None
        };
        // Reserve the toolbar, field padding, dock margins and a few lines
        // of transcript. Only bodies scroll, never the decision or Stop.
        let mut available = height - 156. - details.unwrap_or_default();
        if approval {
            available -= 96.;
        }
        if queued {
            available -= if expanded { 18. } else { 42. };
        }
        if self.viewing_child() {
            available -= 36.;
        }
        if panel.is_some_and(|p| p.uncertain) || !self.project.is_available(self.index) {
            available -= 56.;
        }
        let limits = DockLimits::fit(available, approval, expanded);
        measure()
            .flex_shrink_0()
            .gap_2()
            .pt_1()
            .pb_4()
            .children(self.approval(limits, cx))
            .when_some(details, |dock, max| {
                dock.child(
                    column()
                        .id("conversation-details")
                        .gap_2()
                        .max_h(px(max))
                        .overflow_y_scroll()
                        .children(designs)
                        .children(goal)
                        .children(problem)
                        .children(draft),
                )
            })
            .child(if self.view_only() {
                self.retired(cx).into_any_element()
            } else {
                self.composer(limits, window, cx)
            })
    }

    /// Whether this conversation belongs to the retired private-copy workflow.
    pub(super) fn view_only(&self) -> bool {
        self.agents
            .panels
            .get(&self.index)
            .is_some_and(|p| p.legacy && !active(p.phase))
    }
    /// There is nothing to type here, so there is no field that refuses it.
    fn retired(&self, cx: &Context<Self>) -> Div {
        row()
            .h(px(40.))
            .flex_shrink_0()
            .child(
                caption("View only. This conversation worked in a private copy.")
                    .id("view-only")
                    .test_support()
                    .aria_label("View only")
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .when(self.is_chat(), |r| {
                r.child(
                    action("replace-chat", "New chat")
                        .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx))),
                )
            })
    }

    /// Something this window could not do. It stays until dismissed.
    fn problem(&self, cx: &Context<Self>) -> Option<Div> {
        let error = self
            .agents
            .error
            .as_ref()
            .or(self.save_error.as_ref())?
            .clone();
        Some(
            row()
                .items_start()
                .flex_shrink_0()
                .child(icon(IconName::CircleAlert, 14., WARN).mt(px(3.)))
                .child(
                    text(error, UI, WARN)
                        .min_w_0()
                        .flex_1()
                        .line_height(px(20.)),
                )
                .child(
                    tool("dismiss-error", IconName::X, "Dismiss").on_click(cx.listener(
                        |this, _, _, cx| {
                            if this.agents.error.take().is_none() {
                                this.save_error = None;
                            }
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    /// A decision blocks the agent, so it sits where the next message would go.
    fn approval(&self, limits: DockLimits, cx: &Context<Self>) -> Option<AnyElement> {
        let index = self.index;
        let panel = self.agents.panels.get(&index)?;
        let (id, question) = panel.approval.clone()?;
        let pending = panel.tickets.len();
        let lines = question.lines().count();
        let scroll = px(20. * lines as f32) > limits.question;
        let owner = panel.tickets.first().and_then(|(actor, _)| {
            agent::conversation::children(panel)
                .into_iter()
                .find(|c| c.id == actor && !actor.is_empty())
        });
        let heading = owner.map_or_else(
            || "Permission request".into(),
            |c| format!("Permission request · {}", c.label()),
        );
        let answer = |allow: bool| {
            let id = id.clone();
            action(
                if allow { "approve" } else { "deny" },
                if allow { "Allow once" } else { "Deny" },
            )
            .when(allow, |b| b.primary())
            .on_click(cx.listener(move |this, _, _, cx| {
                // Answer only the exact request shown when this was drawn.
                if index == this.index
                    && this
                        .agents
                        .panels
                        .get(&index)
                        .and_then(|p| p.approval.as_ref())
                        .is_some_and(|(key, _)| key == &id)
                {
                    this.command(Action::Decide(id.clone(), allow), cx);
                }
            }))
        };
        let card = column()
            .id("approval")
            .role(Role::Alert)
            .aria_label(heading.clone())
            .test_support()
            .gap_2()
            .p_3()
            .bg(rgb(RAISED))
            .border_1()
            .border_color(rgb(0x5a4a2e))
            .rounded(px(RADIUS_L))
            .child(
                row()
                    .child(icon(IconName::ShieldCheck, 15., AMBER))
                    .child(title(heading).text_size(px(UI)).truncate().min_w_0())
                    .when(pending > 1, |r| {
                        r.child(caption(format!("{} more waiting", pending - 1)))
                    }),
            )
            .child(
                div().id("approval-question").test_support().child(
                    div()
                        .h_auto()
                        .max_h(limits.question)
                        .pr_2()
                        .child(
                            text(question, UI, INK)
                                .id("approval-copy")
                                .test_support()
                                .line_height(px(20.)),
                        )
                        .overflow_y_scrollbar(),
                ),
            )
            .child(
                row()
                    .justify_end()
                    .when(scroll, |r| {
                        r.child(
                            caption(format!("Scroll to review all {lines} lines"))
                                .id("permission-more")
                                .test_support()
                                .truncate()
                                .min_w_0()
                                .flex_1(),
                        )
                    })
                    .child(answer(false))
                    .child(answer(true)),
            );
        // A provider can withdraw the visible ticket between press and
        // release. Give each ticket its own GPUI click and scroll state.
        Some(
            div()
                .id(format!("ticket-{index}-{id}"))
                .child(card)
                .into_any_element(),
        )
    }

    fn viewing_child(&self) -> bool {
        self.agents
            .thread
            .agent
            .as_ref()
            .is_some_and(|id| !id.is_empty())
    }

    fn stop_label(&self, p: &Panel) -> &'static str {
        if p.phase == Phase::Checking {
            "Stop checks"
        } else if self.viewing_child() {
            "Stop entire turn"
        } else if p.goal_running {
            "Stop goal"
        } else {
            "Stop agent"
        }
    }

    pub(super) fn stop_button(&self, p: &Panel, cx: &Context<Self>) -> Button {
        let name = self.stop_label(p);
        if p.goal_running {
            return action("stop-agent", "Stop")
                .icon(Icon::new(IconName::Square).size(px(12.)))
                .accessibility_label(name)
                .tooltip("Stop the goal and its agents now. Queued instructions stay unsent.")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.command(Action::Stop, cx);
                }));
        }
        Button::new("stop-agent")
            .primary()
            .child(div().size(px(10.)).rounded(px(2.)).bg(rgb(BASE)))
            .size(px(ROW))
            .p_0()
            .rounded(px(ROW / 2.))
            .cursor_pointer()
            .tooltip(name)
            .accessibility_label(name)
            .on_click(cx.listener(|this, _, _, cx| {
                this.command(Action::Stop, cx);
            }))
    }

    /// Rarely needed ways to start, kept behind one button.
    fn compose_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let desk = cx.weak_entity();
        tool("compose-menu", IconName::Plus, "More options")
            .size(px(ROW))
            .rounded(px(ROW / 2.))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| {
                let Some(view) = desk.upgrade() else {
                    return menu;
                };
                view.read(cx)
                    .compose_actions(menu.min_w(px(212.)), &desk, cx)
            })
    }

    fn compose_actions(
        &self,
        mut menu: gpui::component::menu::PopupMenu,
        desk: &WeakEntity<Self>,
        cx: &App,
    ) -> gpui::component::menu::PopupMenu {
        use chrome::menu_item;
        let fresh = !self.has_task();
        let decision = self
            .agents
            .panels
            .get(&self.index)
            .is_some_and(|p| p.approval.is_some());
        let host = desk.clone();
        let index = self.index;
        const ATTACH: &str = "Attach files and images…";
        menu = menu.item(
            gpui::component::menu::PopupMenuItem::element(|_, _| {
                div()
                    .id("attach-files")
                    .test_support()
                    .flex_1()
                    .child(ATTACH)
                    .tooltip(|window, cx| {
                        Tooltip::new(uploads::HINT)
                            .max_w(px(280.))
                            .build(window, cx)
                    })
            })
            .accessibility_label(ATTACH)
            .icon(IconName::Paperclip)
            .disabled(!self.loaded || self.uploading())
            .on_click(move |_, window, cx| {
                let _ = host.update(cx, |this, cx| {
                    if this.index == index && this.goal_editor.is_none() {
                        this.pick_files(window, cx);
                    }
                });
            }),
        );
        menu = menu.item(
            menu_item("Goal…", desk, |this, window, cx| {
                this.open_goal(window, cx)
            })
            .icon(IconName::ListChecks)
            .disabled(!self.loaded || decision),
        );
        menu = menu.item(
            menu_item("Local changes…", desk, |this, window, cx| {
                this.open_git(window, cx)
            })
            .icon(IconName::GitFork)
            .disabled(!self.loaded || decision),
        );
        menu = menu.item(
            menu_item("Extensions…", desk, |this, window, cx| {
                this.open_extensions(window, cx)
            })
            .icon(IconName::ListChecks)
            .disabled(!self.may_choose_model() || !self.loaded || decision),
        );
        if self.is_chat() {
            let field = if fresh {
                &self.brief
            } else {
                &self.agents.reply
            };
            let empty = field.read(cx).value().is_empty();
            for (label, glyph, body) in STARTERS {
                menu = menu.item(
                    menu_item(label, desk, move |this, window, cx| {
                        this.insert(body, window, cx)
                    })
                    .icon(glyph)
                    .disabled(!empty || !self.loaded),
                );
            }
            return self.team_actions(menu, desk, cx);
        }
        if fresh {
            return menu
                .item(
                    menu_item("Save baseline", desk, |this, _, cx| {
                        this.command(Action::Manual, cx);
                    })
                    .icon(IconName::FolderPlus)
                    .disabled(self.busy()),
                )
                .item(
                    menu_item("Check agent setup", desk, |this, _, cx| {
                        let provider = this.agents.provider(this.index);
                        this.command(Action::Discover(provider), cx);
                    })
                    .icon(IconName::Activity),
                );
        }
        let brief = self.agents.edit_brief;
        menu.item(
            menu_item(
                if brief {
                    "Write to the agent"
                } else {
                    "Edit review brief"
                },
                desk,
                |this, window, cx| this.switch_composer(window, cx),
            )
            .icon(if brief {
                IconName::MessageSquare
            } else {
                IconName::NotebookPen
            }),
        )
    }

    fn insert(&mut self, body: &str, window: &mut Window, cx: &mut Context<Self>) {
        let field = if self.has_task() {
            &self.agents.reply
        } else {
            &self.brief
        };
        if self.loaded
            && !self.submitting.contains(&self.index)
            && field.read(cx).value().is_empty()
        {
            field.update(cx, |field, cx| field.insert(body.to_owned(), window, cx));
        }
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Put an earlier message back in the field. Nothing is sent.
    pub(super) fn reuse(&mut self, body: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded {
            return;
        }
        self.agents.edit_brief = false;
        let current = self.agents.reply.read(cx).value().to_string();
        let next = if current.trim().is_empty() {
            body.to_owned()
        } else {
            format!("{}\n\n{body}", current.trim_end())
        };
        self.agents.reply.update(cx, |field, cx| {
            field.set_value(uploads::content(next.clone()), window, cx)
        });
        // Programmatic updates do not emit a change event.
        self.save_reply(self.index, next);
        self.focus_composer(window, cx);
        cx.notify();
    }

    pub(super) fn switch_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents.edit_brief = !self.agents.edit_brief;
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn queued(&self, message: &str, limits: DockLimits, cx: &Context<Self>) -> Div {
        let open = self.agents.thread.pending_open;
        let panel = self.agents.panels.get(&self.index);
        let scheduled = panel.is_some_and(|p| p.scheduled);
        let timing = if !scheduled {
            "Unsent"
        } else if panel.is_some_and(|p| p.goal_running) {
            "After goal"
        } else {
            "Next"
        };
        let draft = (!scheduled).then(|| message.to_owned());
        // Appending adds a paragraph to the same follow-up. Include more
        // than the first line so the new instruction is visible immediately.
        let summary = crate::uploads::chat_title(message);
        column()
            .px_3()
            .pt_2()
            .gap_1()
            .child(
                row()
                    .child(icon(IconName::Clock, 14., MUTED))
                    .child(caption(timing).flex_shrink_0())
                    .child(
                        div()
                            .id("queued-message")
                            .role(Role::Button)
                            .aria_label("Queued message")
                            .aria_description(summary.clone())
                            .aria_expanded(open)
                            .test_support()
                            .cursor_pointer()
                            .min_w_0()
                            .flex_1()
                            .child(if open {
                                div()
                                    .id("queued-text")
                                    .test_support()
                                    .max_h(limits.queued)
                                    .overflow_y_scroll()
                                    .children(self.upload_previews(message, cx))
                                    .child(
                                        text(uploads::display(message), UI, BODY)
                                            .h_auto()
                                            .pr_2()
                                            .line_height(px(20.)),
                                    )
                                    .into_any_element()
                            } else {
                                text(summary, UI, BODY).truncate().into_any_element()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agents.thread.pending_open = !this.agents.thread.pending_open;
                                cx.notify();
                            })),
                    )
                    .when_some(draft, |r, draft| {
                        r.child(
                            action("edit-pending", "Edit")
                                .ghost()
                                .disabled(!self.loaded)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.loaded
                                        && this.agents.panels.get(&this.index).is_some_and(|p| {
                                            p.pending.as_ref() == Some(&draft) && !p.scheduled
                                        })
                                    {
                                        this.reuse(&draft, window, cx);
                                        this.command(Action::Dequeue, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        tool("dequeue", IconName::X, "Remove from the queue").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.command(Action::Dequeue, cx);
                                this.agents.thread.pending_open = false;
                            }),
                        ),
                    ),
            )
            .child(separator())
    }

    /// Where the work happens. This states a fact and offers no choice,
    /// because there is only one execution mode.
    fn environment(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let folder = self
            .project
            .profile
            .as_ref()
            .map(|p| p.root.display().to_string())
            .unwrap_or_default();
        let interactive = self
            .project
            .profile
            .as_ref()
            .is_some_and(|p| p.agents.ask_for_permissions);
        let policy = if interactive {
            "Tool approvals enabled."
        } else {
            "Full permissions. Commands and edits run without asking."
        };
        let hint = format!(
            "{policy} Agents edit {folder} directly on its current branch. Show local changes (Ctrl+Shift+G)."
        );
        row()
            .id("environment")
            .gap(px(6.))
            .h(px(ROW))
            .px(px(6.))
            .child(icon(IconName::Folder, 14., MUTED))
            .child(caption("Local"))
            .test_support()
            .aria_label(format!("Local checkout. {policy}"))
            .role(Role::Button)
            .cursor_pointer()
            .rounded(px(RADIUS))
            .hover(|el| el.bg(rgb(RAISED)))
            .on_click(cx.listener(|this, _, window, cx| this.open_git(window, cx)))
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).max_w(px(280.)).build(window, cx))
    }

    fn composer(
        &mut self,
        mut limits: DockLimits,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let brief = !self.has_task() || self.agents.edit_brief;
        let field = if brief {
            &self.brief
        } else {
            &self.agents.reply
        };
        let draft = field.read(cx).value();
        let agents = self.project.profile.is_some();
        let grant = crate::harness::delegation::instruction(&draft).grant;
        let opus = agents && self.agents.provider(self.index) == Provider::Codex && grant.reviews();
        let panel = self.agents.panels.get(&self.index);
        let target = panel
            .filter(|_| self.has_task())
            .and_then(|p| self.followup_target(p));
        let goal_hint = panel
            .filter(|p| p.goal_running && !brief && !self.viewing_child())
            .map(|p| match target {
                Some(Followup::Steer) if p.can_queue => {
                    "Enter steers now. Queue sends after the goal finishes."
                }
                Some(Followup::Steer) => "Enter steers the current goal now.",
                Some(Followup::Queue) => "Press Enter to send after the goal finishes.",
                _ if p.approval.is_some() => "Waiting for your decision.",
                _ if p.status == "Stopping" => "Stopping the goal…",
                _ => "Waiting for the goal to accept instructions.",
            });
        if goal_hint.is_some() {
            limits.rows = limits.rows.saturating_sub(1).max(1);
        }
        let attachments = self.attachment_note(&draft, cx);
        let previews = self.upload_previews(&draft, cx);
        if previews.is_some() {
            // A 58 px strip and 8 px top inset take three lines in the dock.
            limits.rows = limits.rows.saturating_sub(3).max(1);
        }
        if attachments.is_some() {
            limits.rows = limits.rows.saturating_sub(1).max(1);
        }
        if opus {
            // Reserve one line in the dock for the checkout scope.
            limits.rows = limits.rows.saturating_sub(1).max(1);
        }
        if self.composer_rows != limits.rows {
            let shrinking = self.composer_rows > limits.rows;
            self.composer_rows = limits.rows;
            for field in [&self.brief, &self.agents.reply] {
                field.update(cx, |field, cx| {
                    field.set_auto_grow(1, limits.rows, cx);
                    // Auto-grow alone doesn't scroll an existing caret back
                    // into view when the viewport gets shorter.
                    if shrinking
                        && field.focus_handle(cx).is_focused(window)
                        && let Some((caret, line)) = field.cursor_layout()
                        && let Some(bounds) = field.text_bounds()
                    {
                        let offset = field.scroll_offset();
                        let bottom = caret.bottom() + offset.y;
                        let next = bounds.top() + line * limits.rows as f32;
                        if bottom <= bounds.bottom() && bottom > next {
                            field
                                .set_scroll_offset(point(offset.x, offset.y - (bottom - next)), cx);
                        }
                    }
                });
            }
        }
        let focused = field.read(cx).focus_handle(cx).is_focused(window);
        let empty = draft.trim().is_empty();
        let input = Textarea::new(field)
            .on_paste(Self::upload_paste(cx))
            .appearance(false)
            .bordered(false)
            .text_size(px(READ))
            .line_height(px(22.))
            .disabled(!self.loaded || (brief && self.submitting.contains(&self.index)))
            .accessibility_id(if brief { "brief" } else { "reply" })
            .aria_label(match (brief, self.is_chat()) {
                (true, false) => "Review brief",
                (true, true) => "Message",
                _ => "Agent instructions",
            });
        let mut bar = row().gap_1().px_2().pb_2().h(px(ROW + 8.)).flex_shrink_0();
        if agents {
            bar = bar.child(self.compose_menu(cx)).child(self.environment(cx));
        }
        bar = bar.child(div().flex_1());
        // A finished session can go on without a message. The offer stays
        // quiet, and typing replaces it without moving the other controls.
        if !brief && empty && self.settled(target) && !panel.is_some_and(|p| p.uncertain) {
            bar = bar.child(
                self.resume_button()
                    .ghost()
                    .text_color(rgb(MUTED))
                    .on_click(cx.listener(|this, _, window, cx| this.submit_followup(window, cx))),
            );
        }
        if self.has_task() {
            bar = bar.child(self.meter_button(cx));
        }
        if agents && self.may_choose_model() {
            bar = bar.child(self.picker(cx));
        } else if let Some(choice) = panel.and_then(|p| p.choice.as_ref()) {
            bar = bar.child(
                caption(match models::effort_label(&choice.effort) {
                    Some(effort) => format!("{} {effort}", self.model_name(choice, cx)),
                    None => self.model_name(choice, cx),
                })
                .min_w_0()
                .truncate()
                .px_2(),
            );
        }
        bar = if brief {
            self.first_actions(bar, empty, cx)
        } else {
            self.next_actions(bar, target, empty, cx)
        };
        let queued = panel
            .and_then(|p| p.pending.as_ref())
            .map(|message| self.queued(message, limits, cx));
        let aside = self.viewing_child() && !brief;
        column()
            .id("composer")
            .test_support()
            .drag_over::<ExternalPaths>(|el, _, _, _| el.border_color(rgb(INK)))
            .on_drop(cx.listener(Self::drop_files))
            .w_full()
            .flex_shrink_0()
            .rounded(px(RADIUS_L))
            .border_1()
            .border_color(rgb(if focused { 0x4c4c4c } else { EDGE }))
            .bg(rgb(RAISED))
            .children(queued)
            .when_some(goal_hint, |el, hint| {
                el.child(
                    caption(hint)
                        .id("goal-input-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(hint)
                        .px_3()
                        .pt_1()
                        .line_height(px(18.)),
                )
            })
            .children(self.extension_link(cx))
            .when_some(previews, |el, strip| {
                el.child(div().px_3().pt_2().child(strip))
            })
            .when_some(attachments, |el, note| el.child(div().px_3().child(note)))
            .when(opus, |el| {
                el.child(div().px_3().pt_1().child(opus_access(grant.views())))
            })
            .when(aside, |el| {
                el.child(self.child_destination(panel, target, empty, cx))
            })
            .when(panel.is_some_and(|p| p.uncertain), |el| {
                el.child(
                    text(
                        "Delivery uncertain. Check local changes, then enter a new instruction.",
                        META,
                        AMBER,
                    )
                    .px_3()
                    .pt_2(),
                )
            })
            .child(
                div()
                    .px(px(6.))
                    .pt(px(6.))
                    .pb_1()
                    .text_size(px(READ))
                    .line_height(px(22.))
                    .child(input),
            )
            .child(bar)
            .into_any_element()
    }

    /// Sending something new, or preparing a component task.
    fn first_actions(&self, bar: Div, empty: bool, cx: &mut Context<Self>) -> Div {
        if self.has_task() {
            return bar
                .child(action("switch-brief", "Done").on_click(
                    cx.listener(|this, _, window, cx| this.switch_composer(window, cx)),
                ));
        }
        if self.project.profile.is_none() {
            return bar;
        }
        let blocked = empty
            || self.uploading()
            || !self.loaded
            || self.submitting.contains(&self.index)
            || (!self.is_chat() && self.busy());
        let id = if self.is_chat() {
            "send-chat"
        } else {
            "create-draft"
        };
        bar.child(
            send(
                id,
                IconName::ArrowUp,
                "Send",
                if self.is_chat() {
                    "Send  Enter\nNew line  Shift Enter"
                } else {
                    "Start editing the local checkout from this brief  Ctrl Enter"
                },
            )
            .ml_1()
            .disabled(blocked)
            .on_click(cx.listener(|this, _, window, cx| this.submit_first(window, cx))),
        )
    }

    /// Enter has one destination. Direct child input is a separate, explicit
    /// action whose address includes the original provider turn and attempt.
    fn child_destination(
        &self,
        panel: Option<&Panel>,
        target: Option<Followup>,
        empty: bool,
        cx: &Context<Self>,
    ) -> Div {
        let selection = self.agents.thread.agent.as_deref().unwrap_or_default();
        let child = panel.and_then(|p| p.participants.iter().find(|c| c.id == selection));
        let destination = match target {
            Some(Followup::Queue) if panel.is_some_and(|p| p.goal_running) => {
                "Enter queues for after the goal"
            }
            Some(Followup::Queue) => "Enter queues for the orchestrator",
            Some(Followup::Start(_)) => "Enter starts a new session",
            Some(_) => "Enter sends to the orchestrator",
            None if panel.is_some_and(|p| p.approval.is_some()) => "Waiting for your decision",
            None if panel.is_some_and(|p| p.goal_running) => "Waiting for goal input",
            None => "Orchestrator unavailable",
        };
        let mut bar = row()
            .gap_1()
            .px_3()
            .pt_2()
            .child(caption(destination).truncate().flex_1().min_w_0());
        if let Some(target) = child.and_then(|c| c.target.as_ref()).cloned() {
            if target.direct {
                let address = target.clone();
                bar = bar.child(
                    action("message-child", "Send to child")
                        .ghost()
                        .tooltip("Send only to the selected agent")
                        .disabled(empty || !self.loaded || self.uploading())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let text = this.agents.reply.read(cx).value().to_string();
                            if !text.trim().is_empty() && this.selected_target() == Some(&address) {
                                this.send_message(
                                    Action::Child(address.clone(), Some(text)),
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
            }
            bar = bar.child(
                action("stop-child", "Stop child")
                    .ghost()
                    .tooltip("Stop only the selected agent")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.selected_target() == Some(&target) {
                            this.command(Action::Child(target.clone(), None), cx);
                        }
                    })),
            );
        }
        bar
    }
    fn selected_target(&self) -> Option<&crate::flow::ChildTarget> {
        let id = self.agents.thread.agent.as_ref()?;
        self.agents
            .panels
            .get(&self.index)?
            .participants
            .iter()
            .find(|c| &c.id == id)?
            .target
            .as_ref()
    }

    /// The controls always describe what this session can do right now.
    fn next_actions(
        &self,
        mut bar: Div,
        target: Option<Followup>,
        empty: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = &self.agents.panels[&self.index];
        let provider = self.agents.provider(self.index);
        if self.is_chat()
            && (p.phase == Phase::Failed || p.unknown_owner.is_some())
            && p.pending.is_none()
            && target == Some(Followup::Resume)
            && let Some(current) = p.provider
        {
            bar = bar.child(
                action(
                    "recover-chat",
                    "New session",
                )
                .ghost()
                .tooltip("Send this message with the original objective in the same local checkout, without loading the saved session")
                .disabled(empty || !self.loaded || self.uploading())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let msg = this.agents.reply.read(cx).value().to_string();
                    if !msg.trim().is_empty()
                        && this.agents.panels.get(&this.index).is_some_and(|p| {
                            (p.phase == Phase::Failed || p.unknown_owner.is_some())
                                && p.provider == Some(current)
                                && p.pending.is_none()
                        })
                    {
                        this.send_message(Action::Continue(current, msg), window, cx);
                    }
                })),
            );
        }
        if !self.is_chat()
            && editable(p)
            && p.workspace.is_some()
            && p.pending.is_none()
            && !self.busy()
        {
            bar = bar.child(
                action(
                    "review-agent",
                    format!("Review with {}", agent::provider_name(provider)),
                )
                .ghost()
                .tooltip("Send these instructions to a new reviewer session in the local checkout")
                .on_click(cx.listener(move |this, _, window, cx| {
                    let mut msg = this.agents.reply.read(cx).value().to_string();
                    if msg.trim().is_empty() {
                        msg =
                            "Review the local edits against the brief. Improve it only if needed."
                                .into();
                    }
                    this.send_message(Action::Continue(provider, msg), window, cx);
                })),
            );
        }
        if p.can_queue && (p.goal_running || (target == Some(Followup::Steer) && !empty)) {
            let index = self.index;
            let timing = match (p.goal_running, p.pending.is_some()) {
                (true, true) => "Append to the follow-up sent after the goal finishes",
                (true, false) => "Send after the goal finishes",
                (false, true) => "Append to the follow-up sent after this turn",
                (false, false) => "Send after the current turn finishes",
            };
            bar = bar.child(
                action("queue", "Queue")
                    .when(target == Some(Followup::Queue), |b| b.primary())
                    .when(target != Some(Followup::Queue), |b| b.ghost())
                    .disabled(empty || self.uploading() || target.is_none())
                    .tooltip(timing)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let msg = this.agents.reply.read(cx).value().to_string();
                        if !msg.trim().is_empty()
                            && this.index == index
                            && this.loaded
                            && this.agents.confirm.is_none()
                            && this
                                .agents
                                .panels
                                .get(&this.index)
                                .is_some_and(|p| p.can_queue)
                        {
                            this.send_message(Action::Enqueue(msg), window, cx);
                        }
                    })),
            );
        }
        if p.goal_running {
            // Stop stays at the same edge even while typing or changing turns.
            if target == Some(Followup::Steer) {
                let turn = p.goal_turn.clone();
                let index = self.index;
                let steer = send(
                    "steer",
                    IconName::ArrowUp,
                    "Steer",
                    "Send now to the orchestrator  Enter",
                )
                .disabled(empty || self.uploading())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.index == index
                        && this.agents.panels.get(&index).is_some_and(|p| {
                            p.goal_turn == turn && this.followup_target(p) == Some(Followup::Steer)
                        })
                    {
                        this.submit_followup(window, cx);
                    }
                }));
                // A pointer press on the previous turn must not activate its successor.
                bar = bar.child(
                    div()
                        .id(format!(
                            "goal-steer-{index}-{}",
                            p.goal_turn.as_deref().unwrap_or_default()
                        ))
                        .child(steer),
                );
            }
            return bar.child(self.stop_button(p, cx).ml_1());
        }
        let running = matches!(p.phase, Phase::Running | Phase::Queued | Phase::Checking);
        let submit = cx.listener(|this, _: &ClickEvent, window: &mut Window, cx| {
            this.submit_followup(window, cx)
        });
        let primary = match target {
            Some(Followup::Steer) => Some(send(
                "steer",
                IconName::ArrowUp,
                "Steer",
                if self.viewing_child() {
                    "Send now to the orchestrator  Enter"
                } else {
                    "Send now to the running agent  Enter"
                },
            )),
            Some(Followup::Queue) => Some(send(
                "queue",
                IconName::ArrowUp,
                "Queue",
                if p.pending.is_some() {
                    "Append to the queued follow-up  Enter"
                } else {
                    "Send after the current turn finishes  Enter"
                },
            )),
            Some(Followup::Resume) if p.uncertain => Some(send(
                "resume-agent",
                IconName::ArrowUp,
                "Send",
                "Send a new instruction after checking the local files  Enter",
            )),
            Some(Followup::Resume)
                if p.phase == Phase::Paused || (empty && !self.settled(target)) =>
            {
                Some(self.resume_button().primary())
            }
            Some(Followup::Resume) => Some(send(
                if empty { "send-reply" } else { "resume-agent" },
                IconName::ArrowUp,
                "Send",
                "Send  Enter",
            )),
            Some(Followup::Start(_)) => Some(
                action("start-session", "New session")
                    .primary()
                    .tooltip("Start a new session in the local checkout  Enter"),
            ),
            None => None,
        };
        // One round button at a time: stop while there is nothing to send.
        let idle =
            empty && (p.uncertain || target != Some(Followup::Resume) || self.settled(target));
        if running && (idle || primary.is_none()) {
            return bar.child(self.stop_button(p, cx).ml_1());
        }
        if running {
            bar = bar.child(
                tool("stop-agent", IconName::Square, self.stop_label(p))
                    .size(px(ROW))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(Action::Stop, cx);
                    })),
            );
        }
        match primary {
            Some(button) => bar.child(
                button
                    .ml_1()
                    .disabled(idle || self.uploading())
                    .on_click(submit),
            ),
            None if self.busy() || self.agents.confirm.is_some() => bar,
            None => bar.child(
                caption(if p.approval.is_some() {
                    "Waiting for your decision"
                } else if active(p.phase) {
                    "Waiting for the agent"
                } else if p.phase == Phase::Applied {
                    "Applied locally"
                } else if p.phase == Phase::Conflict {
                    "Resolve the conflict to continue"
                } else {
                    "No active session"
                })
                .px_2(),
            ),
        }
    }

    /// The last turn finished, so nothing is waiting to be resumed.
    fn settled(&self, target: Option<Followup>) -> bool {
        target == Some(Followup::Resume)
            && self
                .agents
                .panels
                .get(&self.index)
                .is_some_and(|p| p.phase == Phase::Ready)
    }
    fn resume_button(&self) -> Button {
        let other = self
            .agents
            .panels
            .get(&self.index)
            .and_then(|p| p.provider)
            .filter(|p| *p != self.agents.provider(self.index));
        action(
            "resume-agent",
            match other {
                Some(p) => format!("Resume {}", agent::provider_name(p)),
                None => "Resume".into(),
            },
        )
        .tooltip("Continue this session without a new message")
    }

    pub(super) fn may_choose_model(&self) -> bool {
        self.agents.panels.get(&self.index).is_none_or(|p| {
            !p.goal_running
                && !active(p.phase)
                && !matches!(p.phase, Phase::Applied | Phase::Conflict)
        })
    }

    pub(super) fn can_archive(&self, i: usize) -> bool {
        self.agents.panels.get(&i).is_some_and(|p| {
            (p.phase != Phase::Idle || p.goal.is_some())
                && p.goal.as_ref().is_none_or(|g| !g.linked())
                && !active(p.phase)
                && p.phase != Phase::Conflict
        }) && !self.busy()
    }
    pub(super) fn ask_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_archive(self.index) {
            self.ask(Confirm::Archive, window, cx);
        }
    }
}
