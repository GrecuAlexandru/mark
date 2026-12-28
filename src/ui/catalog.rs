//! The desktop is the sole allocator of chat and catalog slots. The worker
//! receives both kinds of changes over the same ordered request channel.
use super::*;
use crate::project::Item;

#[derive(Default)]
pub(super) struct Catalog {
    pub(super) error: Option<String>,
    checking: bool,
    pub(super) manual: bool,
}

impl Desk {
    pub(super) fn available_components(&self) -> Vec<usize> {
        if self.project.show_components() {
            self.project.components().collect()
        } else {
            Vec::new()
        }
    }

    pub(super) fn watch_catalog(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.profile.is_none() || !self.project.show_components() {
            return;
        }
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if view
                    .update_in(cx, |this, window, cx| {
                        // Hidden projects can still have running workers. A
                        // removed component must withdraw that work as well.
                        if this.front
                            || this.agents.panels.iter().any(|(i, p)| {
                                !this.project.items[*i].is_chat() && agent::active(p.phase)
                            })
                        {
                            this.refresh_catalog(false, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn refresh_catalog(
        &mut self,
        manual: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.project.profile.as_ref() else {
            return;
        };
        if !profile.ui.components || self.catalog.checking {
            return;
        }
        let profile = profile.clone();
        let checkout = self.project.checkout();
        self.catalog.checking = true;
        self.catalog.manual = manual;
        if manual {
            cx.notify();
        }
        let task = cx.background_executor().spawn(async move {
            (|| {
                if let Some(checkout) = checkout {
                    checkout.verify(&profile.root)?;
                }
                profile.read_inventory()
            })()
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.accept_catalog(result, window, cx)
            });
        })
        .detach();
    }

    fn accept_catalog(
        &mut self,
        result: Result<Vec<Item>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog.checking = false;
        if std::mem::take(&mut self.catalog.manual) {
            cx.notify();
        }
        let fresh = match result {
            Err(e) => {
                if self.catalog.error.as_ref() != Some(&e) {
                    self.catalog.error = Some(e);
                    cx.notify();
                }
                return;
            }
            Ok(items) => items,
        };
        if self.catalog.error.take().is_some() {
            cx.notify();
        }
        if self
            .project
            .components()
            .map(|i| &self.project.items[i])
            .eq(fresh.iter())
        {
            return;
        }
        if self.tx.send(Request::Catalog(fresh.clone())).is_err() {
            self.catalog.error = Some("The workspace has stopped. Reopen Mark.".into());
            cx.notify();
            return;
        }
        let was_available = self.project.is_available(self.index);
        self.project.merge_inventory(fresh);
        self.rebuild_filter(cx);
        if was_available && !self.project.is_available(self.index) {
            self.agents.confirm = None;
            if !self.has_task() && !self.busy() && self.front {
                self.new_chat(window, cx);
            }
        } else if let Some(ix) = self.visible.iter().position(|i| *i == self.index) {
            self.list.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub(super) fn restore_slot(
        &mut self,
        i: usize,
        brief: Option<String>,
        reply: Option<String>,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pinned {
            self.pinned.insert(i);
        }
        if let Some(value) = brief
            && !self.pending.contains(&i)
            && !self.briefs.contains_key(&i)
        {
            self.briefs.insert(i, value);
            if i == self.index {
                self.set_editor(window, cx);
            }
        }
        if let Some(value) = reply {
            if i == self.index {
                if self.agents.reply.read(cx).value().is_empty() {
                    self.agents
                        .reply
                        .update(cx, |s, cx| s.set_value(uploads::content(value), window, cx));
                }
            } else {
                self.agents.unsent.entry(i).or_insert(value);
            }
        }
        self.rebuild_filter(cx);
    }

    pub(super) fn rebuild_filter(&mut self, cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        self.visible = self
            .available_components()
            .into_iter()
            .filter(|ix| {
                let i = &self.project.items[*ix];
                (!self.pinned_only || self.pinned.contains(ix))
                    && (i.title.to_lowercase().contains(&q)
                        || i.slug.to_lowercase().contains(&q)
                        || i.reference.as_ref().is_some_and(|r| {
                            r.title.to_lowercase().contains(&q)
                                || r.provider.to_lowercase().contains(&q)
                        }))
            })
            .collect();
    }

    pub(super) fn catalog_bar(&self, open: bool, cx: &mut Context<Self>) -> Div {
        let name = self
            .project
            .profile
            .as_ref()
            .map(|p| p.ui.components_label.trim())
            .filter(|v| !v.is_empty())
            .unwrap_or("Components")
            .to_owned();
        let tab = |id: &'static str, label: &'static str, pins: bool| {
            let selected = self.pinned_only == pins;
            div()
                .id(id)
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(selected)
                .test_support()
                .px(px(5.))
                .rounded(px(4.))
                .text_size(px(META))
                .text_color(rgb(if selected { INK } else { MUTED }))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(INK)))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if pins && !this.loaded {
                        return;
                    }
                    this.pinned_only = pins;
                    this.filter(window, cx);
                    this.focus.focus(window, cx)
                }))
        };
        let demo = self.project.profile.is_none();
        let error = self.catalog.error.as_ref();
        column()
            .px_2()
            .flex_shrink_0()
            .when(!open && !demo, |r| r.child(separator()).pb_1())
            .when(demo, |r| r.pt_2())
            .child(
                row()
                    .group("catalog")
                    .h(px(32.))
                    .gap(px(2.))
                    .pr(px(3.))
                    .child(
                        row()
                            .id("catalog-toggle")
                            .role(Role::Button)
                            .aria_label(name.clone())
                            .aria_expanded(open)
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .pl_2()
                            .gap_1()
                            .cursor_pointer()
                            .child(
                                text(name, META, MUTED)
                                    .font_weight(FontWeight::MEDIUM)
                                    .group_hover("catalog", |s| s.text_color(rgb(INK)))
                                    .min_w_0()
                                    .truncate(),
                            )
                            .child(if open {
                                revealed("catalog", icon(IconName::ChevronDown, 12., MUTED))
                            } else {
                                div().child(icon(IconName::ChevronRight, 12., MUTED))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_catalog(!open, cx);
                            })),
                    )
                    .when(open, |r| {
                        r.when(!demo, |r| {
                            r.child(revealed(
                                "catalog",
                                tool(
                                    "reload-catalog",
                                    IconName::RefreshCw,
                                    "Refresh from the local catalog",
                                )
                                .disabled(self.catalog.manual)
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.refresh_catalog(true, window, cx),
                                )),
                            ))
                        })
                        .child(tab("all", "All", false))
                        .child(tab("pinned", "Pinned", true))
                    }),
            )
            .when_some(error, |el, error| {
                el.child(
                    text(
                        format!(
                            "Showing the last valid list. {}",
                            error.chars().take(100).collect::<String>()
                        ),
                        META,
                        AMBER,
                    )
                    .px_2()
                    .pb_2(),
                )
            })
    }
}
