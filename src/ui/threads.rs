//! Conversations of the active project, their agents, and naming them.
use super::agent::conversation::{Child, activity_status, children};
use super::*;
use gpui::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu};

// Text starts on one line for a project, its chats, and their agents.
const INDENT: f32 = 28.;

pub(super) struct ThreadLink {
    pub index: Option<usize>,
    pub slug: String,
    pub title: String,
    pub status: Option<(&'static str, u32)>,
}

#[derive(Default)]
pub(super) struct ThreadNav {
    folded: HashSet<ThreadId>,
}

/// A name being edited in place.
pub(super) struct Rename {
    index: usize,
    field: Entity<InputState>,
}

// A frame can outlive a project switch or an archive. An index alone isn't
// enough to identify the conversation a row was rendered for.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ThreadId {
    project: String,
    slug: String,
    index: usize,
}

impl ThreadId {
    fn matches(&self, desk: &Desk) -> bool {
        desk.project.is_available(self.index)
            && desk.project.items[self.index].slug == self.slug
            && self.project == desk.project.id()
    }

    fn current(&self, desk: &Desk) -> bool {
        desk.index == self.index && self.matches(desk)
    }
}

/// A conversation row in any project. Its title lines up with the project's.
pub(super) fn thread_item(id: impl Into<ElementId>, title: &str, selected: bool) -> Stateful<Div> {
    item(id, title.to_owned(), selected)
        .pl(px(INDENT))
        .child(div().min_w_0().flex_1().truncate().child(title.to_owned()))
}

impl Desk {
    pub(super) fn thread_links(&self, active: bool) -> Vec<ThreadLink> {
        let mut chats = Vec::new();
        // Keep the active component's conversation reachable alongside chats.
        if active
            && self.project.is_available(self.index)
            && !self.is_chat()
            && self
                .agents
                .panels
                .get(&self.index)
                .is_some_and(|p| p.provider.is_some() || !p.timeline.is_empty())
        {
            let item = &self.project.items[self.index];
            chats.push(ThreadLink {
                index: Some(self.index),
                slug: item.slug.clone(),
                title: item.title.clone(),
                status: self.agents.status(self.index),
            });
        }
        for (i, item) in self.project.items.iter().enumerate().rev() {
            if !item.is_chat() || !self.project.is_available(i) {
                continue;
            }
            let known = [self.names.get(&i), self.chat_titles.get(&i)]
                .into_iter()
                .flatten()
                .any(|s| !s.trim().is_empty());
            let draft = self
                .briefs
                .get(&i)
                .and_then(|s| s.trim().lines().next())
                .or_else(|| self.goal_drafts.contains_key(&i).then_some("Draft goal"))
                .or_else(|| {
                    self.agents
                        .unsent
                        .get(&i)
                        .filter(|s| !s.trim().is_empty())
                        .map(|_| "Draft reply")
                });
            let status = self.agents.status(i);
            // An empty chat is not worth a row. "New chat" already opens it.
            if !known && draft.is_none() && status.is_none() {
                continue;
            }
            let unsent = !self.chat_titles.contains_key(&i) && draft.is_some();
            chats.push(ThreadLink {
                index: Some(i),
                slug: item.slug.clone(),
                title: match draft {
                    Some(draft) if !known => uploads::title_preview(draft, 80),
                    _ => self.chat_name(i),
                },
                status: status.or_else(|| unsent.then_some(("Draft", MUTED))),
            });
        }
        chats
    }

    /// Whether the open chat is still blank, so "New chat" shows as current.
    pub(super) fn blank(&self) -> bool {
        self.is_chat()
            && !self.has_task()
            && self.agents.status(self.index).is_none()
            && !self.names.contains_key(&self.index)
            && !self.goal_drafts.contains_key(&self.index)
            && !self.chat_titles.contains_key(&self.index)
            && self
                .agents
                .unsent
                .get(&self.index)
                .is_none_or(|s| s.trim().is_empty())
            && self
                .briefs
                .get(&self.index)
                .is_none_or(|s| s.trim().is_empty())
    }

    pub(super) fn thread_rows(&self, chats: Vec<ThreadLink>, cx: &Context<Self>) -> Div {
        let project = self.project.id();
        let mut rows = column().min_w_0().flex_shrink_0().gap(px(1.));
        for chat in chats {
            if let Some(i) = chat.index {
                rows = rows.child(self.thread_row(&project, i, chat, cx));
            }
        }
        rows
    }

    fn thread_row(&self, project: &str, i: usize, chat: ThreadLink, cx: &Context<Self>) -> Div {
        let title = chat.title;
        let entry = &self.project.items[i];
        let key = ThreadId {
            project: project.to_owned(),
            slug: entry.slug.clone(),
            index: i,
        };
        if let Some(rename) = self.renaming.as_ref().filter(|r| r.index == i) {
            return self.rename_row(rename, cx);
        }
        let current = self.index == i;
        let panel = self.agents.panels.get(&i);
        let agents = panel.map(children).unwrap_or_default();
        // A conversation without subagents needs no second level.
        let tree = current && !agents.is_empty();
        let open = tree && !self.thread_nav.folded.contains(&key);
        let selected = current && (!open || self.agents.thread.agent.is_none());
        let status = chat.status;
        let hint = status.map_or_else(|| title.clone(), |(state, _)| format!("{title} · {state}"));
        let target = key.clone();
        let group = SharedString::from(format!("thread-{i}"));
        let desk = cx.weak_entity();
        let menu_desk = desk.clone();
        let chat_row = entry.is_chat();
        let toggle = key.clone();
        let link = thread_item(("chat-thread", i), &title, selected)
            .when(chat_row, |r| r.pr(px(30.)))
            .children(Self::signal(status).map(|dot| {
                // Shares the place of the menu button that replaces it.
                div()
                    .flex_shrink_0()
                    .when(chat_row, |s| s.mr(px(-22.)))
                    .group_hover(group.clone(), |s| s.opacity(0.))
                    .child(dot)
            }))
            .aria_description(hint.clone())
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if !target.matches(this) {
                    return;
                }
                if event.click_count() == 2 && this.is_chat() && this.has_task() {
                    this.start_rename(i, window, cx);
                    return;
                }
                this.expand_active(window, cx);
                this.finder = None;
                this.goal_editor = None;
                this.git = None;
                this.extensions = Default::default();
                this.agents.confirm = None;
                this.jump_to(i, window, cx);
                this.choose_agent(None, cx);
                if this.is_chat() {
                    this.focus_composer(window, cx);
                }
            }))
            .test_support();
        let link = if chat_row {
            link.context_menu(move |menu, _, cx| thread_menu(menu, &desk, i, cx))
                .into_any_element()
        } else {
            link.into_any_element()
        };
        let body = column().min_w_0().flex_shrink_0().gap(px(1.)).child(
            div()
                .relative()
                .group(group.clone())
                .child(link)
                .when(chat_row, |r| {
                    r.child(
                        revealed(
                            group,
                            tool(
                                format!("thread-menu-{i}"),
                                IconName::Ellipsis,
                                "Conversation actions",
                            )
                            .dropdown_menu(move |menu, _, cx| thread_menu(menu, &menu_desk, i, cx)),
                        )
                        .absolute()
                        .top(px(2.))
                        .right(px(3.)),
                    )
                })
                .when(tree, |r| {
                    r.child(
                        row()
                            .id(("thread-toggle", i))
                            .role(Role::Button)
                            .aria_label(if open {
                                "Collapse agents"
                            } else {
                                "Expand agents"
                            })
                            .aria_expanded(open)
                            .absolute()
                            .top(px(4.))
                            .left(px(6.))
                            .size(px(20.))
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|r| r.bg(rgb(0x363636)))
                            .child(icon(
                                if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                13.,
                                MUTED,
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !toggle.current(this) {
                                    return;
                                }
                                if open {
                                    this.thread_nav.folded.insert(toggle.clone());
                                } else {
                                    this.thread_nav.folded.remove(&toggle);
                                }
                                this.refresh(Region::Rail, cx);
                            }))
                            .test_support(),
                    )
                }),
        );
        if !open {
            return body;
        }
        let mut body = body.child(self.agent_row(&key, None, cx));
        for (ix, child) in agents.iter().enumerate() {
            body = body.child(self.agent_row(&key, Some((ix, child)), cx));
        }
        body
    }

    fn agent_row(
        &self,
        key: &ThreadId,
        child: Option<(usize, &Child<'_>)>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let i = key.index;
        let (id, name, label, glyph, assignment, state) = match child {
            Some((ix, agent)) => (
                ElementId::from(format!("thread-agent-{i}-{ix}")),
                agent.id,
                agent.label(),
                IconName::GitFork,
                agent.assignment,
                agent.status,
            ),
            None => (
                ElementId::from(("orchestrator", i)),
                "",
                "Orchestrator".to_owned(),
                IconName::Bot,
                self.agents.panels.get(&i).map_or("", |p| p.agent.as_str()),
                "",
            ),
        };
        let selected = self.agents.thread.agent.as_deref() == Some(name);
        let state_name = activity_status(state).0;
        let mut hint = label.clone();
        if let Some(seconds) = child.and_then(|(_, c)| c.elapsed) {
            hint.push_str(&format!(" · {seconds}s observed"));
        }
        if !state_name.is_empty() {
            hint.push_str(&format!(" · {state_name}"));
        }
        if !assignment.is_empty() {
            hint.push('\n');
            hint.push_str(&uploads::title_preview(assignment, 360));
        }
        let owner = key.clone();
        let target = name.to_owned();
        item(id, label.clone(), selected)
            .aria_description(hint.clone())
            .h(px(26.))
            .pl(px(
                INDENT + child.map_or(0., |(_, c)| c.depth.min(5) as f32 * 12.)
            ))
            .gap(px(6.))
            .text_size(px(META))
            .child(icon(glyph, 13., if selected { INK } else { MUTED }))
            .child(div().min_w_0().flex_1().truncate().child(label))
            .when(!Self::quiet(state), |r| {
                r.children(Self::agent_signal(state))
            })
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).max_w(px(330.)).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !owner.current(this) || this.thread_nav.folded.contains(&owner) {
                    return;
                }
                this.finder = None;
                this.goal_editor = None;
                this.git = None;
                this.extensions = Default::default();
                this.agents.confirm = None;
                this.focus.focus(window, cx);
                this.choose_agent(Some(target.clone()), cx);
            }))
            .test_support()
    }

    pub(super) fn start_rename(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project.items.get(i).is_some_and(|it| it.is_chat()) {
            return;
        }
        let name = self.chat_name(i);
        let field = cx.new(|cx| InputState::new(window, cx).default_value(name));
        cx.subscribe_in(
            &field,
            window,
            |this, field, event: &InputEvent, window, cx| {
                let done = matches!(event, InputEvent::PressEnter { .. });
                if !done && !matches!(event, InputEvent::Blur) {
                    return;
                }
                let Some(rename) = this.renaming.take_if(|r| &r.field == field) else {
                    return;
                };
                let name = field.read(cx).value().trim().to_owned();
                if name != this.chat_name(rename.index) {
                    this.rename(rename.index, name);
                }
                if done {
                    this.focus_composer(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        field.update(cx, |field, cx| {
            field.focus(window, cx);
            field.select_all(window, cx);
        });
        self.renaming = Some(Rename { index: i, field });
        self.show_rail(true, cx);
        cx.notify();
    }

    /// Names are a local label. An empty one restores the original title.
    pub(super) fn rename(&mut self, i: usize, name: String) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(120).collect();
        let changed = if name.is_empty() {
            self.names.remove(&i).is_some()
        } else {
            self.names.insert(i, name.clone()).as_ref() != Some(&name)
        };
        if changed && self.tx.send(Request::Rename(i, name)).is_err() {
            self.save_error = Some("The workspace has stopped. Restart Mark.".into());
        }
    }

    fn rename_row(&self, rename: &Rename, cx: &Context<Self>) -> Div {
        let _ = cx;
        row().h(px(ROW)).flex_shrink_0().pl(px(INDENT - 9.)).child(
            row()
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(px(8.))
                .rounded(px(RADIUS))
                .bg(rgb(BASE))
                .border_1()
                .border_color(rgb(FOCUS))
                .child(
                    Input::new(&rename.field)
                        .appearance(false)
                        .small()
                        .px_0()
                        .text_size(px(UI))
                        .id("rename-chat")
                        .aria_label("Conversation name"),
                ),
        )
    }
}

/// The same actions from the row's button and from a secondary click.
fn thread_menu(menu: PopupMenu, desk: &WeakEntity<Desk>, i: usize, cx: &App) -> PopupMenu {
    let Some(view) = desk.upgrade() else {
        return menu;
    };
    let view = view.read(cx);
    let menu = menu.min_w(px(176.)).item(
        chrome::menu_item("Rename…", desk, move |this, window, cx| {
            this.start_rename(i, window, cx)
        })
        .icon(IconName::Pencil),
    );
    let removable = view.can_archive(i);
    menu.item(
        chrome::menu_item("Archive…", desk, move |this, window, cx| {
            if this.can_archive(i) {
                this.jump_to(i, window, cx);
                this.ask_archive(window, cx);
            }
        })
        .icon(IconName::Archive)
        .disabled(!removable),
    )
}

#[cfg(all(test, feature = "ui-tests"))]
#[::core::prelude::v1::test]
fn active_project_threads_filter_and_follow_agent_updates() {
    use crate::flow::Line;
    use gpui::test::TestWindowExt;
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let mut project = Project::demo();
    project.profile = Some(
        toml::from_str(
            r#"
        name = "Studio"
        root = "/fixture"
        [ui]
        components = true
    "#,
        )
        .unwrap(),
    );
    let saved = project
        .push_chat(format!("@chat-{}", uuid::Uuid::nil()))
        .unwrap();
    let active = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let entry = |key: &str, agent: &str, kind: &str, title: &str, status: &str| Line {
        key: key.into(),
        agent: agent.into(),
        kind: kind.into(),
        title: title.into(),
        status: status.into(),
        ..Default::default()
    };
    let mut panel = Panel {
        phase: Phase::Running,
        provider: Some(Provider::Codex),
        agent: "Codex".into(),
        can_steer: true,
        timeline: vec![
            entry("request", "", "user", "Check the keyboard flow.", ""),
            entry(
                "plan",
                "",
                "assistant",
                "I’ll compare the focus order with the keyboard tests.",
                "done",
            ),
            entry("order", "Aster", "subagent", "Check focus order", "running"),
            entry("test", "Aster", "command", "cargo test keyboard", "done"),
            entry(
                "labels",
                "Lyra",
                "subagent",
                "Review accessible names",
                "done",
            ),
        ]
        .into(),
        ..Default::default()
    };
    events.try_send(Event::flow(0, panel.clone())).unwrap();
    panel.chat_title = Some("Keyboard navigation".into());
    events.try_send(Event::flow(active, panel.clone())).unwrap();
    events
        .try_send(Event::Workspace {
            briefs: [(saved, "Check the color palette".into())].into(),
            pinned: Default::default(),
        })
        .unwrap();

    let mut desk = None;
    let handle = cx
        .open_window(size(px(1150.), px(810.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, active, 0, tx, rx, window, cx));
            desk = Some(view.clone());
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    let child = format!("thread-agent-{active}-0");
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("chat-thread", saved)).label(),
            Some("Check the color palette")
        );
        // Completing a tool does not mean that its agent has finished.
        let row = window.find(child.clone());
        assert_eq!(row.label(), Some("Aster"));
        assert!(
            row.description()
                .is_some_and(|s| s.contains("Running") && s.contains("Check focus order"))
        );
        window.click(("orchestrator", active), cx);
        assert!(window.try_find("copy-line-plan").is_some());
        assert!(window.try_find("activity-order").is_none());
        assert!(window.try_find("activity-labels").is_none());
    })
    .unwrap();
    // A provider update must not reset the orchestrator-only filter.
    Arc::make_mut(&mut panel.timeline[4]).status = "failed".into();
    events.try_send(Event::flow(active, panel)).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("activity-labels").is_none());
        assert!(
            window
                .find(format!("thread-agent-{active}-1"))
                .description()
                .is_some_and(|s| s.contains("Failed"))
        );
        window.click(child.clone(), cx);
        assert!(window.try_find("activity-test").is_some());
        assert!(window.try_find("activity-labels").is_none());
        assert!(window.try_find("copy-line-plan").is_none());
        window.click(("thread-toggle", active), cx);
        assert!(window.try_find(child.clone()).is_none());
        // Opening the conversation leaves the tree the way it was folded.
        window.click(("chat-thread", active), cx);
        assert!(window.try_find(child.clone()).is_none());
        assert!(window.try_find("copy-line-plan").is_some());
        // Each agent is one row here. Its own work stays behind it.
        assert!(window.try_find("inspect-agent-0").is_some());
        assert!(window.try_find("inspect-agent-1").is_some());
        assert!(window.try_find("activity-test").is_none());
        window.click(("thread-toggle", active), cx);
        assert!(window.try_find(child.clone()).is_some());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/threads.png")
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("chat-thread", saved), cx);
        assert!(window.try_find(child).is_none());
        window.press("ctrl-n", cx);
        // A blank chat has no row yet. New chat itself is the current item.
        assert!(window.try_find(("chat-thread", active + 1)).is_none());
        assert!(desk.as_ref().unwrap().read(cx).blank());
        desk.as_ref()
            .unwrap()
            .update(cx, |desk, cx| desk.jump_to(0, window, cx));
        window.render_frame(cx);
        window.click(("orchestrator", 0usize), cx);
        assert!(window.try_find("activity-test").is_none());
        window.click("thread-agent-0-0", cx);
        assert!(window.try_find("activity-test").is_some());
    })
    .unwrap();
    while let Ok(request) = requests.try_recv() {
        assert!(!matches!(request, Request::Flow(..)));
    }
}
