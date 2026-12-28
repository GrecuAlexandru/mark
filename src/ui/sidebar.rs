//! Navigation: actions, projects with their conversations, then the
//! component catalog when the project has one.
use super::agent::{active, conversation::activity_status};
use super::*;

/// A muted label with actions that appear when the section is hovered.
pub(super) fn section(name: impl Into<SharedString>) -> Div {
    row()
        .h(px(ROW))
        .flex_shrink_0()
        .pl_2()
        .pr(px(3.))
        .gap(px(2.))
        .child(
            text(name, META, MUTED)
                .font_weight(FontWeight::MEDIUM)
                .min_w_0()
                .truncate(),
        )
}

/// A top-level command with its shortcut on hover.
pub(super) fn command(
    id: &'static str,
    glyph: IconName,
    name: &'static str,
    keys: &'static str,
) -> Stateful<Div> {
    item(id, name, false)
        .group(id)
        .text_color(rgb(INK))
        .child(icon(glyph, 15., BODY))
        .child(div().flex_1().child(name))
        .child(revealed(id, caption(keys)))
}

impl Desk {
    pub(super) fn sidebar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let components = self.project.show_components();
        let open = components && self.catalog_open(cx);
        let tree = self.project.profile.is_some() || self.space.is_some();
        column()
            .size_full()
            .bg(rgb(RAIL))
            .when(tree, |rail| rail.child(self.project_rail(open, window, cx)))
            .when(components, |rail| {
                rail.when(tree && open, |r| r.child(self.splitter(cx)))
                    .child(self.catalog_bar(open, cx))
                    .when(open, |rail| rail.child(self.component_list(window, cx)))
            })
            .children(self.background(cx))
    }

    fn component_list(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let list = uniform_list(
            "components",
            self.visible.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| this.component_row(this.visible[ix], cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list)
        .size_full();
        column()
            .flex_1()
            .min_h_0()
            .px_2()
            .pb_2()
            .gap_1()
            .child(
                row()
                    .h(px(ROW))
                    .flex_shrink_0()
                    .pl_2()
                    .pr_1()
                    .gap_2()
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(rgb(if focused { 0x4c4c4c } else { LINE }))
                    .child(icon(IconName::Search, 13., MUTED))
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&self.search)
                                .appearance(false)
                                .small()
                                .px_0()
                                .text_size(px(UI))
                                .id("search")
                                .aria_label("Find a component"),
                        ),
                    ),
            )
            .child(if self.visible.is_empty() {
                column()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_start()
                    .child(caption(if self.pinned_only {
                        "No pinned components"
                    } else {
                        "No matching components"
                    }))
                    .child(
                        action("reset-filter", "Show all")
                            .ghost()
                            .ml(px(-9.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search.update(cx, |s, cx| s.set_value("", window, cx));
                                this.pinned_only = false;
                                this.filter(window, cx);
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.list)
                    .into_any_element()
            })
    }

    fn component_row(&self, i: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.project.items[i];
        let status = self.agents.status(i);
        let selected = i == self.index;
        let written = self.briefs.get(&i).is_some_and(|s| !s.is_empty());
        let hint = match status {
            Some((label, _)) => format!("{} · {label}", entry.title),
            None => entry.title.clone(),
        };
        item(("component", i), hint.clone(), selected)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(entry.title.clone()),
            )
            .when(written && status.is_none(), |r| {
                r.child(icon(IconName::FilePen, 13., MUTED))
            })
            .when(self.pinned.contains(&i) && !self.pinned_only, |r| {
                r.child(icon(IconName::Pin, 13., MUTED))
            })
            .children(Self::signal(status))
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(i, window, cx)
            }))
            .test_support()
    }

    /// Work that is going on, or waiting, somewhere you are not looking.
    fn background(&self, cx: &mut Context<Self>) -> Option<Div> {
        let mut jobs = Vec::new();
        let mut decisions = Vec::new();
        for (&i, p) in &self.agents.panels {
            if i == self.index {
                continue;
            }
            if p.needs_check
                || p.approval.is_some()
                || matches!(p.phase, Phase::Failed | Phase::Conflict | Phase::Paused)
            {
                decisions.push(i);
            } else if active(p.phase) {
                jobs.push(i);
            }
        }
        if jobs.is_empty() && decisions.is_empty() {
            return None;
        }
        let mut area = column()
            .flex_shrink_0()
            .px_2()
            .pb_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(LINE));
        for (mut list, id, color) in [(decisions, "decisions", AMBER), (jobs, "jobs", FOCUS)] {
            if list.is_empty() {
                continue;
            }
            list.sort_unstable();
            let next = list
                .iter()
                .copied()
                .find(|&i| i > self.index)
                .unwrap_or(list[0]);
            let label = match (id, list.len()) {
                ("jobs", 1) => "1 running".to_owned(),
                ("jobs", n) => format!("{n} running"),
                (_, 1) => "1 needs you".to_owned(),
                (_, n) => format!("{n} need you"),
            };
            let hint = format!("Go to {}", self.chat_name(next));
            area = area.child(
                item(id, label.clone(), false)
                    .test_support()
                    .child(dot(color))
                    .child(div().flex_1().child(label))
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.jump_to(next, window, cx)),
                    ),
            );
        }
        Some(area)
    }

    /// The name shown for a conversation or component everywhere.
    pub(super) fn chat_name(&self, i: usize) -> String {
        if !self.project.items[i].is_chat() {
            return self.project.items[i].title.clone();
        }
        let first = |s: &String| -> Option<String> {
            let line = s.trim().lines().next()?.trim();
            (!line.is_empty()).then(|| uploads::title_preview(line, 80))
        };
        self.names
            .get(&i)
            .and_then(first)
            .or_else(|| self.chat_titles.get(&i).and_then(first))
            .unwrap_or_else(|| "New chat".into())
    }

    pub(super) fn quiet(status: &str) -> bool {
        matches!(activity_status(status).0, "" | "Done" | "Ended")
    }
}
