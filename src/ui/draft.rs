//! Saved revisions of a component, and the read-only drafts of the retired
//! private-copy workflow. Checking, undoing and archiving always go through
//! an explicit confirmation.
use super::agent::{Confirm, Patch, active, count_label, editable};
use super::*;
use gpui::base::FocusTrapElement;

impl Desk {
    /// One line about the revisions, directly above the field that adds one.
    pub(super) fn draft_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.has_task() || self.agents.edit_brief {
            return None;
        }
        let p = self.agents.panels.get(&self.index)?;
        let latest = p.revisions.last();
        // Local chats edit the checkout, so your editor already has the diff.
        if self.is_chat() && !p.legacy || latest.is_none() && p.workspace.is_none() {
            return None;
        }
        let open = self.agents.thread.draft_open;
        let summary = match latest {
            Some(v) => format!(
                "{} · {}{}",
                v.label,
                count_label(v.files.len(), "changed file"),
                if v.reviewed { " · Reviewed" } else { "" }
            ),
            None => "No saved revision yet".into(),
        };
        let mut bar = row().h(px(36.)).pl(px(6.)).pr(px(5.)).gap_1().child(
            row()
                .id("thread-draft")
                .role(Role::Button)
                .aria_label("Draft and revisions")
                .aria_expanded(open)
                .test_support()
                .tab_index(0)
                .h(px(26.))
                .px(px(6.))
                .gap(px(8.))
                .min_w_0()
                .flex_1()
                .rounded(px(RADIUS))
                .cursor_pointer()
                .focus_visible(|r| r.bg(rgb(HOVER)))
                .child(icon(IconName::FileDiff, 14., MUTED))
                .child(text(summary, UI, BODY).min_w_0().truncate())
                .child(icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    13.,
                    FAINT,
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.agents.thread.draft_open = !this.agents.thread.draft_open;
                    cx.notify();
                })),
        );
        if let Some(ix) = p.revisions.len().checked_sub(1)
            && !open
        {
            bar = self.revision_actions(bar, p, ix, cx);
        }
        let mut card = column()
            .id("draft")
            .flex_shrink_0()
            .rounded(px(RADIUS_L))
            .border_1()
            .border_color(rgb(LINE))
            .child(bar);
        if open {
            card = card.child(self.draft_details(p, cx));
        }
        Some(card.into_any_element())
    }

    fn revision_actions(&self, bar: Div, p: &Panel, ix: usize, cx: &mut Context<Self>) -> Div {
        let version = &p.revisions[ix];
        let id = version.id.clone();
        let label = version.label.clone();
        let previous = ix
            .checked_sub(1)
            .map_or_else(|| "Original".into(), |k| p.revisions[k].label.clone());
        let latest = ix + 1 == p.revisions.len();
        let locked = self.busy() || active(p.phase);
        let files = id.clone();
        let mut bar = bar.child(
            action(format!("files-{ix}"), "Changes")
                .ghost()
                .tooltip("Read the saved changes since the original")
                .disabled(locked)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask(Confirm::Inspect(files.clone()), window, cx);
                })),
        );
        if self.is_chat() {
            return bar;
        }
        let check = id.clone();
        let can_check = latest
            && version.reviewed
            && p.can_check
            && editable(p)
            && !version.files.is_empty()
            && !locked;
        bar = bar.child(
            action(format!("inspect-{ix}"), "Review")
                .when(can_check || !latest || version.reviewed, |b| b.ghost())
                .tooltip(format!("Compare {previous} and {label} in Chromium"))
                .disabled(locked)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.busy() && this.command(Action::Review(id.clone()), cx) {
                        this.review_owner = Some(this.index);
                        this.frozen_pair = Some([previous.clone(), label.clone()]);
                        this.state = State::Loading("Preparing frozen revisions".into());
                        this.agents.local = false;
                    }
                })),
        );
        bar.when(can_check, |bar| {
            bar.child(
                action(format!("check-{ix}"), "Run checks…").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.ask(Confirm::Check(check.clone()), window, cx);
                    },
                )),
            )
        })
    }

    fn draft_details(&self, p: &Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = column()
            .id("draft-details")
            .max_h(px(280.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(rgb(LINE))
            .py_1();
        for ix in (0..p.revisions.len()).rev() {
            let version = &p.revisions[ix];
            let bar = row()
                .h(px(34.))
                .flex_shrink_0()
                .pl(px(34.))
                .pr(px(5.))
                .gap_1()
                .child(
                    row()
                        .min_w_0()
                        .flex_1()
                        .child(text(version.label.clone(), UI, INK).flex_shrink_0())
                        .child(caption(count_label(version.files.len(), "file")).flex_shrink_0())
                        .when(version.reviewed, |r| r.child(caption("Reviewed")))
                        .child(
                            text(version.id.chars().take(10).collect::<String>(), META, FAINT)
                                .font_family(MONO)
                                .truncate(),
                        ),
                );
            body = body.child(self.revision_actions(bar, p, ix, cx));
        }
        if p.visual.is_some() {
            body = body.child(self.captured_views(p, cx));
        }
        let latest = p.revisions.last().map(|v| v.id.clone());
        let mut tools = row()
            .h(px(34.))
            .flex_shrink_0()
            .pl(px(34.))
            .pr(px(5.))
            .gap_1();
        if let Some(path) = &p.workspace {
            let clipboard = path.clone();
            tools = tools
                .child(
                    text(path.clone(), META, MUTED)
                        .font_family(MONO)
                        .min_w_0()
                        .truncate()
                        .text_ellipsis_start(),
                )
                .child(
                    tool(
                        "copy-draft",
                        if self.agents.copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        },
                        "Copy the folder path",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(clipboard.clone()));
                        this.agents.copied = true;
                        cx.notify();
                    })),
                );
        }
        tools = tools.child(div().flex_1());
        let idle = editable(p) && !self.busy() && p.workspace.is_some();
        if idle
            && !self.is_chat()
            && let Some(id) = latest
        {
            let check = id.clone();
            tools = tools
                .child(
                    action(
                        "visual-agent",
                        if p.visual.is_some() {
                            "Recheck views"
                        } else {
                            "Visual agent"
                        },
                    )
                    .ghost()
                    .tooltip("Compare two saved versions in Chromium at desktop and mobile sizes. Runs locally.")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.command(Action::Visual(check.clone()), cx);
                    })),
                );
        }
        if idle && !self.is_chat() {
            tools = tools.child(
                action("freeze", "Save revision")
                    .ghost()
                    .tooltip("Record local files for comparison")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(Action::Freeze, cx);
                    })),
            );
        }
        body.child(tools)
    }

    fn file_row(&self, n: usize, name: &str, id: &str, cx: &mut Context<Self>) -> Div {
        let open = self.agents.patch.as_ref().filter(|p| p.path == name);
        let path = name.to_owned();
        let target = id.to_owned();
        let (dir, base) = name
            .rsplit_once('/')
            .map_or(("", name), |(dir, base)| (dir, base));
        let mut file = column().w_full().flex_shrink_0().child(
            row()
                .id(format!("diff-{n}"))
                .role(Role::Button)
                .aria_label(name.to_owned())
                .aria_expanded(open.is_some())
                .test_support()
                .tab_index(0)
                .h(px(32.))
                .px_2()
                .rounded(px(RADIUS))
                .cursor_pointer()
                .hover(|r| r.bg(rgb(HOVER)))
                .focus_visible(|r| r.bg(rgb(HOVER)))
                .child(icon(
                    if open.is_some() {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    13.,
                    MUTED,
                ))
                .child(
                    text(base.to_owned(), CODE, INK)
                        .font_family(MONO)
                        .flex_shrink_0(),
                )
                .child(
                    text(dir.to_owned(), META, MUTED)
                        .font_family(MONO)
                        .min_w_0()
                        .truncate(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.agents.patch.as_ref().is_some_and(|p| p.path == path) {
                        this.agents.patch = None;
                    } else {
                        let key = uuid::Uuid::new_v4();
                        let request = Request::Diff(this.index, target.clone(), path.clone(), key);
                        let error = this
                            .tx
                            .send(request)
                            .err()
                            .map(|_| Err("The worker closed. Restart Mark.".into()));
                        this.agents.patch = Some(Patch {
                            key,
                            path: path.clone(),
                            value: error,
                            visible: 160,
                        });
                    }
                    cx.notify();
                })),
        );
        let Some(patch) = open else { return file };
        let delta = match &patch.value {
            None => return file.child(caption("Reading saved files").pl(px(29.)).py_1()),
            Some(Err(error)) => {
                return file.child(text(error.clone(), UI, WARN).pl(px(29.)).py_1());
            }
            Some(Ok(s)) => s,
        };
        let mut lines = delta.lines();
        let summary = lines.next().unwrap_or_default();
        let raw = delta.clone();
        let mut body =
            column()
                .w_full()
                .mt_1()
                .mb_2()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(WELL))
                .overflow_hidden()
                .pb_1()
                .child(
                    row()
                        .h(px(30.))
                        .pl_3()
                        .pr_1()
                        .child(caption(summary.to_owned()).flex_1().min_w_0().truncate())
                        .child(tool("copy-diff", IconName::Copy, "Copy diff").on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()))
                            }),
                        )),
                );
        for line in lines.by_ref().take(patch.visible) {
            let (fg, bg) = match line.chars().next() {
                Some('+') => (ADDED, ADDED_BG),
                Some('-') => (REMOVED, REMOVED_BG),
                Some('@') => (MUTED, WELL),
                _ => (BODY, WELL),
            };
            // Escape controls and directional overrides in untrusted source.
            let mut shown = String::new();
            for c in line.chars().take(500) {
                match c {
                    '\t' => shown.push_str("    "),
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                        shown.extend(c.escape_unicode())
                    }
                    c if c.is_control() => shown.extend(c.escape_unicode()),
                    c => shown.push(c),
                }
            }
            if line.chars().nth(500).is_some() {
                shown.push_str("… [line clipped]");
            }
            body = body.child(
                text(shown, CODE, fg)
                    .bg(rgb(bg))
                    .px_3()
                    .line_height(px(19.))
                    .font_family(MONO)
                    .flex_shrink_0(),
            );
        }
        if lines.next().is_some() {
            body = body.child(
                row()
                    .px_2()
                    .pt_1()
                    .child(
                        action("more-diff", "Show more")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(p) = &mut this.agents.patch {
                                    p.visible += 160;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        file = file.child(body);
        file
    }

    /// Open a question or the changes page. The field that had the keyboard
    /// may be gone from the screen, so the window takes it for Escape.
    pub(super) fn ask(&mut self, intent: Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.agents.patch = None;
        self.agents.focus_cancel = !matches!(intent, Confirm::Check(_) | Confirm::Inspect(_));
        self.agents.confirm = Some(intent);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// The confirm button acts only on the request that was on screen.
    fn owner_buttons(
        &self,
        intent: &Confirm,
        label: &'static str,
        permitted: bool,
        cx: &Context<Self>,
    ) -> Div {
        let i = self.index;
        let read_only = matches!(intent, Confirm::Inspect(_));
        let request = intent.clone();
        let running = active(self.agents.panels[&i].phase);
        row()
            .justify_end()
            .flex_shrink_0()
            .child(
                action(
                    "cancel-owner-action",
                    if read_only { "Done" } else { "Cancel" },
                )
                .track_focus(&self.agents.cancel_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.agents.confirm = None;
                    this.restore_focus(window, cx);
                    cx.notify();
                })),
            )
            .when(!read_only, |bar| {
                bar.child(
                    action("confirm-owner-action", label)
                        .track_focus(&self.agents.confirm_focus)
                        .primary()
                        .disabled(!permitted || self.busy() || running)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.index != i
                                || !permitted
                                || this.busy()
                                || this.agents.confirm.as_ref() != Some(&request)
                            {
                                return;
                            }
                            this.agents.confirm = None;
                            let action = match &request {
                                Confirm::Inspect(_) => return,
                                Confirm::Session(nonce, action) => {
                                    return this.confirm_session(*nonce, action, window, cx);
                                }
                                Confirm::Check(id) => Action::Check(id.clone()),
                                Confirm::Undo => Action::Undo,
                                Confirm::Archive => Action::New,
                            };
                            this.command(action, cx);
                        })),
                )
            })
    }

    /// Full-size view for reading changes, with the decision under it.
    pub(super) fn changes(&self, cx: &mut Context<Self>) -> Div {
        let Some(intent @ (Confirm::Check(id) | Confirm::Inspect(id))) = &self.agents.confirm
        else {
            return div();
        };
        let p = &self.agents.panels[&self.index];
        let version = p.revisions.iter().find(|v| &v.id == id);
        let files = version.map_or(&[][..], |v| &v.files);
        let name = version.map_or("revision", |v| v.label.as_str());
        let check = matches!(intent, Confirm::Check(_));
        let (head, note) = if check {
            (
                format!("Check {name}?"),
                format!(
                    "These edits are already in {}. Mark runs focused checks, then full checks, on a disposable copy. No files are applied or reverted.",
                    self.project.name()
                ),
            )
        } else {
            (
                format!("Changes in {name}"),
                "Compared with the files from the start of the task. This includes anything else edited there since.".into(),
            )
        };
        let permitted =
            check && p.can_check && version.is_some_and(|v| v.reviewed && !v.files.is_empty());
        column()
            .size_full()
            .child(
                div()
                    .id("confirmation")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        measure()
                            .pt_6()
                            .pb_4()
                            .gap_1()
                            .child(heading(head))
                            .child(text(note, UI, BODY).line_height(px(20.)))
                            .child(
                                row()
                                    .pt_3()
                                    .pb_1()
                                    .child(caption(count_label(files.len(), "changed file")))
                                    .child(
                                        text(id.clone(), META, FAINT)
                                            .font_family(MONO)
                                            .min_w_0()
                                            .truncate(),
                                    ),
                            )
                            .children(
                                files
                                    .iter()
                                    .enumerate()
                                    .map(|(n, name)| self.file_row(n, name, id, cx)),
                            ),
                    ),
            )
            .child(measure().py_3().flex_shrink_0().child(self.owner_buttons(
                intent,
                "Run checks",
                permitted,
                cx,
            )))
    }

    /// A short question about something that is hard to take back.
    pub(super) fn dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let intent = self.agents.confirm.as_ref()?;
        let p = self.agents.panels.get(&self.index)?;
        let (head, note, label, permitted): (_, String, _, _) = match intent {
            Confirm::Check(_) | Confirm::Inspect(_) => return None,
            Confirm::Session(nonce, _) => (
                "Use this saved session?",
                format!("Mark can’t verify which account owns this {} history. Continue once with the current login only if it’s yours. You can also cancel and start a new session.", p.provider.map(agent::provider_name).unwrap_or("provider")),
                "Use once", p.unknown_owner == Some(*nonce),
            ),
            Confirm::Undo => (
                "Undo local changes?",
                format!(
                    "Restore the files changed by this task in {} to their previous contents.",
                    self.project.name()
                ),
                "Undo changes",
                p.can_undo,
            ),
            Confirm::Archive if self.is_chat() => (
                "Archive this conversation?",
                "The conversation leaves the sidebar and can’t be resumed. Your files stay as they are.".into(),
                "Archive conversation",
                p.phase != Phase::Conflict,
            ),
            Confirm::Archive => (
                "Archive this task?",
                if p.can_undo || p.phase == Phase::Applied {
                    "Mark keeps a local archive. You’ll lose access to this draft and its Undo action in Mark. Your files stay as they are."
                } else {
                    "The task and its revisions leave the workspace. Your files stay as they are."
                }
                .into(),
                "Archive task",
                p.phase != Phase::Conflict,
            ),
        };
        Some(
            div()
                .id("dialog-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.agents.confirm = None;
                        this.restore_focus(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    surface()
                        .id("confirmation")
                        .focus_trap("confirmation", &self.agents.dialog_focus)
                        .role(Role::AlertDialog)
                        .aria_label(head)
                        .test_support()
                        .w(px(420.))
                        .p_5()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(title(head))
                        .child(text(note, UI, BODY).line_height(px(20.)))
                        .child(self.owner_buttons(intent, label, permitted, cx).pt_3()),
                )
                .into_any_element(),
        )
    }
}
