use crate::{
    engine::{Engine, Pair, Update},
    flow::{Action, Panel},
    history::{Entry, Journal, Note},
    preview::Preview,
    project::Project,
};
use anyhow::{Context, Result, bail, ensure};
use async_channel::Sender;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    time::{Instant, interval, timeout, timeout_at},
};
use uuid::Uuid;

pub enum Request {
    ReadLimits(crate::harness::Provider, Uuid),
    /// Run the client's own sign-in, and pass it what its owner answers.
    Connect(crate::harness::Provider, Uuid),
    ConnectReply(crate::harness::Provider, Uuid, crate::harness::login::Reply),
    Models(crate::harness::Provider, Uuid),
    ModelFlow(usize, crate::flow::Choice, Action),
    Flow(usize, Action),
    Search(usize, uuid::Uuid, String, i64),
    AddChat(usize, String),
    Catalog(Vec<crate::project::Item>),
    Diff(usize, String, String, uuid::Uuid),
    Checkout(usize, Uuid, crate::engine::changes::Query),
    Evidence(usize, String, Uuid),
    StaleEvidence(usize, String),
    Update(Box<Update>),
    Workspace,
    Brief(usize, String),
    GoalDraft(usize, String),
    GoalHistory(usize, Uuid, i64),
    Reply(usize, String),
    RestoredReply(usize, Uuid, String),
    Pin(usize, bool),
    Rename(usize, String),
    History(usize),
    Start(usize, usize),
    ReviewDesign(usize, String),
    KeepDesign(usize, String, bool),
    Prefer(String),
    Stop,
    Quit,
}
#[derive(Debug)]
pub enum Event {
    Models(
        crate::harness::Provider,
        Uuid,
        Result<crate::harness::Catalog, crate::harness::Problem>,
    ),
    Connect(crate::harness::Provider, Uuid, crate::harness::login::Step),
    Subscriptions(
        Vec<crate::harness::Limit>,
        Option<(crate::harness::Provider, Uuid)>,
    ),
    Flow(usize, Box<Panel>),
    Evicted(usize),
    Results(uuid::Uuid, Result<crate::flow::Page, String>),
    Diff(uuid::Uuid, Result<String, String>),
    Checkout(Uuid, Result<crate::engine::changes::Response, String>),
    Evidence(Uuid, Result<Box<crate::visual::Report>, String>),
    Replies(HashMap<usize, String>),
    GoalDrafts(HashMap<usize, String>),
    GoalCommitted(usize, Option<String>),
    GoalHistory(Uuid, Result<crate::engine::goals::Archive, String>),
    Unsent(usize, Uuid, String),
    Names(HashMap<usize, String>),
    Restored(usize, Option<String>, Option<String>, bool),
    Workspace {
        briefs: HashMap<usize, String>,
        pinned: HashSet<usize>,
    },
    Saved(usize, String),
    Submitted(usize, String, bool),
    SaveFailed(String),
    Progress(String),
    Live([String; 2]),
    History(usize, Vec<Entry>),
    Failed(String),
    Stopped,
    Passed,
    Interrupted,
}
impl Event {
    pub fn flow(index: usize, panel: Panel) -> Self {
        Self::Flow(index, Box::new(panel))
    }
}
pub type Handle = UnboundedSender<Request>;
pub type Events = async_channel::Receiver<Event>;

struct Worker {
    project: Project,
    journal: Journal,
    smoke: bool,
    probe: Option<PathBuf>,
    requests: UnboundedReceiver<Request>,
    events: Sender<Event>,
    pending: HashMap<usize, String>,
    replies: HashMap<usize, String>,
    // Each rejected submission stays part of the durable draft until the
    // editor acknowledges merging it, even if newer input is already queued.
    unseen: HashMap<usize, Vec<(Uuid, String)>>,
    goal_drafts: HashMap<usize, String>,
    flush_at: Option<Instant>,
    engine: Option<Engine>,
    reviewing: bool,
    logins: HashMap<usize, (Uuid, UnboundedSender<crate::harness::login::Reply>)>,
}
pub fn start(
    mut project: Project,
    smoke: bool,
    probe: Option<PathBuf>,
) -> Result<(Handle, Events, std::thread::JoinHandle<()>)> {
    if !smoke && project.profile.is_some() {
        project.bind_checkout(&crate::history::private_dir(
            "XDG_STATE_HOME",
            ".local/state",
        )?)?;
    }
    let journal = Journal::open(project.id(), smoke)?;
    let (tx, mut requests) = unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // A terminal interrupt must take the same shutdown path as closing the window.
    {
        use tokio::signal::unix::{SignalKind, signal};
        let _entered = runtime.enter();
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let interrupt_events = events.clone();
        let quit = tx.downgrade();
        runtime.spawn(async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = terminate.recv() => {},
                _ = hangup.recv() => {},
            }
            if let Some(quit) = quit.upgrade() {
                let _ = quit.send(Request::Quit);
            }
            let _ = interrupt_events.try_send(Event::Interrupted);
        });
    }
    // Refuse a second writer synchronously. Git validation, migration,
    // recovery and parsing older tasks must not delay the first paint.
    let reservation = (!smoke && project.profile.is_some())
        .then(|| Engine::reserve(&project))
        .transpose()?;
    let transport = tx.clone();
    let thread = std::thread::spawn(move || {
        let engine = match reservation
            .map(|r| Engine::load_reserved(project.clone(), transport, events.clone(), r))
            .transpose()
        {
            Ok(engine) => engine,
            Err(error) => {
                drop(journal);
                drop(project);
                let failure = format!(
                    "Could not restore this project. Check the checkout and restart Mark. {error:#}"
                );
                let _ = events.try_send(Event::SaveFailed(failure.clone()));
                // Tokio's signal handlers stay installed even after the last
                // listener drops. Keep this desk responsive to terminal close
                // without ever announcing a writable workspace or running jobs.
                runtime.block_on(async {
                    while let Some(request) = requests.recv().await {
                        match request {
                            Request::Quit => break,
                            Request::Brief(..)
                            | Request::Reply(..)
                            | Request::RestoredReply(..)
                            | Request::GoalDraft(..)
                            | Request::Rename(..)
                            | Request::Pin(..)
                            | Request::AddChat(..)
                            | Request::Flow(..)
                            | Request::ModelFlow(..)
                            | Request::ReviewDesign(..)
                            | Request::KeepDesign(..)
                            | Request::Start(..) => {
                                let _ = events.try_send(Event::SaveFailed(failure.clone()));
                            }
                            _ => {}
                        }
                    }
                });
                return;
            }
        };
        let mut worker = Worker {
            project,
            journal,
            smoke,
            probe,
            requests,
            events,
            pending: HashMap::new(),
            replies: HashMap::new(),
            unseen: HashMap::new(),
            goal_drafts: HashMap::new(),
            flush_at: None,
            engine,
            reviewing: false,
            logins: HashMap::new(),
        };
        runtime.block_on(async {
            if let Some(engine) = &mut worker.engine {
                engine.announce();
            }
            worker.run().await;
        });
    });
    Ok((tx, rx, thread))
}
impl Worker {
    fn send(&self, event: Event) {
        let _ = self.events.try_send(event);
    }
    fn history(&mut self, index: usize) -> Result<()> {
        if let Some(e) = &mut self.engine {
            e.focus_history(index)?;
            e.watch_evidence(index);
        }
        self.send(Event::History(
            index,
            self.journal.recent(&self.project.items[index].slug)?,
        ));
        Ok(())
    }

    fn save_failed(&self, action: &str, error: anyhow::Error) {
        let message = format!("{action}: {error:#}");
        if self
            .events
            .try_send(Event::SaveFailed(message.clone()))
            .is_err()
        {
            eprintln!("{message}");
        }
    }

    fn flush(&mut self) {
        self.flush_at = None;
        for (i, text) in std::mem::take(&mut self.goal_drafts) {
            let Some(item) = self.project.items.get(i) else {
                continue;
            };
            if let Err(e) = self
                .journal
                .save_brief(&crate::history::goal_key(&item.slug), &text)
            {
                self.save_failed("Could not save your goal draft", e);
                self.goal_drafts.insert(i, text);
            }
        }
        for (i, text) in std::mem::take(&mut self.replies) {
            let Some(item) = self.project.items.get(i) else {
                continue;
            };
            let protected = self.unseen.get(&i).map(|pending| {
                let mut pieces: Vec<_> = pending.iter().map(|(_, value)| value.as_str()).collect();
                if !text.is_empty() && pieces.last().copied() != Some(&text) {
                    pieces.push(&text);
                }
                pieces.join("\n\n")
            });
            if let Err(e) = self.journal.save_brief(
                &format!("@reply/{}", item.slug),
                protected.as_deref().unwrap_or(&text),
            ) {
                self.save_failed("Could not save your follow-up", e);
                self.replies.insert(i, text);
            }
        }
        for (i, text) in std::mem::take(&mut self.pending) {
            let slug = &self.project.items[i].slug;
            match self.journal.save_brief(slug, &text) {
                Ok(()) => self.send(Event::Saved(i, text)),
                Err(error) => {
                    self.save_failed(&format!("Could not save the brief for {slug}"), error);
                    // Retry on the next edit or close, without spinning on a full disk.
                    self.pending.insert(i, text);
                }
            }
        }
    }

    // All review phases read through this loop. Both the latest edit and its
    // deadline survive cancellation of this future by a preview or health event.
    async fn next_request(&mut self) -> Request {
        loop {
            if self.flush_at.is_some_and(|at| at <= Instant::now()) {
                self.flush();
            }
            let timer = self.flush_at.or_else(|| {
                self.engine
                    .as_ref()
                    .is_some_and(Engine::waiting)
                    .then(|| Instant::now() + Duration::from_secs(2))
            });
            let draw = self
                .engine
                .as_mut()
                .and_then(Engine::draw_streams)
                .map(Instant::from_std);
            let request = if let Some(deadline) = timer.into_iter().chain(draw).min() {
                match timeout_at(deadline, self.requests.recv()).await {
                    Ok(request) => request,
                    Err(_) => {
                        if timer.is_some_and(|t| t <= Instant::now()) {
                            self.flush();
                            self.pump();
                        }
                        continue;
                    }
                }
            } else {
                self.requests.recv().await
            };
            let (request, choice) = match request.unwrap_or(Request::Quit) {
                Request::ModelFlow(i, c, a) => (Request::Flow(i, a), Some(c)),
                x => (x, None),
            };
            match request {
                Request::Models(provider, id) => {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        let result = crate::harness::catalog(provider).await.map_err(Into::into);
                        let _ = events.try_send(Event::Models(provider, id, result));
                    });
                }
                Request::Connect(provider, id) => {
                    // A second sign-in replaces the first, which ends when
                    // its channel closes.
                    let (replies, rx) = unbounded_channel();
                    self.logins.insert(provider.slot(), (id, replies));
                    let events = self.events.clone();
                    tokio::spawn(crate::harness::login::connect(provider, rx, move |step| {
                        let _ = events.try_send(Event::Connect(provider, id, step));
                    }));
                }
                Request::ConnectReply(provider, id, reply) => {
                    if let Some((current, login)) = self.logins.get(&provider.slot())
                        && current == &id
                    {
                        let _ = login.send(reply);
                    }
                }
                Request::ReadLimits(provider, id) => {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        let values = crate::harness::subscription_limits(provider)
                            .await
                            .unwrap_or_default();
                        let _ = events.try_send(Event::Subscriptions(values, Some((provider, id))));
                    });
                }
                Request::Catalog(items) => {
                    // Catalog updates and new chats share a FIFO so indices agree across all three views.
                    let added = self.project.merge_inventory(items.clone());
                    let result = (|| -> Result<()> {
                        if let Some(engine) = self.engine.as_mut() {
                            engine.refresh_catalog(items)?;
                        }
                        for i in added {
                            let slug = &self.project.items[i].slug;
                            let mut w = self.journal.workspace(std::iter::once(slug.as_str()))?;
                            if let Some(goal) = w.goals.remove(&0) {
                                self.send(Event::GoalDrafts([(i, goal)].into()));
                            }
                            if !w.briefs.is_empty()
                                || !w.replies.is_empty()
                                || w.pinned.contains(&0)
                            {
                                self.send(Event::Restored(
                                    i,
                                    w.briefs.remove(&0),
                                    w.replies.remove(&0),
                                    w.pinned.contains(&0),
                                ));
                            }
                        }
                        Ok(())
                    })();
                    if let Err(e) = result {
                        self.save_failed("Refresh catalog", e);
                    }
                }
                Request::AddChat(index, slug) => {
                    let result = (|| -> Result<()> {
                        ensure!(
                            self.project.items.len() == index
                                && self.project.items.iter().all(|i| i.slug != slug),
                            "Unexpected chat index"
                        );
                        self.engine
                            .as_mut()
                            .context("No workspace")?
                            .add_chat(index, slug.clone())?;
                        self.project.push_chat(slug)?;
                        Ok(())
                    })();
                    if let Err(err) = result {
                        self.save_failed("Add chat", err);
                    }
                }
                Request::GoalDraft(i, text) => {
                    self.goal_drafts.insert(i, text);
                    self.flush_at
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(300));
                }
                Request::GoalHistory(i, token, before) => {
                    let result = self
                        .engine
                        .as_ref()
                        .context("No active workspace")
                        .and_then(|e| e.goal_history(i, before))
                        .map_err(|e| format!("{e:#}"));
                    self.send(Event::GoalHistory(token, result));
                }
                Request::Search(i, token, query, before) => {
                    let result = self
                        .engine
                        .as_ref()
                        .context("No active workspace")
                        .and_then(|engine| engine.search(i, token, query, before));
                    if let Err(e) = result {
                        self.send(Event::Results(token, Err(format!("{e:#}"))));
                    }
                }
                Request::Evidence(i, key, token) => {
                    if let Some(e) = &self.engine
                        && let Err(error) = e.evidence(i, key, token)
                    {
                        self.send(Event::Evidence(token, Err(format!("{error:#}"))));
                    }
                }
                Request::StaleEvidence(i, key) => {
                    if let Some(e) = &mut self.engine
                        && let Err(error) = e.retire_evidence(i, &key)
                    {
                        self.save_failed("Saving visual status", error);
                    }
                }
                Request::Checkout(i, token, query) => {
                    let result = if let Some(engine) = self.engine.as_mut() {
                        engine.checkout(i, token, query, self.reviewing).await
                    } else {
                        Err(anyhow::anyhow!("Open a Git project to view changes"))
                    };
                    if let Err(e) = result {
                        self.send(Event::Checkout(token, Err(format!("{e:#}"))));
                    }
                }
                Request::Diff(i, id, path, token) => {
                    let result = self
                        .engine
                        .as_ref()
                        .context("No saved revisions")
                        .and_then(|e| e.diff(i, id, path, token));
                    if let Err(e) = result {
                        self.send(Event::Diff(token, Err(format!("{e:#}"))));
                    }
                }
                Request::Flow(i, action) => {
                    let (action, confirmed) = match action {
                        Action::ConfirmSession(nonce, action) => (*action, Some(nonce)),
                        action => (action, None),
                    };
                    let (action, reviewer) = match action {
                        Action::WithReviewer(owner, action) => (*action, Some(owner)),
                        action => (action, None),
                    };
                    let (action, extension) = match action {
                        Action::WithExtension(pair) => {
                            let (action, selection) = *pair;
                            (action, Some(selection))
                        }
                        action => (action, None),
                    };
                    // Editing a queued message copies it to the editor first.
                    // Persist that copy before removing the old durable entry.
                    if matches!(action, Action::Dequeue) && self.replies.contains_key(&i) {
                        self.flush();
                        if self.replies.contains_key(&i) {
                            if let Some(engine) = &self.engine {
                                engine.problem(
                                    i,
                                    "Could not save your edit. The queued text is still available."
                                        .into(),
                                );
                            }
                            continue;
                        }
                    }
                    if !self.project.is_available(i) && matches!(action, Action::Review(_)) {
                        self.send(Event::Failed("This entry is no longer available.".into()));
                        continue;
                    }
                    if self.project.items.get(i).is_some_and(|item| item.is_chat())
                        && matches!(
                            action,
                            Action::Check(_)
                                | Action::Review(_)
                                | Action::Visual(_)
                                | Action::AnalyzeVisual(..)
                        )
                    {
                        if let Some(e) = &self.engine {
                            e.problem(i, "Choose a component to review changes.".into());
                        }
                        continue;
                    }
                    if let Action::Review(id) = action {
                        if self.reviewing {
                            self.send(Event::Failed("Close the current comparison first".into()));
                        } else {
                            self.flush();
                            return Request::Flow(i, Action::Review(id));
                        }
                    } else if let Some(e) = &mut self.engine {
                        if self.reviewing
                            && matches!(
                                action,
                                Action::Check(_)
                                    | Action::Undo
                                    | Action::New
                                    | Action::Visual(_)
                                    | Action::AnalyzeVisual(..)
                                    | Action::Verify
                            )
                        {
                            e.problem(i, "Close the review first".into());
                        } else {
                            let first_message = match &action {
                                Action::Chat(_, text) => Some(text.clone()),
                                _ => None,
                            };
                            let archive = matches!(action, Action::New);
                            let saved_goal = match &action {
                                Action::Goal(
                                    _,
                                    crate::engine::goals::Edit::Create { outline, .. }
                                    | crate::engine::goals::Edit::Evidence(outline),
                                ) => Some(outline.clone()),
                                _ => None,
                            };
                            let draft = match &action {
                                Action::Steer(s)
                                | Action::SteerGoal { text: s, .. }
                                | Action::Continue(_, s)
                                | Action::Resume(s)
                                | Action::Enqueue(s)
                                | Action::Child(_, Some(s))
                                    if !s.is_empty() =>
                                {
                                    Some(s.clone())
                                }
                                _ => None,
                            };
                            // Only the worker knows whether a UI submission was
                            // actually accepted. Keep a rejected draft on disk
                            // even if the UI quits before receiving Unsent.
                            let result =
                                e.submit(i, action, choice, extension, confirmed, reviewer);
                            if let Err(err) = &result {
                                e.problem(i, format!("{err:#}"));
                            }
                            if let Some(text) = &first_message {
                                self.send(Event::Submitted(i, text.clone(), result.is_ok()));
                            }
                            if result.is_ok() {
                                if archive {
                                    // The engine owns archive acceptance. Don't wait for
                                    // an acknowledgement from a window being closed.
                                    self.goal_drafts.remove(&i);
                                    let item = &self.project.items[i];
                                    if item.is_chat() {
                                        self.pending.remove(&i);
                                    }
                                    self.replies.remove(&i);
                                    self.unseen.remove(&i);
                                    if let Err(error) =
                                        self.journal.clear_task(&item.slug, item.is_chat())
                                    {
                                        self.save_failed(
                                            "Clear archived conversation fields",
                                            error,
                                        );
                                    }
                                    self.send(Event::GoalCommitted(i, None));
                                } else if let Some(text) = saved_goal {
                                    self.goal_drafts.insert(i, String::new());
                                    self.flush();
                                    self.send(Event::GoalCommitted(i, Some(text)));
                                }
                                if let Some(text) = first_message
                                    && self.pending.get(&i).is_none_or(|pending| *pending == text)
                                {
                                    // An accepted prompt is now durable in the task
                                    // ledger. It must not reappear as an unsent draft.
                                    self.pending.insert(i, String::new());
                                    self.flush();
                                }
                            }
                            if let Some(text) = draft {
                                if result.is_err() {
                                    let receipt = Uuid::new_v4();
                                    self.unseen
                                        .entry(i)
                                        .or_default()
                                        .push((receipt, text.clone()));
                                    self.send(Event::Unsent(i, receipt, text));
                                }
                                self.replies.insert(i, String::new());
                                self.flush();
                            }
                        }
                        self.pump()
                    }
                }
                Request::Update(update) => {
                    if let Some(e) = &mut self.engine
                        && let Err(err) = e.update(*update)
                    {
                        e.shutdown();
                        self.save_failed("Workflow stopped", err);
                    }
                    self.pump();
                }
                Request::ReviewDesign(i, _) if self.reviewing => {
                    if let Some(engine) = &self.engine {
                        engine.problem(i, "Close the current comparison first".into());
                    }
                }
                Request::History(i) if self.reviewing => {
                    if let Err(e) = self.history(i) {
                        self.save_failed("History", e);
                    }
                }
                Request::Workspace => {
                    let slugs = self.project.items.iter().map(|item| item.slug.as_str());
                    match self.journal.workspace(slugs) {
                        Ok(mut state) => {
                            // Old versions sometimes left only a reply behind.
                            // Make it editable again without launching a turn.
                            let recover: Vec<_> = state
                                .replies
                                .keys()
                                .copied()
                                .filter(|i| {
                                    self.project.items[*i].is_chat()
                                        && !state.briefs.contains_key(i)
                                        && self
                                            .engine
                                            .as_ref()
                                            .is_some_and(|e| !e.has_transcript(*i))
                                })
                                .collect();
                            for i in recover {
                                let draft = &state.replies[&i];
                                match self
                                    .journal
                                    .recover_reply(&self.project.items[i].slug, draft)
                                {
                                    Ok(()) => {
                                        state.briefs.insert(i, state.replies.remove(&i).unwrap());
                                    }
                                    Err(error) => self.save_failed("Recover unsent reply", error),
                                }
                            }
                            // Workspace enables the composer. Install the other
                            // fields first so restoration cannot overwrite input.
                            self.send(Event::Replies(state.replies));
                            if !state.names.is_empty() {
                                self.send(Event::Names(state.names));
                            }
                            if !state.goals.is_empty() {
                                self.send(Event::GoalDrafts(state.goals));
                            }
                            self.send(Event::Workspace {
                                briefs: state.briefs,
                                pinned: state.pinned,
                            });
                        }
                        Err(error) => self.save_failed("Could not load the workspace", error),
                    }
                }
                Request::RestoredReply(i, receipt, text) => {
                    // Ignore a stale acknowledgement after archive or an
                    // already merged delivery. UI events are FIFO per desk.
                    if let Some(pending) = self.unseen.get_mut(&i)
                        && pending.first().is_some_and(|(id, _)| *id == receipt)
                    {
                        pending.remove(0);
                        if pending.is_empty() {
                            self.unseen.remove(&i);
                        }
                        self.replies.insert(i, text);
                        self.flush();
                    }
                }
                Request::Reply(i, text) => {
                    self.replies.insert(i, text);
                    self.flush_at
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(300));
                }
                Request::Brief(i, text) => {
                    self.pending.insert(i, text);
                    self.flush_at
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(300));
                }
                Request::Rename(i, name) => {
                    if let Some(item) = self.project.items.get(i)
                        && let Err(error) = self
                            .journal
                            .save_brief(&crate::history::name_key(&item.slug), &name)
                    {
                        self.save_failed("Could not save the conversation name", error);
                    }
                }
                Request::Pin(i, pinned) => {
                    let slug = &self.project.items[i].slug;
                    if let Err(error) = self.journal.pin(slug, pinned) {
                        self.save_failed(&format!("Could not update the pin for {slug}"), error);
                    }
                }
                request @ (Request::Stop | Request::Quit | Request::Start(..)) => {
                    self.flush();
                    return request;
                }
                request => return request,
            }
        }
    }

    fn pump(&mut self) {
        if let Some(e) = &mut self.engine
            && let Err(err) = e.pump(&self.journal)
        {
            e.shutdown();
            self.save_failed("Checkpoint", err)
        }
    }

    async fn run(&mut self) {
        loop {
            let result = match self.next_request().await {
                Request::Quit => break,
                Request::History(i) => self.history(i),
                Request::KeepDesign(i, id, side) => {
                    self.choose_design(i, &id, side, true).await;
                    Ok(())
                }
                request @ (Request::Start(..)
                | Request::ReviewDesign(..)
                | Request::Flow(_, Action::Review(_))) => {
                    let (i, b, pair, design) = match request {
                        Request::Start(i, b) => (i, b, None, None),
                        Request::ReviewDesign(i, id) => {
                            let Some(engine) = self.engine.as_mut() else {
                                self.send(Event::Failed("No active workspace".into()));
                                continue;
                            };
                            match engine.design_pair(i, &id).await {
                                Ok((item, pair)) => (i, 0, Some(pair), Some((id, item))),
                                Err(error) => {
                                    self.send(Event::Failed(format!("{error:#}")));
                                    continue;
                                }
                            }
                        }
                        Request::Flow(i, Action::Review(id)) => {
                            match self
                                .engine
                                .as_ref()
                                .context("No active workspace")
                                .and_then(|e| e.pair(i, &id))
                            {
                                Ok(pair) => (i, 0, Some(pair), None),
                                Err(e) => {
                                    self.send(Event::Failed(format!("{e:#}")));
                                    continue;
                                }
                            }
                        }
                        _ => unreachable!(),
                    };
                    self.reviewing = true;
                    let review = self.review(i, b, pair, design).await;
                    self.reviewing = false;
                    match review {
                        Ok(true) => break,
                        Ok(false) => {
                            self.send(Event::Stopped);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                _ => continue,
            };
            if let Err(e) = result {
                self.send(Event::Failed(format!("{e:#}")));
            }
        }
        self.logins.clear();
        if let Some(e) = &mut self.engine {
            e.shutdown();
            while e.working() {
                if let Some(Request::Update(update)) = self.requests.recv().await
                    && let Err(err) = e.update(*update)
                {
                    eprintln!("Checkpoint failed: {err:#}")
                }
            }
        }
    }

    async fn choose_design(&mut self, i: usize, id: &str, side: bool, allowed: bool) {
        if i >= self.project.items.len() {
            return;
        }
        let Some(engine) = self.engine.as_mut() else {
            self.send(Event::Failed("No active workspace".into()));
            return;
        };
        if !allowed {
            engine.problem(
                i,
                "Wait for the matching comparison to open or close the current review.".into(),
            );
        } else if let Err(error) = engine.keep_design(i, id, side).await {
            engine.problem(i, format!("Could not keep this design. {error:#}"));
        }
    }

    async fn review(
        &mut self,
        i: usize,
        b: usize,
        pair: Option<Pair>,
        design: Option<(String, crate::project::Item)>,
    ) -> Result<bool> {
        ensure!(
            self.project.is_available(i) && (design.is_some() || !self.project.items[i].is_chat()),
            "Choose an available component"
        );
        let item = design
            .as_ref()
            .map(|(_, item)| item)
            .unwrap_or(&self.project.items[i])
            .clone();
        let base = self.project.bases[b].1.clone();
        let profile = self.project.profile.clone();
        let profile = profile.as_ref();
        let events = self.events.clone();
        let mut preview = {
            let prepare = Preview::prepare(profile, &item, &base, pair.as_ref(), |s| {
                let _ = events.try_send(Event::Progress(s.into()));
            });
            tokio::pin!(prepare);
            loop {
                tokio::select! {
                    result = &mut prepare => break result?,
                    request = self.next_request() => match request {
                        Request::Quit => return Ok(true),
                        Request::Stop => return Ok(false),
                        Request::KeepDesign(index,_,_) => {
                            if let Some(engine) = &self.engine {
                                engine.problem(index,"Wait until the comparison is open.".into());
                            }
                        }
                        _ => {}
                    }
                }
            }
        };
        self.send(Event::Progress("Waiting for both previews".into()));
        let config = json!({
            "v": 1,
            "urls": preview.urls,
            "ids": preview.ids,
            "controller": preview.controller.url,
            "evidence":pair.as_ref().and_then(|p|p.evidence.as_ref()),
            "title": profile.map_or(item.title.as_str(), |p| p.title(&item)),
            "light": profile.and_then(|p| p.light.as_ref()),
            "dark": profile.and_then(|p| p.dark.as_ref()),
            "heading": profile.and_then(|p| p.heading.as_ref()),
            "ready": profile.and_then(|p| p.ready.as_ref()),
            "smoke": self.smoke,
            "demo": profile.is_none(),
            "probe": self.probe
        });
        let mut bridge = crate::visual::bridge(pair.as_ref().and_then(|p| p.evidence.as_deref()))?;
        let mut input = bridge.stdin.take().unwrap();
        let mut lines = BufReader::new(bridge.stdout.take().unwrap()).lines();
        let slug = item.slug.clone();
        let mut health = interval(Duration::from_secs(1));
        let mut live = false;
        let mut passed = false;
        let result = async {
            write_bridge(
                &mut input,
                format!("{config}\n").as_bytes(),
                BRIDGE_WRITE_LIMIT,
            )
            .await?;
            loop {
                let line = tokio::select! {
                    _ = health.tick() => {
                        preview.check()?;
                        continue;
                    },
                    request = self.next_request() => {
                        match request {
                            Request::Quit => {
                                if let Some(engine)=&mut self.engine {engine.shutdown();}
                                return Ok(true)
                            },
                            Request::Stop => return Ok(false),
                            Request::KeepDesign(index,id,side) => {
                                let allowed = live && index == i && design.as_ref().is_some_and(|(key,_)| key==&id);
                                self.choose_design(index,&id,side,allowed).await;
                            }
                            Request::Prefer(side) if live => {
                                self.journal.record(&slug, &preview.ids, &side, None)?;
                                self.history(i)?;
                            }
                            _ => {}
                        }
                        continue;
                    },
                    line = lines.next_line() => line?
                };
                let Some(line) = line else {
                    let status = timeout(Duration::from_secs(5), bridge.wait()).await??;
                    ensure!(
                        status.success() && live && (!self.smoke || passed),
                        "Review ended before completion ({status})"
                    );
                    return Ok(false);
                };
                ensure!(line.len() < 32768, "Bridge message too long");
                let msg: Value = serde_json::from_str(&line)?;
                ensure!(msg["v"] == 1, "Unknown bridge version");
                match msg["type"].as_str() {
                    Some("ready") if !live => {
                        if let Some((id,_)) = &design {
                            self.engine.as_mut().unwrap().design_reviewed(i,id,&preview.ids)?;
                        } else if pair.is_some() {
                            self.engine.as_mut().unwrap().reviewed(i, &preview.ids)?;
                        }
                        live = true;
                        self.send(Event::Live(preview.ids.clone()));
                    }
                    Some("note") if live => {
                        let note: Note = serde_json::from_value(msg["note"].clone())?;
                        self.journal
                            .record(&slug, &preview.ids, &note.side, Some(&note))?;
                        self.history(i)?;
                        write_bridge(
                            &mut input,
                            b"{\"v\":1,\"type\":\"saved\",\"ok\":true}\n",
                            BRIDGE_WRITE_LIMIT,
                        )
                        .await?;
                    }
                    Some("passed") if live && self.smoke => {
                        let notes = self.journal.recent(&slug)?;
                        ensure!(
                            notes.first().is_some_and(|n| n.side == "B"
                                && n.hash == preview.ids[1]
                                && n.text == "After switching sides"),
                            "Pin did not match revision B"
                        );
                        passed = true;
                        self.send(Event::Passed);
                    }
                    Some("error") => {
                        bail!("{}", msg["message"].as_str().unwrap_or("Bridge failed"))
                    }
                    _ => bail!("Unexpected bridge event"),
                }
            }
        }
        .await;
        // Close the isolated bridge and its entire process tree. A cleanup
        // error must never consume the only Quit request or leave jobs running.
        bridge.stdin = Some(input);
        let cleanup = crate::visual::shutdown(&mut bridge).await;
        drop(preview);
        if matches!(result, Ok(true)) {
            if let Err(e) = cleanup {
                eprintln!("Browser shutdown failed: {e:#}");
            }
            return Ok(true);
        }
        cleanup?;
        result
    }
}

// A bridge that stopped reading must not indefinitely block Stop or Quit.
// On timeout the caller closes the whole bridge, never retries a partial line.
const BRIDGE_WRITE_LIMIT: Duration = Duration::from_secs(8);

async fn write_bridge(
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
    bytes: &[u8],
    limit: Duration,
) -> Result<()> {
    timeout(limit, input.write_all(bytes))
        .await
        .context("Browser bridge stopped reading input")?
        .context("Write to browser bridge")
}

#[cfg(test)]
mod tests;
