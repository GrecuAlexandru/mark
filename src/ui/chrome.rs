//! The native frame only supplies the resize edges and shadow. Mark owns the
//! caption, including its draggable regions and the three window actions.
use super::*;
use gpui::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};

pub(super) const HEIGHT: f32 = 40.;

pub(super) fn content_size(window: &Window) -> Size<Pixels> {
    let padding = gpui::component::window_paddings(window);
    let viewport = window.viewport_size();
    size(
        viewport.width - padding.left - padding.right,
        viewport.height - padding.top - padding.bottom,
    )
}

fn zoom(window: &mut Window) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
    } else {
        window.zoom_window();
    }
}

impl Desk {
    pub(super) fn caption_drag(&self, id: &'static str, cx: &Context<Self>) -> Stateful<Div> {
        row()
            .id(id)
            .h_full()
            .min_w_0()
            .flex_1()
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        this.title_press = None;
                        zoom(window);
                    } else {
                        this.title_press = Some(event.position);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                if !event.dragging() {
                    this.title_press = None;
                }
                if let Some(start) = this.title_press
                    && ((event.position.x - start.x).abs() >= px(2.)
                        || (event.position.y - start.y).abs() >= px(2.))
                {
                    this.title_press = None;
                    window.start_window_move();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.title_press = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.title_press = None),
            )
            .on_mouse_down(MouseButton::Right, |event, window, cx| {
                window.show_window_menu(event.position);
                cx.stop_propagation();
            })
    }

    pub(super) fn titlebar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = self.rail_open(cx);
        row()
            .w_full()
            .h(px(HEIGHT))
            .gap_0()
            .flex_shrink_0()
            .when(open, |bar| {
                bar.child(
                    row()
                        .w(px(layout::width(cx)))
                        .h_full()
                        .bg(rgb(RAIL))
                        .flex_shrink_0()
                        .gap_0()
                        .pr_2()
                        .child(
                            self.caption_drag("brand-drag", cx)
                                .test_support()
                                .pl(px(14.))
                                .child(logo(20., window)),
                        )
                        .child(
                            tool("collapse", IconName::PanelLeft, "Hide sidebar  Ctrl B")
                                .on_click(cx.listener(|this, _, w, cx| this.rail(w, cx))),
                        ),
                )
            })
            .child(self.header(window, cx))
            .child(controls(window))
    }

    /// Where you are: the project, the conversation and, while inspecting
    /// one, the agent. Nothing below repeats it.
    fn header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.rail_open(cx);
        let agent = self
            .agents
            .thread
            .agent
            .clone()
            .filter(|_| self.has_task() && self.finder.is_none());
        let chat = self.is_chat();
        let fresh = chat && !self.has_task();
        let name = if chat {
            self.chat_name(self.index)
        } else {
            self.project.items[self.index].title.clone()
        };
        let crumb = |s: String, color| text(s, UI, color).min_w_0().truncate();
        let available =
            f32::from(content_size(window).width) - if open { layout::width(cx) } else { 80. };
        // At laptop widths the subscription readings and window controls
        // leave room for the agent name and a short route back.
        let compact = agent.is_some() && available < 850.;
        let mut path = self
            .caption_drag("title-drag", cx)
            .test_support()
            .gap(px(6.))
            .pl(px(if open && !compact { 16. } else { 8. }))
            .when(!compact && (available >= 650. || !open), |bar| {
                bar.child(crumb(self.project.name().to_owned(), MUTED).max_w(px(200.)))
                    .child(text("/", UI, FAINT))
            });
        path = match &agent {
            Some(agent) => path
                .when_else(
                    compact,
                    |bar| {
                        bar.child(
                            tool(
                                "crumb-thread",
                                IconName::ChevronLeft,
                                "Back to the conversation",
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.choose_agent(None, cx))),
                        )
                    },
                    |bar| {
                        bar.child(
                            crumb(name, MUTED)
                                .min_w(px(54.))
                                .id("crumb-thread")
                                .role(Role::Button)
                                .aria_label("Back to the conversation")
                                .cursor_pointer()
                                .hover(|s| s.text_color(rgb(INK)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| this.choose_agent(None, cx)))
                                .test_support(),
                        )
                        .child(text("/", UI, FAINT))
                    },
                )
                .child(
                    crumb(
                        if agent.is_empty() {
                            "Orchestrator".into()
                        } else {
                            self.agents
                                .panels
                                .get(&self.index)
                                .and_then(|p| {
                                    agent::conversation::children(p)
                                        .into_iter()
                                        .find(|c| c.id == agent)
                                })
                                .map_or_else(|| agent.clone(), |c| c.label())
                        },
                        INK,
                    )
                    .max_w(px(220.))
                    .font_weight(FontWeight::MEDIUM),
                ),
            None => path
                .child(crumb(name, if fresh { BODY } else { INK }).font_weight(FontWeight::MEDIUM)),
        };
        if !fresh && self.project.profile.is_some() {
            path = path.child(self.thread_menu(cx));
        }
        let review = match self.state {
            State::Live(_) => Some("Review is live"),
            State::Loading(_) => Some("Preparing review"),
            State::Closing => Some("Closing review"),
            _ => None,
        };
        let away = self.review_owner != Some(self.index) || (!chat && self.visible.is_empty());
        row()
            .h_full()
            .min_w_0()
            .flex_1()
            .gap_2()
            .when(!open, |h| {
                h.pl(px(14.)).child(logo(20., window)).child(
                    tool("expand", IconName::PanelLeft, "Show sidebar  Ctrl B")
                        .on_click(cx.listener(|this, _, window, cx| this.rail(window, cx))),
                )
            })
            .child(path)
            .when_some(review.filter(|_| away && self.busy()), |h, label| {
                h.child(
                    action("return-review", label)
                        .ghost()
                        .tooltip("Return to the open review")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(i) = this.review_owner {
                                this.jump_to(i, window, cx);
                            }
                        })),
                )
            })
            .child(self.panes.usage.clone())
    }

    /// Everything that acts on the whole conversation, one click away.
    fn thread_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let desk = cx.weak_entity();
        tool("thread-menu", IconName::Ellipsis, "Conversation actions").dropdown_menu(
            move |menu, _, cx| {
                let Some(view) = desk.upgrade() else {
                    return menu;
                };
                view.read(cx).thread_actions(menu.min_w(px(212.)), &desk)
            },
        )
    }

    pub(super) fn thread_actions(&self, menu: PopupMenu, desk: &WeakEntity<Self>) -> PopupMenu {
        let i = self.index;
        let mut menu = menu;
        let panel = self.agents.panels.get(&i);
        let entry = |label: &str, glyph, run: fn(&mut Desk, &mut Window, &mut Context<Desk>)| {
            menu_item(label, desk, run).icon(glyph)
        };
        if self.is_chat() {
            menu = menu.item(entry("Rename…", IconName::Pencil, |this, window, cx| {
                this.start_rename(this.index, window, cx)
            }));
        } else if self.project.show_components() {
            let pinned = self.pinned.contains(&i);
            menu = menu.item(
                entry(
                    if pinned { "Unpin" } else { "Pin" },
                    IconName::Pin,
                    |this, window, cx| this.pin(window, cx),
                )
                .disabled(!self.loaded),
            );
        }
        if self.project.profile.is_some() && !self.view_only() {
            menu = menu.item(entry(
                "Goal…",
                IconName::ListChecks,
                |this, window, cx| this.open_goal(window, cx),
            ));
        }
        if let Some(p) = panel.filter(|p| !p.timeline.is_empty()) {
            menu = menu
                .item(
                    entry(
                        "Find in conversation",
                        IconName::Search,
                        |this, window, cx| this.open_search(window, cx),
                    )
                    .disabled(p.approval.is_some()),
                )
                .item(entry(
                    if self.agents.thread.details() {
                        "Collapse all activity"
                    } else {
                        "Expand all activity"
                    },
                    if self.agents.thread.details() {
                        IconName::ChevronsDownUp
                    } else {
                        IconName::ChevronsUpDown
                    },
                    |this, _, cx| {
                        this.agents.thread.toggle_details();
                        cx.notify();
                    },
                ));
        }
        if panel.is_some_and(|p| p.can_compact) {
            menu = menu.item(entry("Compact now", IconName::Layers, |this, _, cx| {
                if this
                    .agents
                    .panels
                    .get(&this.index)
                    .is_some_and(|p| p.can_compact)
                {
                    this.command(Action::Compact, cx);
                }
            }));
        }
        if let Some(path) = panel.and_then(|p| p.workspace.clone()) {
            menu = menu.item(
                PopupMenuItem::new("Copy folder path")
                    .icon(IconName::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                    }),
            );
        }
        if self.can_archive(i) {
            menu = menu.separator().item(entry(
                "Archive…",
                IconName::Archive,
                |this, window, cx| this.ask_archive(window, cx),
            ));
        }
        menu
    }
}

/// A menu entry that acts on the Desk it was opened from.
pub(super) fn menu_item(
    label: impl Into<SharedString>,
    desk: &WeakEntity<Desk>,
    run: impl Fn(&mut Desk, &mut Window, &mut Context<Desk>) + 'static,
) -> PopupMenuItem {
    let desk = desk.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = desk.update(cx, |this, cx| run(this, window, cx));
    })
}

fn controls(window: &Window) -> Div {
    let restore = window.is_maximized() || window.is_fullscreen();
    let key = |id: &'static str, name: &'static str, close: bool| {
        row()
            .id(id)
            .role(Role::Button)
            .aria_label(name)
            .test_support()
            .justify_center()
            .h_full()
            .w(px(40.))
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(if close { 0xb3343c } else { HOVER })))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
    };
    // Three glyphs drawn on one 12px grid with the same one-pixel stroke.
    let glyph = |shape: &'static [u8]| svg().data(shape).size(px(12.)).text_color(rgb(BODY));
    row()
        .h_full()
        .gap_0()
        .ml_1()
        .flex_shrink_0()
        .child(
            key("frame-min", "Minimize", false)
                .child(glyph(br#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><path stroke="black" fill="none" d="M1 6.5H11"/></svg>"#))
                .on_click(|_, window, _| window.minimize_window()),
        )
        .child(
            key(
                "frame-zoom",
                if restore { "Restore" } else { "Maximize" },
                false,
            )
            .child(glyph(if restore {
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><path fill="none" stroke="black" d="M3.5 3V1.5H10.5V8.5H9M1.5 3.5H8.5V10.5H1.5Z"/></svg>"#
            } else {
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><rect x="1.5" y="1.5" width="9" height="9" stroke="black" fill="none"/></svg>"#
            }))
            .on_click(|_, window, _| zoom(window)),
        )
        .child(
            key("frame-close", "Close", true)
                .child(glyph(br#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><path stroke="black" fill="none" d="M1.5 1.5L10.5 10.5M10.5 1.5L1.5 10.5"/></svg>"#))
                .on_click(|_, window, _| window.remove_window()),
        )
}
