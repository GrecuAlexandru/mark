//! A component page: what it is, the two revisions being compared, and the
//! notes left on them.
use super::agent::conversation::activity_status;
use super::*;

impl Desk {
    pub(super) fn component_head(&self, cx: &mut Context<Self>) -> Div {
        let item = &self.project.items[self.index];
        let pinned = self.pinned.contains(&self.index);
        column()
            .pt_2()
            .pb_5()
            .gap_1()
            .child(
                row()
                    .child(heading(item.title.clone()).min_w_0().truncate())
                    .child(
                        tool(
                            "pin-component",
                            IconName::Pin,
                            if pinned {
                                "Unpin  Ctrl D"
                            } else {
                                "Pin  Ctrl D"
                            },
                        )
                        .disabled(!self.loaded)
                        .when(pinned, |b| b.text_color(rgb(INK)).bg(rgb(SELECTED)))
                        .on_click(cx.listener(|this, _, window, cx| this.pin(window, cx))),
                    ),
            )
            .child(caption(if item.group.is_empty() {
                item.slug.clone()
            } else {
                format!("{} · {}", item.group, item.slug)
            }))
            .when_some(item.reference.as_ref(), |el, reference| {
                let href = reference.href.clone();
                el.child(
                    caption(format!(
                        "Reference · {} · {}",
                        reference.title, reference.provider
                    ))
                    .id("component-reference")
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(href.clone()).build(window, cx)),
                )
            })
            .when(!item.description.is_empty(), |el| {
                el.child(
                    text(item.description.clone(), READ, BODY)
                        .pt_2()
                        .line_height(px(22.)),
                )
            })
    }

    fn review_button(&self, cx: &mut Context<Self>) -> Button {
        let busy = self.busy();
        let elsewhere = self.review_owner != Some(self.index);
        let label = match &self.state {
            _ if elsewhere && busy => "Review open elsewhere",
            State::Loading(_) => "Cancel",
            State::Closing => "Stopping",
            State::Live(_) => "Stop review",
            State::Error(_) if !elsewhere && self.frozen_pair.is_none() => "Try again",
            _ if self.has_task() => "Review local files",
            _ => "Open review",
        };
        action("review", label)
            .when(!busy && !self.has_task(), |b| b.primary())
            .tooltip("Compare both revisions in Chromium  Ctrl Shift R")
            .disabled(matches!(self.state, State::Closing) || (elsewhere && busy))
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
    }

    /// Both revisions, one line each, and the button that opens them.
    pub(super) fn comparison(&self, cx: &mut Context<Self>) -> Div {
        let here = self.review_owner == Some(self.index);
        let open = !self.has_task() || (here && self.busy()) || self.agents.local;
        let name = if here && self.frozen_pair.is_some() {
            "Frozen revisions"
        } else if self.has_task() {
            "Local comparison"
        } else {
            "Compare"
        };
        let foldable = self.has_task() && !self.busy();
        let head = row()
            .h(px(32.))
            .child(
                row()
                    .id("toggle-local")
                    .flex_1()
                    .gap_1()
                    .child(text(name, UI, INK).font_weight(FontWeight::MEDIUM))
                    .when(foldable, |r| {
                        r.role(Role::Button)
                            .aria_expanded(open)
                            .cursor_pointer()
                            .child(icon(
                                if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                13.,
                                MUTED,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agents.local = !this.agents.local;
                                this.frozen_pair = None;
                                this.state = State::Idle;
                                this.agents.thread.changed();
                                cx.notify();
                            }))
                    }),
            )
            .child(self.review_button(cx));
        let message = match &self.state {
            _ if !here => None,
            State::Idle => None,
            State::Closing => Some(("Closing both previews".to_owned(), MUTED)),
            State::Loading(s) => Some((s.clone(), MUTED)),
            State::Live(ids) => Some((
                if ids[0] == ids[1] {
                    "Open in Chromium. Both sides use the same source with separate state."
                } else if self.frozen_pair.is_some() && self.latest_revision(&ids[1]) {
                    "Open in Chromium. Use Attach there to include the current view in your next message."
                } else {
                    "Open in Chromium. Preferences are saved locally."
                }
                .to_owned(),
                MUTED,
            )),
            State::Error(e) => Some((e.clone(), WARN)),
        };
        column()
            .pt_1()
            .pb_2()
            .child(head)
            .when(open, |el| {
                el.child(
                    column()
                        .mt_1()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rgb(LINE))
                        .child(self.source(0, cx))
                        .child(separator())
                        .child(self.source(1, cx)),
                )
            })
            .when_some(message, |el, (s, color)| {
                el.child(
                    text(s.clone(), UI, color)
                        .id("status")
                        .role(Role::Status)
                        .aria_label(s)
                        .pt_2()
                        .line_height(px(20.)),
                )
            })
    }

    fn source(&self, i: usize, cx: &mut Context<Self>) -> Div {
        let second = i == 1;
        let side = if second { "B" } else { "A" };
        let base = &self.project.bases[self.base];
        let demo = self.project.profile.is_none();
        let here = self.review_owner == Some(self.index);
        let pair = self.frozen_pair.as_ref().filter(|_| here);
        let candidate = self
            .project
            .profile
            .as_ref()
            .and_then(|p| p.candidate.as_ref());
        let live = match &self.state {
            State::Live(ids) if here => Some(ids),
            _ => None,
        };
        let label = match (pair, demo, second) {
            (Some(pair), ..) => pair[i].clone(),
            (_, true, true) => "Variation".into(),
            (_, true, false) => "Original".into(),
            (_, _, true) if candidate.is_some() => "Candidate".into(),
            (_, _, true) => "Working tree".into(),
            _ if self.base == 0 => "HEAD".into(),
            _ => format!("HEAD~{}", self.base),
        };
        let detail = match (pair, demo, second) {
            (Some(_), _, true) => "Selected revision".into(),
            (Some(_), ..) => "Earlier snapshot".into(),
            (_, true, _) => "Built-in fixture".into(),
            (_, _, true) => match candidate {
                Some(path) => path.display().to_string(),
                None if live.is_some() => "Captured when the review opened".into(),
                None => "Includes uncommitted changes".into(),
            },
            _ => base
                .0
                .split_once("  ·  ")
                .map(|(_, s)| s.split_once("  ").map(|(_, s)| s).unwrap_or(s))
                .unwrap_or(&base.0)
                .to_string(),
        };
        let hash = if let Some(ids) = live {
            ids[i].chars().take(10).collect::<String>()
        } else if pair.is_none() && !demo && !second {
            base.1.chars().take(7).collect::<String>()
        } else {
            String::new()
        };
        let busy = self.busy();
        let step = |id, glyph, hint, enabled: bool, delta: isize| {
            tool(id, glyph, hint)
                .disabled(busy || !enabled)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let last = this.project.bases.len().saturating_sub(1);
                    this.base = this.base.saturating_add_signed(delta).min(last);
                    this.state = State::Idle;
                    this.agents.thread.changed();
                    cx.notify()
                }))
        };
        row()
            .h(px(40.))
            .pl_3()
            .pr_2()
            .gap_3()
            .child(
                text(side, META, MUTED)
                    .font_weight(FontWeight::MEDIUM)
                    .w(px(10.)),
            )
            .child(text(label, UI, INK).flex_shrink_0())
            .child(text(detail, UI, MUTED).min_w_0().flex_1().truncate())
            .when(!hash.is_empty(), |r| {
                r.child(text(hash, META, MUTED).font_family(MONO).flex_shrink_0())
            })
            .when(live.is_some(), |r| {
                r.child(
                    action(("prefer", i), format!("Prefer {side}"))
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, _| {
                            let _ = this.tx.send(Request::Prefer(side.into()));
                        })),
                )
            })
            .when(
                live.is_none() && pair.is_none() && !second && self.project.bases.len() > 1,
                |r| {
                    r.child(
                        row()
                            .gap_0()
                            .child(step(
                                "older",
                                IconName::ChevronLeft,
                                "Older commit",
                                self.base + 1 < self.project.bases.len(),
                                1,
                            ))
                            .child(step(
                                "newer",
                                IconName::ChevronRight,
                                "Newer commit",
                                self.base > 0,
                                -1,
                            )),
                    )
                },
            )
    }

    pub(super) fn notes(&self) -> Div {
        column()
            .pt_4()
            .child(
                text("Notes", UI, INK)
                    .font_weight(FontWeight::MEDIUM)
                    .h(px(32.)),
            )
            .children(self.history.iter().map(|entry| {
                let side = if entry.side == "A" { "A" } else { "B" };
                row()
                    .items_start()
                    .gap_3()
                    .pl_3()
                    .pr_2()
                    .py_2()
                    .child(
                        text(side, META, MUTED)
                            .font_weight(FontWeight::MEDIUM)
                            .w(px(10.))
                            .line_height(px(20.)),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .when(!entry.text.is_empty(), |el| {
                                el.child(text(entry.text.clone(), UI, INK).line_height(px(20.)))
                            })
                            .child(
                                text(
                                    entry.label.clone(),
                                    if entry.text.is_empty() { UI } else { META },
                                    if entry.text.is_empty() { INK } else { MUTED },
                                )
                                .line_height(px(20.))
                                .truncate(),
                            ),
                    )
                    .child(
                        text(entry.hash.chars().take(7).collect::<String>(), META, FAINT)
                            .font_family(MONO)
                            .line_height(px(20.))
                            .flex_shrink_0(),
                    )
                    .child(figures(entry.when.clone(), MUTED).line_height(px(20.)))
            }))
    }

    /// The state of a conversation, only while it asks for attention.
    pub(super) fn signal(status: Option<(&'static str, u32)>) -> Option<Div> {
        let (label, color) = status?;
        match label {
            "Draft" => Some(caption(label).flex_shrink_0()),
            _ if matches!(color, FOCUS | AMBER | WARN) => Some(dot(color).mr(px(3.))),
            _ => None,
        }
    }
    pub(super) fn agent_signal(status: &str) -> Option<Div> {
        Self::signal(Some(activity_status(status)))
    }
}
