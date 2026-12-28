//! One keyboard entry point for conversations, projects and commands. Typing
//! filters titles already in memory. It never starts an inactive project's
//! worker or opens its checkout.
use super::*;
use crate::project::source;

const SHOWN: usize = 60;

pub(super) struct Palette {
    input: Entity<InputState>,
    selected: usize,
    scroll: ScrollHandle,
    source: Option<SourceView>,
}

struct SourceView {
    root: PathBuf,
    chat: usize,
    query: String,
    provider: Provider,
    reply: bool,
    cancelled: Arc<AtomicBool>,
    results: source::Results,
    pending: bool,
    message: Option<String>,
}

impl SourceView {
    fn current(&self, desk: &Desk) -> bool {
        desk.index == self.chat
            && desk.loaded
            && !desk.submitting.contains(&self.chat)
            && desk.project.verify_checkout().is_ok()
            && desk
                .project
                .profile
                .as_ref()
                .is_some_and(|p| p.root == self.root)
            && desk.agents.provider(desk.index) == self.provider
            && (desk.has_task() && !desk.agents.edit_brief) == self.reply
    }
}

impl Drop for SourceView {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Clone)]
enum Target {
    Chat(Entry, String),
    Project(Entry),
    Command(Command),
    Source(usize),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    NewChat,
    Component,
    Find,
    Model,
    Usage,
    Rail,
    Folder,
    Profile,
    File,
    Symbol,
    Git,
    Goal,
    Extensions,
}
struct Hit {
    target: Target,
    label: String,
    note: String,
    glyph: IconName,
    status: Option<(&'static str, u32)>,
}

/// Every word must appear in the title or in the project's name.
fn matches(query: &str, title: &str, project: &str) -> bool {
    let (title, project) = (title.to_lowercase(), project.to_lowercase());
    query
        .split_whitespace()
        .all(|word| title.contains(word) || project.contains(word))
}

impl Workspace {
    fn search_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        let query = palette.input.read(cx).value().trim().to_owned();
        let desk = self.current.read(cx);
        let Some(profile) = desk
            .project
            .profile
            .as_ref()
            .filter(|_| query.starts_with(['@', '#']))
        else {
            palette.source = None;
            return;
        };
        let root = profile.root.clone();
        let provider = desk.agents.provider(desk.index);
        let fresh = palette
            .source
            .as_ref()
            .is_none_or(|v| v.pending || !v.current(desk));
        let token = Arc::new(AtomicBool::new(false));
        palette.selected = 0;
        reset_scroll(&palette.scroll);
        palette.source = Some(SourceView {
            root: root.clone(),
            chat: desk.index,
            provider,
            query: query.clone(),
            reply: desk.has_task() && !desk.agents.edit_brief,
            cancelled: token.clone(),
            results: Default::default(),
            pending: true,
            message: None,
        });
        let cache = self.sources.clone();
        let checkout = desk.project.checkout();
        let cancelled = token.clone();
        let pause = cx.background_executor().timer(Duration::from_millis(90));
        let task = cx.background_executor().spawn(async move {
            pause.await;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            if let Some(checkout) = checkout
                && let Err(error) = checkout.verify(&root)
            {
                return Some(Err(error.to_string()));
            }
            Some(
                cache
                    .query(&root, &query, provider, fresh, &cancelled)
                    .map_err(|error| error.to_string()),
            )
        });
        cx.spawn_in(window, async move |host, cx| {
            let Some(result) = task.await else { return };
            let _ = host.update(cx, |host, cx| {
                let Some(palette) = &mut host.palette else {
                    return;
                };
                let Some(view) = &mut palette.source else {
                    return;
                };
                if !Arc::ptr_eq(&view.cancelled, &token)
                    || palette.input.read(cx).value().trim() != view.query
                {
                    return;
                }
                view.pending = false;
                if !view.current(host.current.read(cx)) {
                    view.message = Some("The conversation changed. Search again.".into());
                    cx.notify();
                    return;
                }
                match result {
                    Ok(results) => view.results = results,
                    Err(error) => view.message = Some(format!("Search unavailable · {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn insert_source(
        &mut self,
        index: usize,
        excerpt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.palette.as_mut().and_then(|p| p.source.as_mut()) else {
            return;
        };
        let Some(hit) = view.results.rows.get(index).cloned() else {
            return;
        };
        let desk = self.current.read(cx);
        if view.pending || !view.current(desk) {
            return;
        }
        if !desk.loaded || desk.view_only() || desk.agents.confirm.is_some() {
            view.message = Some("The composer is unavailable. Try again when it is ready.".into());
            view.results.rows.clear();
            cx.notify();
            return;
        }
        view.pending = true;
        view.message = Some("Checking this file…".into());
        let root = view.root.clone();
        let token = view.cancelled.clone();
        let cancelled = token.clone();
        let task = cx.background_executor().spawn(async move {
            hit.insert(&root, excerpt, &cancelled)
                .map_err(|error| error.to_string())
        });
        cx.spawn_in(window, async move |host, cx| {
            let result = task.await;
            let _ = host.update_in(cx, |host, window, cx| {
                let Some(palette) = &mut host.palette else {
                    return;
                };
                let Some(view) = &mut palette.source else {
                    return;
                };
                if !Arc::ptr_eq(&view.cancelled, &token)
                    || palette.input.read(cx).value().trim() != view.query
                {
                    return;
                }
                view.pending = false;
                let desk = host.current.read(cx);
                let result = if !view.current(desk)
                    || !desk.loaded
                    || desk.view_only()
                    || desk.agents.confirm.is_some()
                {
                    Err("The conversation changed. Search again.".into())
                } else {
                    result
                };
                let value = match result {
                    Ok(value) => value,
                    Err(error) => {
                        view.message = Some(error);
                        view.results.rows.clear();
                        cx.notify();
                        return;
                    }
                };
                let reply = view.reply;
                host.close_palette(cx);
                host.current.update(cx, |desk, cx| {
                    desk.finder = None;
                    desk.goal_editor = None;
                    desk.git = None;
                    desk.extensions.close_menu();
                    let field = if reply {
                        &desk.agents.reply
                    } else {
                        &desk.brief
                    };
                    field.update(cx, |field, cx| {
                        // Insert without replacing a selection or clearing undo.
                        // GPUI emits Change so normal draft persistence applies.
                        let before = field.value();
                        let cursor = field.cursor().min(before.len());
                        let prefix =
                            if cursor > 0 && !before[..cursor].ends_with(char::is_whitespace) {
                                " "
                            } else {
                                ""
                            };
                        let suffix = if excerpt || before[cursor..].starts_with(char::is_whitespace)
                        {
                            ""
                        } else {
                            " "
                        };
                        field.insert(format!("{prefix}{value}{suffix}"), window, cx);
                        field.focus(window, cx);
                    });
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    /// The active Desk may be rendering itself, so it is passed in.
    pub(super) fn chats(&self, slot: &Slot, current: &Desk, cx: &App) -> Vec<ThreadLink> {
        match &slot.desk {
            Some(view) if view == &self.current => current.thread_links(true),
            Some(view) => view.read(cx).thread_links(false),
            None => slot
                .saved
                .iter()
                .map(|chat| ThreadLink {
                    index: None,
                    title: chat.title.clone(),
                    slug: chat.slug.clone(),
                    status: None,
                })
                .collect(),
        }
    }

    pub(super) fn load_titles(
        &mut self,
        roots: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roots = roots
            .into_iter()
            .filter(|p| self.loading.insert(p.clone()))
            .collect::<Vec<_>>();
        if roots.is_empty() {
            return;
        }
        let task = cx.background_executor().spawn(async move {
            roots
                .into_iter()
                .map(|root| {
                    let result = projects::saved_chats(&root);
                    (root, result)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |view, cx| {
            let results = task.await;
            let _ = view.update_in(cx, |this, _, cx| {
                for (root, result) in results {
                    this.loading.remove(&root);
                    let Some(slot) = this
                        .slots
                        .iter_mut()
                        .find(|s| s.entry.root == root && s.desk.is_none())
                    else {
                        continue;
                    };
                    match result {
                        Ok(chats) => slot.saved = chats,
                        Err(e) => {
                            this.error = Some(format!(
                                "Could not read chats in {}. {e:#}",
                                slot.entry.name
                            ))
                        }
                    }
                }
                this.repaint(cx);
            });
        })
        .detach();
    }

    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = &self.palette {
            palette
                .input
                .update(cx, |field, cx| field.focus(window, cx));
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search chats and commands, @ files, # symbols")
        });
        cx.subscribe_in(
            &input,
            window,
            |host, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(palette) = &mut host.palette {
                        palette.selected = 0;
                        reset_scroll(&palette.scroll);
                    }
                    host.search_source(window, cx);
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => host.pick_hit(None, *shift, window, cx),
                _ => {}
            },
        )
        .detach();
        input.update(cx, |field, cx| field.focus(window, cx));
        self.palette = Some(Palette {
            input,
            selected: 0,
            scroll: ScrollHandle::new(),
            source: None,
        });
        let roots = self
            .slots
            .iter()
            .filter(|s| s.desk.is_none())
            .map(|s| s.entry.root.clone())
            .collect();
        self.load_titles(roots, window, cx);
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            cx.notify();
        }
    }

    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(cx);
        self.current
            .update(cx, |desk, cx| desk.focus_composer(window, cx));
    }

    fn hits(&self, cx: &App) -> Vec<Hit> {
        let Some(palette) = &self.palette else {
            return Vec::new();
        };
        let query = palette.input.read(cx).value().trim().to_lowercase();
        let current = self.current.read(cx);
        let mut hits = Vec::new();
        if let Some(view) = &palette.source {
            if view.pending || !view.current(current) {
                return hits;
            }
            return view
                .results
                .rows
                .iter()
                .enumerate()
                .map(|(i, hit)| Hit {
                    target: Target::Source(i),
                    label: hit.symbol.clone().unwrap_or_else(|| hit.path.clone()),
                    note: if hit.symbol.is_some() {
                        hit.location()
                    } else {
                        String::new()
                    },
                    glyph: if hit.symbol.is_some() {
                        IconName::Component
                    } else {
                        IconName::FileCode
                    },
                    status: None,
                })
                .collect();
        }
        for slot in &self.slots {
            for chat in self.chats(slot, current, cx) {
                if matches(&query, &chat.title, &slot.entry.name) {
                    hits.push(Hit {
                        target: Target::Chat(slot.entry.clone(), chat.slug),
                        label: chat.title,
                        note: slot.entry.name.clone(),
                        glyph: IconName::MessageSquare,
                        status: chat.status,
                    });
                }
            }
        }
        for slot in &self.slots {
            if !query.is_empty() && matches(&query, &slot.entry.name, "") {
                hits.push(Hit {
                    target: Target::Project(slot.entry.clone()),
                    label: slot.entry.name.clone(),
                    note: "Project".into(),
                    glyph: IconName::Folder,
                    status: None,
                });
            }
        }
        // A project name typed on its own means the project, not its chats.
        if !query.is_empty() {
            hits.sort_by_key(|hit| match &hit.target {
                Target::Project(entry) if entry.name.to_lowercase().starts_with(&query) => 0,
                Target::Chat(..) if matches(&query, &hit.label, "") => 1,
                Target::Chat(..) => 2,
                _ => 3,
            });
        }
        hits.truncate(SHOWN);
        let agents = current.project.profile.is_some();
        for (command, label, keys, glyph, available) in [
            (
                Command::NewChat,
                "New chat",
                "Ctrl N",
                IconName::SquarePen,
                agents,
            ),
            (
                Command::Component,
                "Find a component",
                "Ctrl K",
                IconName::Box,
                current.project.show_components(),
            ),
            (
                Command::Find,
                "Find in conversation",
                "Ctrl F",
                IconName::Search,
                current.has_task(),
            ),
            (
                Command::Model,
                "Choose model",
                "Ctrl M",
                IconName::Brain,
                agents && current.may_choose_model(),
            ),
            (Command::Usage, "Usage", "Ctrl U", IconName::Gauge, agents),
            (
                Command::File,
                "Find a file",
                "@",
                IconName::FileCode,
                agents,
            ),
            (
                Command::Symbol,
                "Find a symbol",
                "#",
                IconName::Component,
                agents,
            ),
            (
                Command::Git,
                "Local changes",
                "Ctrl Shift G",
                IconName::GitBranch,
                agents,
            ),
            (
                Command::Goal,
                "Goal",
                "Ctrl G",
                IconName::ListChecks,
                agents,
            ),
            (
                Command::Extensions,
                "Extensions",
                "",
                IconName::Wrench,
                agents,
            ),
            (
                Command::Rail,
                "Toggle sidebar",
                "Ctrl B",
                IconName::PanelLeft,
                true,
            ),
            (
                Command::Folder,
                "Open Git folder…",
                "Ctrl O",
                IconName::Folder,
                true,
            ),
            (
                Command::Profile,
                "Open trusted profile…",
                "",
                IconName::FileCode,
                true,
            ),
        ] {
            if available && matches(&query, label, "") {
                hits.push(Hit {
                    target: Target::Command(command),
                    label: label.into(),
                    note: keys.into(),
                    glyph,
                    status: None,
                });
            }
        }
        hits
    }

    fn pick_hit(
        &mut self,
        at: Option<usize>,
        excerpt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(palette) = &self.palette else {
            return;
        };
        let at = at.unwrap_or(palette.selected);
        let Some(hit) = self.hits(cx).into_iter().nth(at) else {
            return;
        };
        match hit.target {
            Target::Source(i) => return self.insert_source(i, excerpt, window, cx),
            Target::Command(command @ (Command::File | Command::Symbol)) => {
                let scope = if command == Command::File { "@" } else { "#" };
                palette.input.update(cx, |field, cx| {
                    field.set_value(scope, window, cx);
                    field.focus(window, cx);
                });
                self.search_source(window, cx);
                cx.notify();
                return;
            }
            _ => {}
        }
        self.dismiss_palette(window, cx);
        let command = match hit.target {
            Target::Chat(entry, slug) => {
                return self.open(Source::Known(entry), Some(slug), window, cx);
            }
            Target::Project(entry) => return self.open(Source::Known(entry), None, window, cx),
            Target::Command(command) => command,
            Target::Source(_) => return,
        };
        match command {
            Command::Folder => return self.pick(false, window, cx),
            Command::Profile => return self.pick(true, window, cx),
            _ => {}
        }
        self.current.update(cx, |desk, cx| match command {
            Command::NewChat => desk.new_chat(window, cx),
            Command::Component => desk.find_component(window, cx),
            Command::Find => desk.open_search(window, cx),
            Command::Model => desk.toggle_models(window, cx),
            Command::Usage => desk.toggle_usage(window, cx),
            Command::Rail => desk.rail(window, cx),
            Command::Git => desk.open_git(window, cx),
            Command::Goal => desk.open_goal(window, cx),
            Command::Extensions => desk.open_extensions(window, cx),
            Command::Folder | Command::Profile | Command::File | Command::Symbol => {}
        });
    }

    pub(super) fn palette_view(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let hits = self.hits(cx);
        let selected = palette.selected.min(hits.len().saturating_sub(1));
        let count = hits.len();
        let reading = !self.loading.is_empty();
        let size = chrome::content_size(window);
        let top = (f32::from(size.height) * 0.15).min(88.);
        let mut list = column()
            .id("palette-results")
            .track_scroll(&palette.scroll)
            .max_h(px((f32::from(size.height) - top - 138.).clamp(72., 380.)))
            .overflow_y_scroll()
            .p_1();
        for (ix, hit) in hits.into_iter().enumerate() {
            let command = matches!(hit.target, Target::Command(_));
            list = list.child(
                item(format!("palette-{ix}"), hit.label.clone(), ix == selected)
                    .aria_description(hit.note.clone())
                    .test_support()
                    .h(px(32.))
                    .when(ix == selected, |r| r.text_color(rgb(INK)))
                    .child(icon(hit.glyph, 14., MUTED))
                    .child(div().min_w_0().flex_1().truncate().child(hit.label))
                    .children(Desk::signal(hit.status))
                    .child(
                        text(hit.note, META, MUTED)
                            .flex_shrink_0()
                            .max_w(px(180.))
                            .truncate()
                            .when(!command, |t| t.pl_2()),
                    )
                    .on_click(cx.listener(move |host, _, window, cx| {
                        host.pick_hit(Some(ix), false, window, cx)
                    })),
            );
        }
        if count == 0 {
            list = list.child(
                caption(if let Some(search) = &palette.source {
                    search.message.clone().unwrap_or_else(|| {
                        if search.pending {
                            "Searching this project…".into()
                        } else {
                            "No matching source".into()
                        }
                    })
                } else if reading {
                    "Reading saved chats".into()
                } else {
                    "No results".into()
                })
                .px_2()
                .h(px(32.))
                .line_height(px(32.)),
            );
        }
        let width = (f32::from(size.width) - 64.).min(560.);
        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(top))
                .occlude()
                .font_family(SANS)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|host, _, window, cx| host.dismiss_palette(window, cx)),
                )
                .capture_key_down(cx.listener(move |host, event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    let Some(palette) = &mut host.palette else {
                        return;
                    };
                    match key.key.as_str() {
                        "escape" => host.dismiss_palette(window, cx),
                        "p" if key.modifiers.control => host.dismiss_palette(window, cx),
                        "down" | "tab" if !key.modifiers.shift && count > 0 => {
                            palette.selected = (selected + 1) % count;
                            palette.scroll.scroll_to_item(palette.selected);
                        }
                        "up" | "tab" if count > 0 => {
                            palette.selected = (selected + count - 1) % count;
                            palette.scroll.scroll_to_item(palette.selected);
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    surface()
                        .id("palette")
                        .test_support()
                        .role(Role::Dialog)
                        .aria_label("Search")
                        .w(px(width))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .h(px(44.))
                                .px_3()
                                .gap_2()
                                .border_b_1()
                                .border_color(rgb(LINE))
                                .child(icon(IconName::Search, 15., MUTED))
                                .child(
                                    div().min_w_0().flex_1().child(
                                        Input::new(&palette.input)
                                            .appearance(false)
                                            .text_size(px(READ))
                                            .px_0()
                                            .id("project-filter")
                                            .aria_label("Search chats, projects, commands, files and symbols"),
                                    ),
                                ),
                        )
                        .child(list)
                        .when_some(palette.source.as_ref(), |panel, view| {
                            let selected = view.results.rows.get(selected);
                            let guides = selected.map(|hit| hit.guides.join(" · ")).unwrap_or_default();
                            panel.child(column().border_t_1().border_color(rgb(LINE)).gap_1().px_3().py_2()
                                .when(!guides.is_empty(), |row| row.child(
                                    caption(format!("Guidance · {guides}")).truncate()
                                ))
                                .child(row().gap_3()
                                    .child(caption(if view.results.limited {"Partial results"} else {"This project"}).flex_1())
                                    .child(caption("Enter adds path"))
                                    .child(caption("Shift Enter adds excerpt"))))
                        }),
                )
                .into_any_element(),
        )
    }
}

impl Desk {
    pub(in crate::ui) fn project_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke;
        if key.key != "p" || !key.modifiers.control || key.modifiers.shift || self.space.is_none() {
            return false;
        }
        self.extensions.close_menu();
        self.with_space(window, cx, |host, window, cx| host.open_palette(window, cx));
        true
    }

    pub(in crate::ui) fn find_component(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_catalog(true, cx);
        self.show_rail(true, cx);
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn words_can_match_both_the_project_and_conversation() {
    let found = |query: &str| {
        ["Onboarding flow", "Keyboard focus"]
            .into_iter()
            .filter(|title| matches(query, title, "Design studio"))
            .collect::<Vec<_>>()
    };
    assert_eq!(found("studio").len(), 2);
    assert_eq!(found("focus design key"), ["Keyboard focus"]);
    assert!(found("studio billing").is_empty());
    assert_eq!(found("").len(), 2);
}

#[cfg(all(test, feature = "ui-tests"))]
#[::core::prelude::v1::test]
fn filter_opens_another_projects_thread_and_new_chat_stays_local() {
    use gpui::test::TestWindowExt;
    let temp = tempfile::tempdir().unwrap();
    for (name, function) in [("Studio", "OpenStudio"), ("Atlas", "OpenAtlas")] {
        let root = temp.path().join(name);
        std::fs::create_dir(&root).unwrap();
        crate::tests::init(&root).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/commands.ts"),
            format!("// Actions\nexport function {function}() {{}}\n"),
        )
        .unwrap();
        std::fs::write(root.join("AGENTS.md"), "Local development guidelines").unwrap();
    }
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let mut workspace = None;
    let mut requests = Vec::new();
    let mut senders = Vec::new();
    let handle = cx
        .open_window(size(px(1040.), px(560.)), |window, cx| {
            let slots = ["Studio", "Atlas"].map(|name| {
                let mut project = Project::demo();
                project.items.clear();
                let root = temp.path().join(name);
                project.profile = Some(crate::project::Profile {
                    name: name.into(),
                    root: root.clone(),
                    ..Default::default()
                });
                let i = project
                    .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
                    .unwrap();
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                requests.push(rx);
                let (sender, events) = async_channel::unbounded();
                sender
                    .try_send(Event::Workspace {
                        briefs: [(i, "Check keyboard navigation".into())].into(),
                        pinned: Default::default(),
                    })
                    .unwrap();
                senders.push(sender);
                let desk = cx.new(|cx| Desk::new(project, i, 0, tx, events, window, cx));
                Slot {
                    entry: Entry {
                        checkout: None,
                        root,
                        name: name.into(),
                        profile: None,
                    },
                    open: name == "Studio",
                    desk: Some(desk),
                    saved: Vec::new(),
                }
            });
            let host = cx.new(|cx| {
                let mut host = Workspace::new(
                    slots[0].desk.clone().unwrap(),
                    None,
                    Default::default(),
                    true,
                    window,
                    cx,
                );
                let space = cx.weak_entity();
                slots[1].desk.as_ref().unwrap().update(cx, |desk, _| {
                    desk.front = false;
                    desk.space = Some(space);
                });
                host.slots = slots.into_iter().collect();
                host
            });
            workspace = Some(host.clone());
            cx.new(|cx| gpui::base::Root::new(host, window, cx))
        })
        .unwrap();
    let host = workspace.unwrap();
    let frame = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
            .unwrap();
    };
    frame(&mut cx);
    // Both projects have src/commands.ts. Only the active one contributes
    // declarations and guidance. Insertion must not submit or clear a draft.
    cx.update_window(handle.into(), |_, w, cx| w.click("find-project", cx))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| w.input("#open", cx))
        .unwrap();
    frame(&mut cx);
    cx.advance_clock(Duration::from_millis(150));
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, _| {
        assert_eq!(w.find("palette-0").label(), Some("OpenStudio"));
        assert_eq!(w.find("palette-0").description(), Some("src/commands.ts:2"));
        assert!(w.try_find("palette-1").is_none());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-source.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| w.press("enter", cx))
        .unwrap();
    frame(&mut cx);
    cx.update(|cx| {
        let current = host.read(cx).current.read(cx);
        let text = current.brief.read(cx).value();
        assert!(text.contains("Check keyboard navigation") && text.contains("src/commands.ts:2"));
        assert!(!text.contains("Local development guidelines"));
        assert_eq!(current.briefs[&current.index], text.to_string());
    });
    cx.update_window(handle.into(), |_, w, cx| w.click("find-project", cx))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| w.input("atlas key", cx))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        assert_eq!(
            w.find("palette-0").label(),
            Some("Check keyboard navigation")
        );
        assert_eq!(w.find("palette-0").description(), Some("Atlas"));
        assert!(w.try_find("palette-1").is_none());
        w.press("enter", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        assert_eq!(host.read(cx).current.read(cx).project.name(), "Atlas");
        assert!(w.try_find("project-filter").is_none());
        w.click("new-project-chat-0", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.update(|cx| {
        let host = host.read(cx);
        let current = host.current.read(cx);
        assert_eq!(current.project.name(), "Studio");
        assert_eq!(current.index, 1);
        assert_eq!(
            host.slots[1]
                .desk
                .as_ref()
                .unwrap()
                .read(cx)
                .project
                .items
                .len(),
            1
        );
    });
    let sent = requests
        .iter_mut()
        .map(|rx| {
            let mut count = 0;
            while let Ok(request) = rx.try_recv() {
                assert!(!matches!(request, Request::Flow(..)));
                count += usize::from(matches!(request, Request::AddChat(..)));
            }
            count
        })
        .collect::<Vec<_>>();
    assert_eq!(sent, [1, 0]);
}
