//! A project owns its own controller, journal, editors and worker. Switching
//! swaps the rendered view. Background work stays attached to its project.
use super::threads::{ThreadLink, thread_item};
use super::*;
use gpui::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
#[path = "project_search.rs"]
mod project_search;
#[cfg(all(test, feature = "ui-tests"))]
#[path = "workspace_tests.rs"]
mod tests;
use crate::{
    engine::Engine,
    projects::{self, Entry, SavedChat},
    worker,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc, thread::JoinHandle};

pub(super) type Workers = Rc<RefCell<Vec<(Handle, JoinHandle<()>)>>>;

/// Signal all projects before waiting for any individual job to wind down.
/// The primary worker is joined by main alongside the other launch modes.
pub(super) fn shutdown(primary: &Handle, workers: &Workers) -> anyhow::Result<()> {
    let _ = primary.send(Request::Quit);
    let extra = workers.take();
    for (tx, _) in &extra {
        let _ = tx.send(Request::Quit);
    }
    let mut ok = true;
    for (_, worker) in extra {
        ok &= worker.join().is_ok();
    }
    anyhow::ensure!(ok, "A project worker exited unexpectedly");
    Ok(())
}

pub(super) struct Workspace {
    pub(super) current: Entity<Desk>,
    slots: Vec<Slot>,
    workers: Workers,
    palette: Option<project_search::Palette>,
    sources: Arc<crate::project::source::Cache>,
    loading: HashSet<PathBuf>,
    serial: u64,
    busy: bool,
    error: Option<String>,
    persist: bool,
}
struct Slot {
    entry: Entry,
    open: bool,
    desk: Option<Entity<Desk>>,
    saved: Vec<SavedChat>,
}

enum Source {
    Known(Entry),
    Folder(PathBuf),
    Profile(PathBuf),
}

impl Workspace {
    pub(super) fn new(
        current: Entity<Desk>,
        entry: Option<Entry>,
        workers: Workers,
        smoke: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut slots = Vec::new();
        let mut error = None;
        if let Some(first) = entry {
            slots.push(Slot {
                entry: first.clone(),
                open: true,
                desk: Some(current.clone()),
                saved: Vec::new(),
            });
            match projects::list() {
                Ok(list) => {
                    for other in list.into_iter().filter(|e| e.root != first.root) {
                        slots.push(Slot {
                            open: false,
                            entry: other,
                            desk: None,
                            saved: Vec::new(),
                        });
                    }
                }
                Err(e) => error = Some(format!("Project list: {e:#}")),
            }
        }
        if let Some(slot) = slots.first() {
            Self::remember(slot.entry.clone(), window, cx);
        }
        let space = cx.weak_entity();
        current.update(cx, |desk, cx| {
            desk.space = Some(space);
            if !smoke {
                desk.watch_catalog(window, cx);
            }
        });
        let mut host = Self {
            current,
            slots,
            workers,
            palette: None,
            sources: Default::default(),
            loading: HashSet::new(),
            serial: 0,
            busy: false,
            error,
            persist: !smoke,
        };
        host.unfold(window, cx);
        host
    }

    /// A project with an open Desk and one that only has saved titles.
    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn stage(&mut self, first: Entry, second: Entry, titles: [&str; 2]) {
        self.slots = vec![
            Slot {
                entry: first,
                open: true,
                desk: Some(self.current.clone()),
                saved: Vec::new(),
            },
            Slot {
                entry: second,
                open: true,
                desk: None,
                saved: titles
                    .iter()
                    .map(|title| projects::SavedChat {
                        slug: format!("@chat-{}", uuid::Uuid::new_v4()),
                        title: (*title).to_owned(),
                    })
                    .collect(),
            },
        ];
    }
    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn stage_loaded(&mut self, first: Entry, second: Entry, desk: Entity<Desk>) {
        self.stage(first, second, ["", ""]);
        self.slots[1].desk = Some(desk);
        self.slots[1].saved.clear();
    }
    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn searching(&self) -> bool {
        self.palette.is_some()
    }

    /// The order of recent projects is written behind the interface.
    fn remember(entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx
            .background_executor()
            .spawn(async move { projects::remember(&entry) });
        cx.spawn_in(window, async move |view, cx| {
            if let Err(e) = task.await {
                let _ = view.update(cx, |this, cx| {
                    this.error = Some(format!("Project list: {e:#}"));
                    this.repaint(cx);
                });
            }
        })
        .detach();
    }

    /// Projects, their chats and their state. Never the open conversation.
    fn repaint(&self, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            cx.notify();
        }
        self.current
            .update(cx, |desk, cx| desk.refresh(Region::Rail, cx));
    }

    fn toggle(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.slots.iter_mut().find(|s| s.entry.root == root) else {
            return;
        };
        slot.open = !slot.open;
        Desk::fold(root.clone(), !slot.open, cx);
        if slot.open && slot.desk.is_none() {
            self.load_titles(vec![root], window, cx);
        }
        self.repaint(cx);
    }

    /// Reopen what was open last time and read those titles in the background.
    fn unfold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut roots = Vec::new();
        for slot in &mut self.slots {
            slot.open = !Desk::folded(&slot.entry.root, cx);
            if slot.open && slot.desk.is_none() {
                roots.push(slot.entry.root.clone());
            }
        }
        self.load_titles(roots, window, cx);
    }

    fn forget(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        // Keep open controllers and their stop/approval controls reachable.
        if self
            .slots
            .iter()
            .any(|s| s.entry.root == root && s.desk.is_none())
        {
            match projects::forget(&root) {
                Ok(()) => self.slots.retain(|s| s.entry.root != root),
                Err(e) => self.error = Some(format!("{e:#}")),
            }
            self.repaint(cx);
        }
    }

    fn create_chat(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        // A newly attached project already opens in an empty conversation.
        let loaded = self
            .slots
            .iter()
            .find(|slot| slot.entry.root == entry.root)
            .and_then(|slot| slot.desk.clone());
        self.open(Source::Known(entry), None, window, cx);
        if loaded.as_ref() == Some(&self.current)
            && self.current.read(cx).project.verify_checkout().is_ok()
        {
            self.current.update(cx, |desk, cx| {
                desk.finder = None;
                desk.new_chat(window, cx);
            });
        }
    }

    fn pick(&mut self, profile: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(cx);
        self.error = None;
        self.repaint(cx);
        let chooser = cx.prompt_for_paths(PathPromptOptions {
            files: profile,
            directories: !profile,
            multiple: false,
            prompt: Some(
                if profile {
                    "Open trusted Mark profile"
                } else {
                    "Add Git project"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = chooser.await;
            let _ = view.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        let source = if profile { Source::Profile(path) } else { Source::Folder(path) };
                        this.open(source, None, window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    this.error = Some("The file picker could not open. Use ./run --project PATH or --profile FILE.".into());
                    this.repaint(cx);
                }
            });
        }).detach();
    }

    fn open(
        &mut self,
        source: Source,
        slug: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(cx);
        self.error = None;
        self.serial += 1;
        self.busy = false;
        let serial = self.serial;
        let source = match source {
            Source::Folder(path) => {
                let root = path.canonicalize().unwrap_or(path);
                match self.slots.iter().find(|s| s.entry.root == root) {
                    Some(slot) => Source::Known(slot.entry.clone()),
                    None => Source::Folder(root),
                }
            }
            s => s,
        };
        if let Source::Known(entry) = &source
            && self
                .slots
                .iter()
                .any(|s| s.entry.root == entry.root && s.desk.is_some())
        {
            self.select(&entry.root, slug, window, cx);
            return;
        }
        self.busy = true;
        self.repaint(cx);
        let task = cx.background_executor().spawn(async move {
            let (mut project, file) = match source {
                Source::Known(e) => (e.open()?, e.profile),
                Source::Folder(path) => match projects::default_profile(&path) {
                    Some(file) => (Project::load(&file)?, Some(file)),
                    None => (Project::folder(&path)?, None),
                },
                Source::Profile(file) => (Project::load(&file)?, Some(file)),
            };
            let entry = Entry::from_project(&project, file)?;
            Engine::restore_chats(&mut project)?;
            Ok::<_, anyhow::Error>((entry, project))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.serial != serial {
                    return;
                }
                this.busy = false;
                if let Err(e) = result
                    .and_then(|(entry, project)| this.attach(entry, project, slug, window, cx))
                {
                    this.error = Some(format!("{e:#}"));
                }
                this.repaint(cx);
            });
        })
        .detach();
    }

    fn attach(
        &mut self,
        entry: Entry,
        mut project: Project,
        slug: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        if let Some(open) = self
            .slots
            .iter()
            .find(|s| s.entry.root == entry.root && s.desk.is_some())
        {
            if open.entry.profile != entry.profile {
                anyhow::bail!(
                    "This folder is already open with different settings. Reopen Mark with the chosen profile."
                );
            }
            self.select(&entry.root, slug, window, cx);
            return Ok(());
        }
        let index = if let Some(key) = &slug {
            project
                .items
                .iter()
                .position(|it| it.is_chat() && &it.slug == key)
                .ok_or_else(|| anyhow::anyhow!("This conversation is no longer available"))?
        } else {
            project.push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))?
        };
        let (tx, rx, thread) = worker::start(project.clone(), false, None)?;
        self.workers.borrow_mut().push((tx.clone(), thread));
        let space = cx.weak_entity();
        let desk = cx.new(|cx| {
            let mut desk = Desk::new(project, index, 0, tx, rx, window, cx);
            desk.space = Some(space);
            desk.watch_catalog(window, cx);
            desk
        });
        let root = entry.root.clone();
        let slot = Slot {
            entry,
            open: true,
            desk: Some(desk),
            saved: Vec::new(),
        };
        if let Some(current) = self.slots.iter_mut().find(|s| s.entry.root == root) {
            *current = slot;
        } else {
            self.slots.insert(0, slot);
        }
        self.select(&root, None, window, cx);
        Ok(())
    }

    fn select(
        &mut self,
        root: &std::path::Path,
        slug: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(cx);
        let Some(slot) = self.slots.iter_mut().find(|s| s.entry.root == root) else {
            return;
        };
        let Some(next) = slot.desk.clone() else {
            return;
        };
        // Keep access to Stop and Deny on the original controller. Never
        // remember the old profile or create work against a replacement.
        let current_checkout = next.read(cx).project.verify_checkout().is_ok();
        if !current_checkout {
            self.error = Some("Showing the previous checkout. Stop active work and restart Mark to load this folder.".into());
        }
        slot.open = true;
        if self.persist && current_checkout {
            Self::remember(slot.entry.clone(), window, cx);
        }
        self.current.update(cx, |desk, _| {
            desk.front = false;
            desk.designs.close();
            desk.extensions = Default::default();
            desk.agents.confirm = None;
            desk.models.open = false;
            desk.usage_open = false;
            desk.meter_open = false;
            desk.renaming = None;
        });
        self.current = next;
        self.current.update(cx, |desk, cx| {
            desk.front = true;
            desk.agents.thread.changed();
            window.set_window_title(&format!("Mark  ·  {}", desk.project.name()));
            if let Some(slug) = slug
                && let Some(i) = desk
                    .project
                    .items
                    .iter()
                    .position(|it| it.slug == slug && it.is_chat())
            {
                desk.finder = None;
                desk.jump_to(i, window, cx);
            }
            if desk.is_chat() {
                desk.focus_composer(window, cx);
            } else {
                desk.focus.focus(window, cx);
            }
            if self.persist && current_checkout {
                desk.refresh_catalog(false, window, cx);
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .child(self.current.clone())
            .children(self.palette_view(window, cx))
    }
}

impl Desk {
    // Defer switches until GPUI releases the originating Desk's mutable borrow.
    fn with_space(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some(weak) = self.space.clone() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |host, cx| f(host, window, cx));
        });
    }

    pub(super) fn add_project(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_space(window, cx, |host, window, cx| host.pick(false, window, cx));
    }

    pub(super) fn notify_background(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.front {
            self.with_space(window, cx, |host, _, cx| host.repaint(cx));
        }
    }
    pub(super) fn expand_active(&self, window: &Window, cx: &mut Context<Self>) {
        self.with_space(window, cx, |host, _, cx| {
            if let Some(slot) = host
                .slots
                .iter_mut()
                .find(|s| s.desk.as_ref() == Some(&host.current))
                && !slot.open
            {
                slot.open = true;
                Self::fold(slot.entry.root.clone(), false, cx);
                host.repaint(cx);
            }
        });
    }
}

impl Desk {
    pub(super) fn project_rail(
        &self,
        catalog: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let host = self.space.as_ref().and_then(|w| w.upgrade());
        let manager = host.as_ref().map(|h| h.read(cx));
        let profile = self.project.profile.is_some();
        let height = f32::from(chrome::content_size(window).height);
        let mut rail = column().w_full().min_h_0().px_2().pt_1();
        rail = if catalog {
            // The project tree scrolls independently from the catalog. Keep
            // room for the catalog controls even on a short laptop screen.
            self.split_height(rail, height, cx)
        } else {
            rail.flex_1()
        };
        if profile {
            rail = rail.child(
                sidebar::command("new-chat", IconName::SquarePen, "New chat", "Ctrl N")
                    .when(self.blank(), |r| r.bg(rgb(SELECTED)))
                    .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx)))
                    .test_support(),
            );
        }
        if manager.is_some() {
            rail = rail.child(
                sidebar::command("find-project", IconName::Search, "Search", "Ctrl P")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.extensions.close_menu();
                        this.with_space(window, cx, |host, window, cx| {
                            host.open_palette(window, cx)
                        });
                    }))
                    .test_support(),
            );
        }
        let desk = cx.weak_entity();
        rail = rail.child(
            sidebar::section("Projects")
                .group("projects")
                .mt_2()
                .child(div().flex_1())
                .when(manager.is_some_and(|h| h.busy), |r| {
                    r.child(caption("Opening").mr_1())
                })
                .when(manager.is_some(), |r| {
                    r.child(revealed(
                        "projects",
                        tool("add-project", IconName::Plus, "Add project  Ctrl O").dropdown_menu(
                            move |menu, _, _| {
                                menu.item(
                                    chrome::menu_item(
                                        "Open Git folder…",
                                        &desk,
                                        |this, w, cx| this.add_project(w, cx),
                                    )
                                    .icon(IconName::Folder),
                                )
                                .item(
                                    chrome::menu_item(
                                        "Open trusted profile…",
                                        &desk,
                                        |this, w, cx| {
                                            this.with_space(w, cx, |host, w, cx| {
                                                host.pick(true, w, cx)
                                            })
                                        },
                                    )
                                    .icon(IconName::FileCode),
                                )
                            },
                        ),
                    ))
                }),
        );
        let mut tree = column().w_full().gap(px(1.)).pb_2();
        if let Some(msg) = manager.and_then(|m| m.error.as_ref()) {
            tree = tree.child(
                row()
                    .items_start()
                    .flex_shrink_0()
                    .pl_2()
                    .pb_1()
                    .child(
                        text(msg.chars().take(144).collect::<String>(), META, WARN)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        tool("close-project-error", IconName::X, "Dismiss").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.with_space(window, cx, |host, _, cx| {
                                    host.error = None;
                                    host.repaint(cx)
                                })
                            },
                        )),
                    ),
            );
        }
        if let Some(manager) = manager
            && !manager.slots.is_empty()
        {
            for (ix, slot) in manager.slots.iter().enumerate() {
                let active = slot.desk.as_ref() == Some(&manager.current);
                tree = tree.child(self.project_row(ix, slot, active, cx));
                if !slot.open {
                    continue;
                }
                let chats = manager.chats(slot, self, cx);
                if chats.is_empty() {
                    // An empty project explains itself through its New chat action.
                    if manager.loading.contains(&slot.entry.root) && slot.saved.is_empty() {
                        continue;
                    }
                    tree = tree.child(
                        text("No chats", META, FAINT)
                            .pl(px(28.))
                            .h(px(24.))
                            .line_height(px(24.)),
                    );
                } else if active {
                    tree = tree.child(self.thread_rows(chats, cx));
                } else {
                    for (j, chat) in chats.into_iter().enumerate() {
                        tree = tree.child(self.saved_row(ix, j, &slot.entry, chat, cx));
                    }
                }
            }
        } else if profile {
            let name = self.project.name().to_owned();
            tree = tree
                .child(
                    row()
                        .px_2()
                        .h(px(ROW))
                        .flex_shrink_0()
                        .child(icon(IconName::Folder, 14., MUTED))
                        .child(text(name, UI, INK).min_w_0().truncate()),
                )
                .child(self.thread_rows(self.thread_links(true), cx));
        }
        let scroll = &cx.global::<layout::Layout>().tree;
        rail.child(
            div()
                .relative()
                .flex()
                .flex_col()
                .min_h_0()
                .when(!catalog, |r| r.flex_1())
                .child(
                    div()
                        .id("project-threads")
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .child(tree),
                )
                .vertical_scrollbar(scroll),
        )
    }

    fn project_row(&self, ix: usize, slot: &Slot, active: bool, cx: &Context<Self>) -> Div {
        let entry = slot.entry.clone();
        let root = entry.root.clone();
        let open = slot.open;
        let mut hint = root.display().to_string();
        let status = if !active {
            slot.desk
                .as_ref()
                .and_then(|view| project_status(view.read(cx)))
        } else if !open {
            project_status(self)
        } else {
            None
        };
        if let Some((note, _)) = status {
            hint.push_str(&format!("\n{note}"));
        }
        let group = SharedString::from(format!("project-{ix}"));
        let chat_entry = entry.clone();
        let menu_entry = entry.clone();
        let loaded = slot.desk.is_some();
        let desk = cx.weak_entity();
        let menu_desk = desk.clone();
        let more = entry.clone();
        div()
            .relative()
            .group(group.clone())
            .child(
                item(("project", ix), entry.name.clone(), false)
                    .aria_selected(active)
                    .aria_description(hint.clone())
                    .pl(px(28.))
                    .pr(px(56.))
                    .text_color(rgb(if active { INK } else { BODY }))
                    .test_support()
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(active, |t| t.font_weight(FontWeight::MEDIUM))
                            .child(entry.name.clone()),
                    )
                    .when_some(status, |r, (_, color)| r.child(dot(color)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let entry = entry.clone();
                        this.with_space(window, cx, move |host, window, cx| {
                            host.open(Source::Known(entry), None, window, cx)
                        });
                    }))
                    .context_menu(move |menu, _, _| project_menu(menu, &desk, &menu_entry, loaded)),
            )
            .child(
                // The folder turns into its disclosure under the pointer.
                row()
                    .id(format!("fold-project-{ix}"))
                    .role(Role::Button)
                    .aria_label(if open {
                        "Collapse project"
                    } else {
                        "Expand project"
                    })
                    .aria_expanded(open)
                    .test_support()
                    .absolute()
                    .top(px(4.))
                    .left(px(5.))
                    .size(px(20.))
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|r| r.bg(rgb(0x363636)))
                    .child(
                        icon(IconName::Folder, 14., MUTED)
                            .group_hover(group.clone(), |s| s.opacity(0.)),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            .child(icon(
                                if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                13.,
                                BODY,
                            )),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let root = root.clone();
                        this.with_space(window, cx, move |host, window, cx| {
                            host.toggle(root, window, cx)
                        });
                    })),
            )
            .child(
                revealed(
                    group,
                    row()
                        .gap(px(2.))
                        .child(
                            tool(
                                format!("project-menu-{ix}"),
                                IconName::Ellipsis,
                                "Project actions",
                            )
                            .dropdown_menu(move |menu, _, _| {
                                project_menu(menu, &menu_desk, &more, loaded)
                            }),
                        )
                        .child(
                            tool(
                                format!("new-project-chat-{ix}"),
                                IconName::SquarePen,
                                format!("New chat in {}", chat_entry.name),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let entry = chat_entry.clone();
                                    this.with_space(window, cx, move |host, window, cx| {
                                        host.create_chat(entry, window, cx)
                                    });
                                },
                            )),
                        ),
                )
                .absolute()
                .top(px(2.))
                .right(px(3.)),
            )
    }

    fn saved_row(
        &self,
        ix: usize,
        j: usize,
        entry: &Entry,
        chat: ThreadLink,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let entry = entry.clone();
        let hint = chat.status.map_or_else(
            || chat.title.clone(),
            |(state, _)| format!("{} · {state}", chat.title),
        );
        thread_item(format!("saved-{ix}-{j}"), &chat.title, false)
            .test_support()
            .aria_description(hint.clone())
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .children(Self::signal(chat.status))
            .on_click(cx.listener(move |this, _, window, cx| {
                let entry = entry.clone();
                let slug = chat.slug.clone();
                this.with_space(window, cx, move |host, window, cx| {
                    host.open(Source::Known(entry), Some(slug), window, cx)
                });
            }))
    }
}

fn project_menu(
    menu: PopupMenu,
    desk: &WeakEntity<Desk>,
    entry: &Entry,
    loaded: bool,
) -> PopupMenu {
    let (chat, root) = (entry.clone(), entry.root.clone());
    let path = root.display().to_string();
    menu.min_w(px(196.))
        .item(
            chrome::menu_item("New chat", desk, move |this, window, cx| {
                let entry = chat.clone();
                this.with_space(window, cx, move |host, window, cx| {
                    host.create_chat(entry, window, cx)
                })
            })
            .icon(IconName::SquarePen),
        )
        .item(
            PopupMenuItem::new("Copy path")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                }),
        )
        .separator()
        // An open project owns running work, so it leaves the list next time.
        .item(
            chrome::menu_item(
                if loaded {
                    "Remove (open project)"
                } else {
                    "Remove from list"
                },
                desk,
                move |this, window, cx| {
                    let root = root.clone();
                    this.with_space(window, cx, move |host, _, cx| host.forget(root, cx))
                },
            )
            .icon(IconName::X)
            .disabled(loaded),
        )
}

fn project_status(desk: &Desk) -> Option<(&'static str, u32)> {
    let panels = &desk.agents.panels;
    if panels.values().any(|p| p.approval.is_some()) {
        Some(("Approval needed", AMBER))
    } else if panels.values().any(|p| {
        p.needs_check || matches!(p.phase, Phase::Conflict | Phase::Failed | Phase::Paused)
    }) {
        Some(("Needs attention", AMBER))
    } else if panels.values().any(|p| {
        matches!(
            p.phase,
            Phase::Running | Phase::Queued | Phase::Checking | Phase::Applying
        )
    }) {
        Some(("Work in progress", FOCUS))
    } else {
        None
    }
}
