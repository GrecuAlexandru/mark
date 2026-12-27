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
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    time::{Instant, interval, timeout, timeout_at},
};

pub enum Request {
    ReadLimits(crate::harness::Provider),
    /// Run the client's own sign-in, and pass it what its owner answers.
    Connect(crate::harness::Provider),
    ConnectReply(crate::harness::Provider, crate::harness::login::Reply),
    Models(crate::harness::Provider),
    ModelFlow(usize, crate::flow::Choice, Action),
    Flow(usize, Action),
    Search(usize, uuid::Uuid, String, i64),
    AddChat(usize, String),
    Catalog(Vec<crate::project::Item>),
    Diff(usize, String, String, uuid::Uuid),
    Update(Box<Update>),
    Workspace,
    Brief(usize, String),
    Reply(usize, String),
    Pin(usize, bool),
    Rename(usize, String),
    History(usize),
    Start(usize, usize),
    Prefer(String),
    Stop,
    Quit,
}
#[derive(Debug)]
pub enum Event {
    Models(
        crate::harness::Provider,
        Result<crate::harness::Catalog, crate::harness::Problem>,
    ),
    Connect(crate::harness::Provider, crate::harness::login::Step),
    Subscriptions(Vec<crate::harness::Limit>, Option<crate::harness::Provider>),
    Flow(usize, Box<Panel>),
    Results(uuid::Uuid, Result<crate::flow::Page, String>),
    Diff(uuid::Uuid, Result<String, String>),
    Replies(HashMap<usize, String>),
    Names(HashMap<usize, String>),
    Restored(usize, Option<String>, Option<String>, bool),
    Workspace {
        briefs: HashMap<usize, String>,
        pinned: HashSet<usize>,
    },
    Saved(usize, String),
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
    flush_at: Option<Instant>,
    engine: Option<Engine>,
    reviewing: bool,
    logins: HashMap<usize, UnboundedSender<crate::harness::login::Reply>>,
}
pub fn start(
    project: Project,
    smoke: bool,
    probe: Option<PathBuf>,
) -> Result<(Handle, Events, std::thread::JoinHandle<()>)> {
    let journal = Journal::open(project.id(), smoke)?;
    let (tx, requests) = unbounded_channel();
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
        let quit = tx.clone();
        runtime.spawn(async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = terminate.recv() => {},
                _ = hangup.recv() => {},
            }
            let _ = quit.send(Request::Quit);
            let _ = interrupt_events.try_send(Event::Interrupted);
        });
    }
    // Claiming the workspace can fail, and must do so before anything opens.
    let engine = if !smoke && project.profile.is_some() {
        Some(Engine::open(project.clone(), tx.clone(), events.clone())?)
    } else {
        None
    };
    let thread = std::thread::spawn(move || {
        let mut worker = Worker {
            project,
            journal,
            smoke,
            probe,
            requests,
            events,
            pending: HashMap::new(),
            replies: HashMap::new(),
            flush_at: None,
            engine,
            reviewing: false,
            logins: HashMap::new(),
        };
        runtime.block_on(async {
            if let Some(engine) = &mut worker.engine {
                engine.announce();
                if let Err(error) = engine.restore() {
                    worker.save_failed("Could not load every conversation", error);
                }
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
    fn history(&self, index: usize) -> Result<()> {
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
        for (i, text) in std::mem::take(&mut self.replies) {
            let Some(item) = self.project.items.get(i) else {
                continue;
            };
            if let Err(e) = self
                .journal
                .save_brief(&format!("@reply/{}", item.slug), &text)
            {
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
                Request::Models(provider) => {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        let result = crate::harness::catalog(provider).await.map_err(Into::into);
                        let _ = events.try_send(Event::Models(provider, result));
                    });
                }
                Request::Connect(provider) => {
                    // A second sign-in replaces the first, which ends when
                    // its channel closes.
                    let (replies, rx) = unbounded_channel();
                    self.logins.insert(provider.slot(), replies);
                    let events = self.events.clone();
                    tokio::spawn(crate::harness::login::connect(provider, rx, move |step| {
                        let _ = events.try_send(Event::Connect(provider, step));
                    }));
                }
                Request::ConnectReply(provider, reply) => {
                    if let Some(login) = self.logins.get(&provider.slot()) {
                        let _ = login.send(reply);
                    }
                }
                Request::ReadLimits(provider) => {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        let values = crate::harness::subscription_limits(provider)
                            .await
                            .unwrap_or_default();
                        let _ = events.try_send(Event::Subscriptions(values, Some(provider)));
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
                            let reply = format!("@reply/{slug}");
                            let mut w = self
                                .journal
                                .workspace([slug.as_str(), reply.as_str()].into_iter())?;
                            if !w.briefs.is_empty() || w.pinned.contains(&0) {
                                self.send(Event::Restored(
                                    i,
                                    w.briefs.remove(&0),
                                    w.briefs.remove(&1),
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
                        } else if let Err(err) = e.action(i, action, choice) {
                            e.problem(i, format!("{err:#}"));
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
                Request::History(i) if self.reviewing => {
                    if let Err(e) = self.history(i) {
                        self.save_failed("History", e);
                    }
                }
                Request::Workspace => {
                    let keys: Vec<_> = self
                        .project
                        .items
                        .iter()
                        .map(|it| format!("@reply/{}", it.slug))
                        .collect();
                    match self.journal.workspace(keys.iter().map(String::as_str)) {
                        Ok(state) => self.send(Event::Replies(state.briefs)),
                        Err(e) => self.save_failed("Could not load unsent messages", e),
                    }
                    let keys: Vec<_> = self
                        .project
                        .items
                        .iter()
                        .map(|it| crate::history::name_key(&it.slug))
                        .collect();
                    match self.journal.workspace(keys.iter().map(String::as_str)) {
                        Ok(state) if state.briefs.is_empty() => {}
                        Ok(state) => self.send(Event::Names(state.briefs)),
                        Err(e) => self.save_failed("Could not load conversation names", e),
                    }
                    let slugs = self.project.items.iter().map(|item| item.slug.as_str());
                    match self.journal.workspace(slugs) {
                        Ok(state) => self.send(Event::Workspace {
                            briefs: state.briefs,
                            pinned: state.pinned,
                        }),
                        Err(error) => self.save_failed("Could not load the workspace", error),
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
                request @ (Request::Start(..) | Request::Flow(_, Action::Review(_))) => {
                    let (i, b, pair) = match request {
                        Request::Start(i, b) => (i, b, None),
                        Request::Flow(i, Action::Review(id)) => {
                            match self
                                .engine
                                .as_ref()
                                .context("No active workspace")
                                .and_then(|e| e.pair(i, &id))
                            {
                                Ok(pair) => (i, 0, Some(pair)),
                                Err(e) => {
                                    self.send(Event::Failed(format!("{e:#}")));
                                    continue;
                                }
                            }
                        }
                        _ => unreachable!(),
                    };
                    self.reviewing = true;
                    let review = self.review(i, b, pair).await;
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

    async fn review(&mut self, i: usize, b: usize, pair: Option<Pair>) -> Result<bool> {
        ensure!(
            self.project.is_available(i) && !self.project.items[i].is_chat(),
            "Choose an available component"
        );
        let item = self.project.items[i].clone();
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
        let mut bridge = Command::new("node")
            .arg("tools/browser/bridge.mjs")
            .env("TMPDIR", "/tmp")
            .env_remove("NODE_OPTIONS")
            .env_remove("VK_DRIVER_FILES")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Start the Playwright bridge from the Mark directory")?;
        let mut input = bridge.stdin.take().unwrap();
        input.write_all(format!("{config}\n").as_bytes()).await?;
        let mut lines = BufReader::new(bridge.stdout.take().unwrap()).lines();
        let slug = item.slug.clone();
        let mut health = interval(Duration::from_secs(1));
        let mut live = false;
        let mut passed = false;
        let result = async {
            loop {
                let line = tokio::select! {
                    _ = health.tick() => {
                        preview.check()?;
                        continue;
                    },
                    request = self.next_request() => {
                        match request {
                            Request::Quit => return Ok(true),
                            Request::Stop => return Ok(false),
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
                        if pair.is_some() {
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
                        input
                            .write_all(b"{\"v\":1,\"type\":\"saved\",\"ok\":true}\n")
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
        drop(input);
        // EOF asks Playwright to close its independent browser process and remove its profile.
        if timeout(Duration::from_secs(6), bridge.wait())
            .await
            .is_err()
        {
            let _ = bridge.kill().await;
        }
        drop(preview);
        result
    }
}

#[cfg(test)]
mod tests;
