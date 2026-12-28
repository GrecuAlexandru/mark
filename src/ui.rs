use crate::{
    flow::{Action, Panel, Phase},
    harness::Provider,
    history::Entry,
    project::Project,
    worker::{Event, Events, Handle, Request},
};
mod accounts;
mod agent;
mod brand;
mod captures;
mod catalog;
mod chat;
mod chrome;
mod composer;
mod designs;
mod draft;
mod extensions;
mod find;
mod git;
mod goals;
mod insights;
mod layout;
mod models;
mod pane;
mod pictures;
mod review;
mod sidebar;
mod theme;
mod threads;
mod tray;
mod uploads;
mod workspace;
use agent::AgentUi;
use brand::logo;
use gpui::assets::IconName;
use gpui::{
    component::{
        Disableable, Icon, Sizable, Theme, ThemeMode,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use pane::{Region, filled};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use theme::*;

fn reset_scroll(s: &ScrollHandle) {
    s.set_offset(point(px(0.), px(0.)));
}

pub fn launch(
    project: Project,
    index: usize,
    base: usize,
    tx: Handle,
    rx: Events,
    smoke: bool,
    entry: Option<crate::projects::Entry>,
) -> anyhow::Result<()> {
    let extra: workspace::Workers = Default::default();
    let workers = extra.clone();
    let primary = tx.clone();
    let opened = Arc::new(AtomicBool::new(false));
    let flag = opened.clone();
    gpui::application()
        .with_assets(crate::icons::MarkAssets)
        .run(move |cx| {
            gpui::init(cx);
            cx.set_app_identity(brand::ID, "Mark");
            configure(cx);
            if !smoke {
                insights::enable(cx);
                layout::restore(cx);
                models::restore(cx);
            }
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            let bounds = Bounds::centered(None, size(px(1140.), px(770.)), cx);
            let window = gpui::open_window(
                WindowOptions {
                    // Only the area outside the frame is transparent for resize edges.
                    window_background: WindowBackgroundAppearance::Transparent,
                    window_decorations: Some(WindowDecorations::Client),
                    titlebar: None,
                    app_owns_titlebar_drag: true,
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(840.), px(580.))),
                    app_id: Some(brand::ID.into()),
                    icon: Some(Arc::new(brand::raster(128))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    window.set_window_title(&format!("Mark  ·  {}", project.name()));
                    let desk = cx.new(|cx| Desk::new(project, index, base, tx, rx, window, cx));
                    cx.new(|cx| workspace::Workspace::new(desk, entry, workers, smoke, window, cx))
                },
            );
            cx.spawn(async move |cx| match window.await {
                Err(e) => {
                    eprintln!("Opening Mark: {e:#}");
                    cx.update(|cx| cx.quit())
                }
                Ok((handle, view)) => {
                    cx.update(|cx| tray::start(handle, cx));
                    if smoke {
                        let view = cx.update(|cx| view.read(cx).current.clone());
                        if std::env::var_os("MARK_TEST_REVIEW").is_some() {
                            cx.background_executor()
                                .timer(Duration::from_millis(450))
                                .await;
                            cx.update(|cx| view.update(cx, |v, cx| v.toggle(cx)));
                            for _ in 0..100 {
                                cx.background_executor().timer(Duration::from_secs(1)).await;
                                if cx.update(|cx| {
                                    matches!(view.read(cx).state, State::Live(_) | State::Error(_))
                                }) {
                                    break;
                                }
                            }
                            if !cx.update(|cx| matches!(view.read(cx).state, State::Live(_))) {
                                let reason = cx.update(|cx| match &view.read(cx).state {
                                    State::Error(error) => error.clone(),
                                    _ => "It did not become ready in time.".into(),
                                });
                                eprintln!("No live preview in desktop test. {reason}");
                                cx.update(|cx| cx.quit());
                                return;
                            }
                            eprintln!("Live comparison ready");
                        }
                        cx.background_executor().timer(Duration::from_secs(5)).await;
                        let _ = cx.update_window(handle, |_, window, _| window.remove_window());
                    }
                    flag.store(true, Ordering::Relaxed);
                }
            })
            .detach();
        });
    workspace::shutdown(&primary, &extra)?;
    anyhow::ensure!(opened.load(Ordering::Relaxed), "Native window did not open");
    Ok(())
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Loading(String),
    Live([String; 2]),
    Closing,
    Error(String),
}
struct Desk {
    space: Option<WeakEntity<workspace::Workspace>>,
    front: bool,
    panes: pane::Panes,
    usage_open: bool,
    meter_open: bool,
    title_press: Option<Point<Pixels>>,
    dragging: Option<layout::Drag>,
    // Where the press that closed a popover landed.
    shut: Option<Point<Pixels>>,
    models: models::Models,
    // The code a sign-in page shows, on its way to the client that asked.
    login_code: Entity<InputState>,
    copied_code: Option<String>,
    capture: Option<usize>,
    evidence: Option<Box<crate::visual::Report>>,
    capture_request: Option<(uuid::Uuid, usize)>,
    catalog: catalog::Catalog,
    thread_nav: threads::ThreadNav,
    project: Project,
    index: usize,
    base: usize,
    visible: Vec<usize>,
    list: UniformListScrollHandle,
    search: Entity<InputState>,
    focus: FocusHandle,
    brief: Entity<TextareaState>,
    composer_rows: usize,
    briefs: HashMap<usize, String>,
    pending: HashSet<usize>,
    submitting: HashSet<usize>,
    pinned: HashSet<usize>,
    pinned_only: bool,
    loaded: bool,
    save_error: Option<String>,
    tx: Handle,
    state: State,
    review_owner: Option<usize>,
    designs: designs::Designs,
    frozen_pair: Option<[String; 2]>,
    agents: AgentUi,
    history: Vec<Entry>,
    // Titles come from the conversation. Names are chosen by its owner.
    chat_titles: HashMap<usize, String>,
    names: HashMap<usize, String>,
    renaming: Option<threads::Rename>,
    finder: Option<find::Finder>,
    goal_editor: Option<goals::Editor>,
    upload: Option<uploads::Transfer>,
    picture: Option<Entity<pictures::Viewer>>,
    #[cfg(test)]
    pub fixture_uploads: std::sync::OnceLock<tempfile::TempDir>,
    goal_drafts: HashMap<usize, String>,
    git: Option<git::Inspector>,
    extensions: extensions::Picker,
}

/// Drain only the frames already available. A Flow is a complete snapshot,
/// so a newer text frame can replace its predecessor. Preserve every status
/// change, permission, error, and non-stream event in its original order.
fn event_batch(first: Event, rx: &Events) -> Vec<Event> {
    const BURST: usize = 64;
    let mut batch = vec![first];
    for _ in 1..BURST {
        let Ok(next) = rx.try_recv() else {
            break;
        };
        if let (Some(Event::Flow(i, prev)), Event::Flow(j, incoming)) = (batch.last(), &next)
            && i == j
            && prev.phase == Phase::Running
            && !prev.problem
            && prev.chat_title == incoming.chat_title
            && prev.meter_at == incoming.meter_at
            && agent::Shape::of(prev) == agent::Shape::of(incoming)
        {
            batch.pop();
        }
        batch.push(next);
    }
    batch
}

impl Desk {
    fn new(
        project: Project,
        index: usize,
        base: usize,
        tx: Handle,
        rx: Events,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a component"));
        let placeholder = if let Some(p) = &project.profile {
            if p.ui.chat_placeholder.trim().is_empty() {
                "Ask a question or describe a change…"
            } else {
                p.ui.chat_placeholder.as_str()
            }
        } else {
            "What should this review cover?"
        };
        let brief = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(project.items[index].is_chat())
                .placeholder(placeholder.to_owned())
        });
        cx.subscribe_in(
            &brief,
            window,
            |this, editor, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary,
                    shift: false,
                } = ev
                    && (this.is_chat() || *secondary)
                    && !this.has_task()
                {
                    this.submit_first(window, cx);
                    return;
                }
                if !matches!(ev, InputEvent::Change)
                    || !this.loaded
                    || this.submitting.contains(&this.index)
                {
                    return;
                }
                uploads::refresh(editor, cx);
                let value = editor.read(cx).value().to_string();
                // The field repaints itself. The sidebar only follows when the
                // first line names an unsent chat.
                let label = |s: Option<&String>| {
                    s.and_then(|s| s.trim().lines().next())
                        .map(|l| uploads::title_preview(l, 80))
                };
                if this.is_chat() && label(this.briefs.get(&this.index)) != label(Some(&value)) {
                    this.refresh(Region::Rail, cx);
                }
                this.briefs.insert(this.index, value.clone());
                this.pending.insert(this.index);
                if this.tx.send(Request::Brief(this.index, value)).is_err() {
                    this.save_error = Some(
                        "The local review worker closed. Copy your brief before leaving.".into(),
                    );
                    cx.notify();
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &search,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.filter(window, cx),
                InputEvent::PressEnter { .. } if !this.busy() && this.agents.confirm.is_none() => {
                    this.toggle(cx)
                }
                _ => {}
            },
        )
        .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = rx.recv().await {
                let batch = event_batch(event, &rx);
                if view
                    .update_in(cx, |this, window, cx| {
                        for event in batch {
                            this.accept(event, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let list = UniformListScrollHandle::new();
        if !project.items[index].is_chat() {
            list.scroll_to_item(index, ScrollStrategy::Center);
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // A field that disappears must not take the keyboard with it.
        cx.on_focus_lost(window, |this, window, cx| {
            if this.front {
                this.restore_focus(window, cx);
            }
        })
        .detach();
        if project.profile.is_some() {
            Self::watch_usage(&tx, window, cx);
        }
        // Any project can read a list or finish a sign-in for all of them.
        cx.observe_global::<models::Catalogs>(|this, cx| {
            this.settle_model(cx);
            if this.front {
                cx.notify();
            }
        })
        .detach();
        cx.observe_global::<accounts::Logins>(|this, cx| {
            if this.front {
                cx.notify();
            }
        })
        .detach();
        let _ = tx.send(Request::Workspace);
        let _ = tx.send(Request::History(index));
        Self {
            space: None,
            front: true,
            panes: pane::Panes::new(cx),
            usage_open: false,
            meter_open: false,
            title_press: None,
            dragging: None,
            shut: None,
            models: models::Models::new(window, cx),
            login_code: Self::code_field(window, cx),
            copied_code: None,
            capture: None,
            evidence: None,
            capture_request: None,
            catalog: Default::default(),
            thread_nav: Default::default(),
            visible: if project.show_components() {
                project.components().collect()
            } else {
                Vec::new()
            },
            chat_titles: HashMap::new(),
            names: HashMap::new(),
            renaming: None,
            finder: None,
            goal_editor: None,
            upload: None,
            picture: None,
            #[cfg(test)]
            fixture_uploads: Default::default(),
            goal_drafts: HashMap::new(),
            composer_rows: 10,
            git: None,
            extensions: Default::default(),
            list,
            project,
            index,
            base,
            focus,
            search,
            brief,
            briefs: HashMap::new(),
            pending: HashSet::new(),
            submitting: HashSet::new(),
            pinned: HashSet::new(),
            pinned_only: false,
            loaded: false,
            save_error: None,
            tx,
            state: State::Idle,
            review_owner: None,
            designs: Default::default(),
            frozen_pair: None,
            agents: AgentUi::new(window, cx),
            history: vec![],
        }
    }
    /// Repaint one region and reuse the last frame of the others.
    fn refresh(&self, region: Region, cx: &mut App) {
        self.panes.refresh(region, cx);
    }

    fn accept(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Interrupted => cx.quit(),
            Event::Evicted(i) => {
                if i != self.index {
                    self.agents.evict(i);
                }
                return;
            }
            Event::Flow(i, panel) => return self.accept_flow(i, *panel, window, cx),
            Event::Models(provider, id, result) => {
                if models::receive(provider, id, result, cx) {
                    self.fetch_model_list(provider, cx);
                }
            }
            Event::Connect(provider, id, step) => return self.connect_step(provider, id, step, cx),
            Event::Subscriptions(limits, polled) => {
                // Every open project observes the shared accounts.
                return Self::update_limits(&self.tx, limits, polled, cx);
            }
            Event::Results(token, result) => self.found(token, result),
            Event::Evidence(token, response) => return self.received_evidence(token, response, cx),
            Event::Checkout(token, response) => return self.checkout_result(token, response, cx),
            Event::Diff(token, patch) => self.agents.receive_diff(token, patch),
            Event::Restored(i, brief, reply, pinned) => {
                self.restore_slot(i, brief, reply, pinned, window, cx)
            }
            Event::Unsent(i, receipt, draft) => {
                let newer = if i == self.index {
                    self.agents.reply.read(cx).value().to_string()
                } else {
                    self.agents.unsent.remove(&i).unwrap_or_default()
                };
                let value = merged_draft(draft, newer);
                if self
                    .tx
                    .send(Request::RestoredReply(i, receipt, value.clone()))
                    .is_err()
                {
                    self.agents.error =
                        Some("The worker closed. Copy your message before leaving.".into());
                }
                if i == self.index {
                    self.agents.reply.update(cx, |field, cx| {
                        field.set_value(uploads::content(value), window, cx)
                    });
                } else {
                    self.agents.unsent.insert(i, value);
                }
            }
            Event::GoalDrafts(drafts) => self.goal_drafts.extend(drafts),
            Event::GoalCommitted(index, saved) => self.goal_committed(index, saved, window, cx),
            Event::GoalHistory(token, page) => self.received_goals(token, page),
            Event::Replies(mut replies) => {
                if let Some(text) = replies.remove(&self.index)
                    && self.agents.reply.read(cx).value().is_empty()
                {
                    self.agents.reply.update(cx, |field, cx| {
                        field.set_value(uploads::content(text), window, cx)
                    });
                }
                self.agents.unsent.extend(replies);
            }
            Event::Names(names) => self.names.extend(names),
            Event::Workspace { briefs, pinned } => {
                self.pinned = pinned;
                self.briefs = briefs;
                self.loaded = true;
                self.settle_model(cx);
                self.set_editor(window, cx);
                if self.front && self.is_chat() && !self.has_task() {
                    self.brief.update(cx, |field, cx| field.focus(window, cx));
                }
            }
            Event::SaveFailed(error) => self.save_error = Some(error),
            Event::Submitted(i, text, accepted) => {
                if self.submitting.remove(&i) {
                    if accepted && self.briefs.get(&i) == Some(&text) {
                        self.briefs.remove(&i);
                        self.pending.remove(&i);
                    }
                    if i == self.index {
                        self.set_editor(window, cx);
                        if !accepted && self.front {
                            self.focus_composer(window, cx);
                        }
                    }
                }
            }
            Event::Saved(i, value) => {
                if self.briefs.get(&i) == Some(&value) {
                    self.pending.remove(&i);
                }
                return;
            }
            Event::History(i, entries) => {
                if i != self.index {
                    return;
                }
                self.history = entries;
                self.agents.thread.changed();
            }
            Event::Progress(s) if !matches!(self.state, State::Closing) => {
                self.state = State::Loading(s)
            }
            Event::Live(ids) if !matches!(self.state, State::Closing) => {
                self.state = State::Live(ids)
            }
            Event::Failed(s) => self.state = State::Error(s),
            Event::Stopped => {
                self.state = State::Idle;
                self.designs.review = None;
                self.review_owner = None;
                self.frozen_pair = None;
            }
            _ => return,
        }
        cx.notify();
    }

    /// A streamed snapshot usually changes only the open conversation. Work
    /// out what else it touched before repainting the rest of the window.
    fn accept_flow(&mut self, i: usize, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.project.items.len() {
            return;
        }
        let here = i == self.index;
        if here && panel.visual.is_none() && self.evidence.is_none() {
            self.capture = None;
        }
        if here
            && let Some(evidence) = self.evidence.as_mut()
            && panel
                .visual
                .as_ref()
                .is_none_or(|r| r.historical() || r.key() != evidence.key())
        {
            evidence.mark_stale();
        }
        let before = self.agents.panels.get(&i);
        if panel.meter_at.is_none()
            && let Some(provider) = before
                .filter(|p| p.meter_at.is_some())
                .and_then(|p| p.provider)
        {
            Self::refresh_usage(&self.tx, Some(provider), cx);
        }
        // A failed turn can mean a lost sign-in. Asking again is free, and the
        // answer puts the remedy next to the failure.
        let failed = panel.phase == Phase::Failed && before.is_some_and(|p| agent::active(p.phase));
        let account = panel.provider.filter(|_| failed);
        let shape = before.map(agent::Shape::of) != Some(agent::Shape::of(&panel));
        let crew = shape
            || before.is_none_or(|p| {
                !agent::conversation::legacy_crew(p).eq(agent::conversation::legacy_crew(&panel))
            });
        let decision = here
            && panel.approval.is_some()
            && before.and_then(|p| p.approval.as_ref()) != panel.approval.as_ref();
        let focus_input = here
            && !self.designs.open
            && self.is_chat()
            && self.loaded
            && self.focus.is_focused(window)
            && (panel.can_steer || panel.can_queue || panel.can_resume)
            && !before.is_some_and(|p| p.can_queue || p.can_resume || p.can_steer);
        let titled = self.title_from(i, &panel, window, cx);
        if decision {
            self.picture = None;
            self.dismiss_capture();
            self.goal_editor = None;
            self.git = None;
            self.extensions = Default::default();
            self.finder = None;
        }
        self.receive_designs(i, &panel);
        self.receive_panel(i, panel, window, cx);
        if let Some(account) = account {
            self.fetch_model_list(account, cx);
        }
        if focus_input && self.front {
            self.agents
                .reply
                .update(cx, |field, cx| field.focus(window, cx));
        }
        if !self.front {
            if crew || titled {
                self.notify_background(window, cx);
            }
        } else if (here && (shape || titled)) || (self.designs.open && shape) {
            cx.notify();
        } else {
            if here {
                self.refresh(Region::Stream, cx);
            }
            if crew || titled {
                self.refresh(Region::Rail, cx);
            }
        }
    }

    fn title_from(
        &mut self,
        i: usize,
        panel: &Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.project.items[i].is_chat() {
            return false;
        }
        let known = self.chat_titles.contains_key(&i);
        let title = panel.chat_title.clone().or_else(|| {
            (!known)
                .then(|| panel.timeline.iter().find(|l| l.kind == "user"))
                .flatten()
                .map(|l| crate::uploads::chat_title(&l.text))
        });
        if let Some(name) = title {
            self.chat_titles.entry(i).or_insert(name);
        } else if panel.timeline.is_empty()
            && panel.phase == Phase::Idle
            && panel.status.is_empty()
            && self.chat_titles.remove(&i).is_some()
        {
            self.briefs.remove(&i);
            self.pending.remove(&i);
            self.rename(i, String::new());
            let _ = self.tx.send(Request::Brief(i, String::new()));
            if i == self.index {
                self.set_editor(window, cx);
            }
        }
        known != self.chat_titles.contains_key(&i)
    }

    fn set_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.briefs.get(&self.index).cloned().unwrap_or_default();
        self.brief.update(cx, |b, cx| {
            b.set_submit_on_enter(self.is_chat(), cx);
            b.set_value(uploads::content(s), window, cx);
        });
    }
    fn busy(&self) -> bool {
        matches!(
            self.state,
            State::Loading(_) | State::Live(_) | State::Closing
        )
    }
    fn select(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i != self.index {
            self.models.open = false;
            self.meter_open = false;
            self.picture = None;
            self.dismiss_capture();
            self.finder = None;
            self.goal_editor = None;
            self.git = None;
            self.extensions = Default::default();
            self.renaming = None;
            self.designs.close();
            self.agents.switch(self.index, i, window, cx);
            self.upload = None;
            self.index = i;
            self.settle_model(cx);
            self.set_editor(window, cx);
            if !self.busy() {
                self.state = State::Idle;
                self.review_owner = None;
                self.frozen_pair = None;
            }
            self.history.clear();
            let _ = self.tx.send(Request::History(i));
        }
        if let Some(ix) = self.visible.iter().position(|v| *v == i) {
            self.list.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }
    fn filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rebuild_filter(cx);
        if let Some(&first) = self.visible.first() {
            let index = if self.visible.contains(&self.index) {
                self.index
            } else {
                first
            };
            self.select(index, window, cx);
        }
        cx.notify()
    }
    fn pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project.show_components()
            || self.is_chat()
            || !self.project.is_available(self.index)
            || !self.loaded
            || self.visible.is_empty()
        {
            return;
        }
        let pinned = if self.pinned.remove(&self.index) {
            false
        } else {
            self.pinned.insert(self.index);
            true
        };
        let _ = self.tx.send(Request::Pin(self.index, pinned));
        self.filter(window, cx)
    }
    fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.agents.confirm.is_some() || matches!(self.state, State::Closing) {
            return;
        }
        if self.busy() {
            self.state = State::Closing;
            let _ = self.tx.send(Request::Stop);
        } else if !self.visible.is_empty()
            && !self.is_chat()
            && self.project.is_available(self.index)
        {
            self.designs.review = None;
            self.review_owner = Some(self.index);
            self.frozen_pair = None;
            self.state = State::Loading("Preparing previews".into());
            if self.tx.send(Request::Start(self.index, self.base)).is_err() {
                self.state = State::Error("The review worker closed.".into());
            }
        }
        cx.notify()
    }
    fn rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.rail_open(cx);
        if !open {
            self.focus.focus(window, cx);
        }
        self.show_rail(open, cx);
    }
    /// Close whatever floats above the workspace. Returns whether anything did.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let open = self.models.open || self.usage_open || self.meter_open;
        self.models.open = false;
        self.usage_open = false;
        self.meter_open = false;
        if open {
            self.focus_composer(window, cx);
            cx.notify();
        }
        open
    }
    /// A press outside a popover closes it. When that press is on the
    /// popover's own button, the click that follows must not open it again.
    fn shut(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.models.open = false;
        self.usage_open = false;
        self.meter_open = false;
        self.shut = Some(event.position);
        cx.notify();
    }
    fn just_shut(&mut self, event: &ClickEvent) -> bool {
        let press = match event {
            ClickEvent::Mouse(event) => Some(event.down.position),
            _ => None,
        };
        self.shut.take().is_some_and(|at| Some(at) == press)
    }

    fn keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if let Some(viewer) = &self.picture {
            if key.key == "escape" {
                self.close_picture(window, cx);
            } else {
                viewer.update(cx, |viewer, cx| viewer.key(&key.key, window, cx));
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.capture.is_some() {
            if key.key == "escape" {
                self.dismiss_capture();
                cx.notify();
            }
            if key.key == "left" || key.key == "right" {
                self.capture = Some(usize::from(key.key == "right"));
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.renaming.is_some() {
            if key.key == "escape" {
                self.renaming = None;
                self.focus.focus(window, cx);
                self.refresh(Region::Rail, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.agents.confirm.as_ref().is_some_and(|intent| {
            !matches!(
                intent,
                agent::Confirm::Check(_) | agent::Confirm::Inspect(_)
            )
        }) {
            // Modal controls share GPUI's normal button activation. Keep
            // focus in the question, even when it overlays a goal editor.
            let cancel = &self.agents.cancel_focus;
            let approve = &self.agents.confirm_focus;
            match key.key.as_str() {
                "escape" => {
                    self.agents.confirm = None;
                    self.restore_focus(window, cx);
                    cx.notify();
                }
                "tab" => return,
                "enter" | "space"
                    if !event.is_held
                        && (cancel.is_focused(window) || approve.is_focused(window)) =>
                {
                    return;
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        if self.extensions.showing() {
            if self.extension_key(key, window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if self.git.is_some() {
            if key.key == "escape"
                || (key.modifiers.control && key.modifiers.shift && key.key == "g")
            {
                self.close_git(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.goal_editor.is_some() {
            if key.key == "escape" && self.leave_goal_history(cx) {
                cx.stop_propagation();
                return;
            }
            if key.key == "escape" || (key.modifiers.control && key.key == "g") {
                self.close_goal(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.designs.open && self.finder.is_none() {
            if key.key == "escape" {
                self.leave_designs(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.models.open
            || (key.modifiers.control && key.key == "m" && self.agents.confirm.is_none())
        {
            if self.model_key(key, window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if key.modifiers.control && key.key == "u" {
            self.toggle_usage(window, cx);
            cx.stop_propagation();
            return;
        }
        if key.key == "escape" && self.dismiss(window, cx) {
            cx.stop_propagation();
            return;
        }
        let replying = self
            .agents
            .reply
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let editing = self.brief.read(cx).focus_handle(cx).is_focused(window) || replying;
        if self.agents.confirm.is_some() {
            if key.key == "escape" {
                self.agents.confirm = None;
                self.focus_composer(window, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if key.modifiers.control && key.key == "g" && self.project.profile.is_some() {
            if key.modifiers.shift {
                self.open_git(window, cx);
            } else {
                self.open_goal(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.finder.is_some() {
            if key.key == "escape" {
                self.close_search(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.project_search_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        match key.key.as_str() {
            "f" if key.modifiers.control && self.has_task() => self.open_search(window, cx),
            "n" if key.modifiers.control && self.project.profile.is_some() => {
                self.new_chat(window, cx)
            }
            "o" if key.modifiers.control => self.add_project(window, cx),
            "k" if key.modifiers.control && self.project.show_components() => {
                self.find_component(window, cx)
            }
            "l" if key.modifiers.control && self.loaded => {
                self.agents.edit_brief = self.has_task() && !self.is_chat();
                self.focus_composer(window, cx);
                if self.project.profile.is_none() {
                    self.brief.update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify()
            }
            "b" if key.modifiers.control => self.rail(window, cx),
            "d" if key.modifiers.control && !editing => self.pin(window, cx),
            "r" if key.modifiers.control && key.modifiers.shift => {
                if self.busy()
                    && let Some(i) = self.review_owner
                    && (i != self.index || (!self.is_chat() && self.visible.is_empty()))
                {
                    self.jump_to(i, window, cx);
                } else {
                    self.toggle(cx);
                }
            }
            "escape" if editing => self.focus.focus(window, cx),
            "escape" if self.is_chat() => self.focus.focus(window, cx),
            "escape" => {
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                self.pinned_only = false;
                self.filter(window, cx);
                self.focus.focus(window, cx);
            }
            "enter" if self.focus.is_focused(window) && !self.busy() => self.toggle(cx),
            "up" | "down"
                if !self.visible.is_empty()
                    && (self.focus.is_focused(window)
                        || self.search.read(cx).focus_handle(cx).is_focused(window)) =>
            {
                let ix = self
                    .visible
                    .iter()
                    .position(|i| *i == self.index)
                    .unwrap_or(0);
                let next = if key.key == "up" {
                    ix.saturating_sub(1)
                } else {
                    (ix + 1).min(self.visible.len() - 1)
                };
                self.select(self.visible[next], window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The space beside the sidebar. A conversation and a component page
    /// share one column, so nothing shifts between them.
    fn main(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if matches!(
            self.agents.confirm,
            Some(agent::Confirm::Check(_) | agent::Confirm::Inspect(_))
        ) {
            return self.changes(cx).into_any_element();
        }
        if self.extensions.showing() {
            return self.extensions_view(cx).into_any_element();
        }
        if self.git.is_some() {
            return self.git_view(cx).into_any_element();
        }
        if self.goal_editor.is_some() {
            return self.goal_view(cx).into_any_element();
        }
        if self.finder.is_some() {
            return self.search_view(cx).into_any_element();
        }
        if self.designs.open {
            return self.designs_view(cx).into_any_element();
        }
        if self.is_chat() && !self.has_task() {
            return self.fresh_view(window, cx).into_any_element();
        }
        column()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(filled(&self.panes.stream)),
            )
            .child(self.dock(window, cx))
            .into_any_element()
    }
}

fn merged_draft(prior: String, newer: String) -> String {
    if newer.is_empty() || newer == prior {
        prior
    } else {
        format!("{prior}\n\n{newer}")
    }
}

/// The reading column shared by messages, activity, drafts and the composer.
fn measure() -> Div {
    column()
        .w_full()
        .max_w(px(COLUMN + 2. * GUTTER))
        .mx_auto()
        .px(px(GUTTER))
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.agents.focus_cancel) && self.agents.confirm.is_some() {
            self.agents.cancel_focus.focus(window, cx);
        }
        let open = self.rail_open(cx);
        let notice = if !self.project.is_available(self.index) {
            Some(
                measure()
                    .py_2()
                    .flex_shrink_0()
                    .child(text(
                        "Removed from the catalog. Existing work is kept.",
                        UI,
                        AMBER,
                    ))
                    .into_any_element(),
            )
        } else {
            None
        };
        column()
            .size_full()
            .relative()
            .bg(rgb(BASE))
            .text_color(rgb(INK))
            .text_size(px(READ))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::keys))
            .child(self.titlebar(window, cx))
            .child(
                row()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_0()
                    .when(open, |el| {
                        el.child(
                            div()
                                .h_full()
                                .w(px(layout::width(cx)))
                                .flex_shrink_0()
                                .child(filled(&self.panes.rail)),
                        )
                    })
                    .child(
                        column().h_full().min_w_0().flex_1().children(notice).child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(self.main(window, cx)),
                        ),
                    )
                    .when_some(self.capture, |s, ix| {
                        s.child(self.capture_view(ix, window, cx))
                    }),
            )
            .when(open, |el| el.child(self.rail_edge(cx)))
            .children(self.dialog(cx))
            .when_some(self.dragging, |el, drag| {
                el.child(self.resize_layer(drag, cx))
            })
            .children(self.picture.clone())
    }
}

#[cfg(all(test, feature = "ui-tests"))]
#[path = "ui/bench.rs"]
pub(crate) mod bench;
#[cfg(all(test, feature = "ui-tests"))]
#[path = "ui/shell_tests.rs"]
mod shell_tests;
#[cfg(all(test, feature = "ui-tests"))]
#[path = "ui_test.rs"]
mod tests;

/// Opens a menu by its button and runs the entry `steps` below the top.
#[cfg(all(test, feature = "ui-tests"))]
fn menu_pick(button: &'static str, steps: usize, window: &mut Window, cx: &mut App) {
    use gpui::test::TestWindowExt;
    window.click(button, cx);
    window.render_frame(cx);
    assert!(window.try_find("popup-menu").is_some(), "{button}");
    for _ in 0..steps {
        window.press("down", cx);
    }
    window.press("enter", cx);
    window.render_frame(cx);
}
