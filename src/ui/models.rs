//! The model menu. Cached lists are visible only after a live client check
//! identifies the same account. A choice changes only the next explicit send, and
//! a lookup never transmits the message.
use super::accounts::{Access, account_name};
use super::*;
use crate::{
    engine::goals::Edit as GoalEdit,
    flow::Choice,
    harness::{Catalog, Model, Problem},
    subscriptions::now,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

const COUNT: usize = Provider::ALL.len();
// A list this recent is shown without asking the client again.
const FRESH: i64 = 600;
const WIDTH: f32 = 320.;

/// Something the arrow keys can stand on.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Target {
    Model(Provider, String),
    Connect(Provider),
}

pub(super) struct Models {
    pub open: bool,
    pub choices: HashMap<usize, Choice>,
    // Conversations whose model was picked by hand. The others follow the
    // last pick and the accounts that are connected.
    picked: HashSet<usize>,
    cursor: Option<Target>,
    filter: Entity<InputState>,
    scroll: ScrollHandle,
}
impl Models {
    pub fn new(window: &mut Window, cx: &mut Context<Desk>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Find a model"));
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.models.open {
                this.models.cursor = this.targets(cx).into_iter().next();
                this.models.scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        Self {
            open: false,
            choices: HashMap::new(),
            picked: HashSet::new(),
            cursor: None,
            filter,
            scroll: ScrollHandle::new(),
        }
    }
    pub fn forget(&mut self, i: usize) {
        self.choices.remove(&i);
        self.picked.remove(&i);
    }
}

#[derive(Clone, Copy)]
struct Lookup {
    id: Uuid,
    unbound: bool,
}

impl Lookup {
    fn stale(self, current: Option<&str>, answer: Option<&str>) -> bool {
        // The first limits response can identify the account while an
        // earlier model query is still running. A different or anonymous
        // answer must not displace that more recent confirmation.
        self.unbound && current.is_some() && current != answer
    }
}

/// What each client last reported, shared by every open project.
#[derive(Default)]
pub(super) struct Catalogs {
    lists: [Option<Catalog>; COUNT],
    read_at: [i64; COUNT],
    problems: [Option<Problem>; COUNT],
    loading: [Option<Lookup>; COUNT],
    account: [Option<String>; COUNT],
    // A previous list stays out of the menu until a fresh response from
    // this provider confirms the same login.
    cached: [Option<Entry>; COUNT],
    remembered: Option<Choice>,
    // The answer on its way may predate a sign-in, so ask once more.
    again: [bool; COUNT],
    last: Option<Choice>,
    path: Option<PathBuf>,
    // The saved lists have been read, or there are none.
    restored: bool,
}
impl Global for Catalogs {}
impl Catalogs {
    fn invalidate(&mut self, p: Provider) {
        let i = p.slot();
        self.lists[i] = None;
        self.account[i] = None;
        self.read_at[i] = 0;
        self.problems[i] = None;
        self.loading[i] = None;
        self.again[i] = false;
        self.cached[i] = None;
        if self
            .last
            .as_ref()
            .is_some_and(|choice| choice.provider == p)
        {
            self.last = None;
        }
        if self
            .remembered
            .as_ref()
            .is_some_and(|choice| choice.provider == p)
        {
            self.remembered = None;
        }
    }

    fn bind(&mut self, p: Provider, account: Option<String>) {
        let i = p.slot();
        if self.account[i] != account && (self.lists[i].is_some() || self.account[i].is_some()) {
            self.invalidate(p);
        }
        self.account[i] = account;
        let Some(identity) = &self.account[i] else {
            return;
        };
        let Some(saved) = self.cached[i].take() else {
            return;
        };
        if saved.account.as_ref() != Some(identity) {
            if self.remembered.as_ref().is_some_and(|c| c.provider == p) {
                self.remembered = None;
            }
            return;
        }
        if self.last.is_none() && self.remembered.as_ref().is_some_and(|c| c.provider == p) {
            self.last = self.remembered.take();
        }
        if self.lists[i].is_none() {
            self.read_at[i] = saved.at;
            self.lists[i] = Some(Catalog {
                account: saved.account,
                source: saved.source,
                models: saved.models,
            });
        }
    }

    fn request(&mut self, p: Provider, tx: &Handle) {
        let i = p.slot();
        if self.loading[i].is_some() {
            self.again[i] = true;
            return;
        }
        let id = Uuid::new_v4();
        let sent = tx.send(Request::Models(p, id)).is_ok();
        self.loading[i] = sent.then_some(Lookup {
            id,
            unbound: self.account[i].is_none(),
        });
        if !sent {
            self.problems[i] = Some(Problem::Other("The workspace has stopped".into()));
        }
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn fixture_request(&mut self, p: Provider) -> Uuid {
        let ix = p.slot();
        self.loading[ix]
            .get_or_insert_with(|| Lookup {
                id: Uuid::new_v4(),
                unbound: self.account[ix].is_none(),
            })
            .id
    }

    fn models(&self, p: Provider) -> &[Model] {
        self.lists[p.slot()]
            .as_ref()
            .map_or(&[], |list| &list.models)
    }
    pub fn access(&self, p: Provider) -> Access {
        let ix = p.slot();
        match &self.problems[ix] {
            Some(Problem::Missing(_)) => Access::Missing,
            Some(Problem::SignedOut(reason)) => Access::SignedOut(reason.clone()),
            // A list from an earlier run still works when a check fails.
            _ if self.lists[ix].is_some() => Access::Ready,
            Some(Problem::Other(reason)) => Access::Trouble(reason.clone()),
            None => Access::Unknown,
        }
    }
    /// This choice, with an effort its model offers, if the account has it.
    fn usable(&self, choice: &Choice) -> Option<Choice> {
        let model = self
            .models(choice.provider)
            .iter()
            .find(|m| m.id == choice.model)?;
        Some(Choice {
            effort: effort_for(&model.efforts, &choice.effort)?,
            ..choice.clone()
        })
    }
    fn save(&self, cx: &App) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let saved = Saved {
            last: self
                .last
                .clone()
                .filter(|c| self.account[c.provider.slot()].is_some()),
            lists: Provider::ALL
                .into_iter()
                .filter_map(|p| {
                    let list = self.lists[p.slot()].as_ref()?;
                    let account = list.account.clone()?;
                    Some(Entry {
                        account: Some(account),
                        provider: p,
                        source: list.source.clone(),
                        models: list.models.clone(),
                        at: self.read_at[p.slot()],
                    })
                })
                .collect(),
        };
        cx.background_executor()
            .spawn(async move {
                let write = || -> anyhow::Result<()> {
                    let file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
                    serde_json::to_writer(&file, &saved)?;
                    file.persist(&path)?;
                    Ok(())
                };
                if let Err(error) = write() {
                    eprintln!("Could not cache the model list: {error:#}");
                }
            })
            .detach();
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(default)]
    account: Option<String>,
    provider: Provider,
    source: String,
    models: Vec<Model>,
    at: i64,
}
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    last: Option<Choice>,
    lists: Vec<Entry>,
}

/// Read cached lists without identifying a user from cache data. Either
/// live catalog discovery or the first quota poll can verify a binding.
pub(super) fn restore(cx: &mut App) {
    let path = crate::history::private_dir("XDG_CACHE_HOME", ".cache")
        .ok()
        .map(|dir| dir.join("models.json"));
    cx.set_global(Catalogs {
        path: path.clone(),
        ..Default::default()
    });
    let task = cx.background_executor().spawn(async move {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path?)
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        // An older format reads as no list at all.
        serde_json::from_reader::<_, Saved>(file.take(2 * 1024 * 1024)).ok()
    });
    cx.spawn(async move |cx| {
        let saved = task.await.unwrap_or_default();
        cx.update(|cx| {
            let catalogs = cx.global_mut::<Catalogs>();
            catalogs.restored = true;
            catalogs.remembered = saved.last;
            for entry in saved.lists {
                let p = entry.provider;
                let ix = p.slot();
                if entry.account.is_some() && catalogs.problems[ix].is_none() {
                    catalogs.cached[ix] = Some(entry);
                    catalogs.bind(p, catalogs.account[ix].clone());
                }
            }
        });
    })
    .detach();
}

/// An explicit sign-in replaces every in-flight lookup for the old login.
pub(super) fn starting_login(provider: Provider, cx: &mut App) {
    let catalogs = cx.default_global::<Catalogs>();
    let ix = provider.slot();
    // Keep an existing signed-out message on the welcome page.
    let previous = catalogs.problems[ix]
        .take()
        .filter(|problem| matches!(problem, Problem::Missing(_) | Problem::SignedOut(_)));
    catalogs.invalidate(provider);
    catalogs.problems[ix] = previous;
    insights::connected(provider, false, None, cx);
}

pub(super) fn identified(provider: Provider, account: String, tx: &Handle, cx: &mut App) {
    let catalogs = cx.default_global::<Catalogs>();
    let ix = provider.slot();
    if catalogs.account[ix].as_ref() == Some(&account) {
        return;
    }
    catalogs.bind(provider, Some(account));
    if catalogs.loading[ix].is_none()
        && (catalogs.lists[ix].is_none() || now().saturating_sub(catalogs.read_at[ix]) > FRESH)
    {
        catalogs.request(provider, tx);
    }
}

/// Returns whether this answer is already out of date.
pub(super) fn receive(
    provider: Provider,
    id: Uuid,
    result: Result<Catalog, Problem>,
    cx: &mut App,
) -> bool {
    let ix = provider.slot();
    let catalogs = cx.default_global::<Catalogs>();
    let Some(lookup) = catalogs.loading[ix].filter(|request| request.id == id) else {
        return false;
    };
    let account = result.as_ref().ok().and_then(|list| list.account.clone());
    if std::mem::take(&mut catalogs.again[ix])
        || lookup.stale(catalogs.account[ix].as_deref(), account.as_deref())
    {
        catalogs.loading[ix] = None;
        return true;
    }
    let connected = match &result {
        Ok(_) => Some(true),
        Err(Problem::Missing(_) | Problem::SignedOut(_)) => Some(false),
        Err(Problem::Other(_)) => None,
    };
    cx.update_global::<Catalogs, _>(|catalogs, cx| {
        catalogs.loading[ix] = None;
        match result {
            Ok(list) => {
                catalogs.bind(provider, list.account.clone());
                catalogs.problems[ix] = None;
                catalogs.read_at[ix] = now();
                catalogs.lists[ix] = Some(list);
            }
            Err(problem) => {
                if connected == Some(false) {
                    // Nothing that this account offered can be used now.
                    catalogs.invalidate(provider);
                }
                catalogs.problems[ix] = Some(problem);
            }
        }
        if connected.is_some() {
            catalogs.save(cx);
        }
    });
    if let Some(connected) = connected {
        insights::connected(provider, connected, account, cx);
    }
    false
}

pub(super) fn access(p: Provider, cx: &App) -> Access {
    cx.try_global::<Catalogs>()
        .map_or(Access::Unknown, |c| c.access(p))
}

/// Keep the effort when the new model offers it, or pick a moderate one.
fn effort_for(options: &[String], wanted: &str) -> Option<String> {
    options
        .iter()
        .find(|e| *e == wanted)
        .or_else(|| options.iter().find(|e| *e == "medium"))
        .or_else(|| options.first())
        .cloned()
}

/// A model without levels only has its client's own setting. That is not
/// worth a word next to every model name.
pub(super) fn effort_label(effort: &str) -> Option<&str> {
    (!effort.is_empty() && effort != "default").then_some(effort)
}

pub(super) fn display(id: &str) -> String {
    fn title(s: &str) -> String {
        let mut chars = s.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default()
    }
    let (source, name) = id.split_once('/').unwrap_or(("", id));
    let parts = name.split('-').collect::<Vec<_>>();
    match parts.as_slice() {
        ["claude", family, major, minor] => format!("Claude {} {major}.{minor}", title(family)),
        ["gpt", number, name] => format!("GPT {number} {}", title(name)),
        ["gpt", number] => format!("GPT {number}"),
        parts if !source.is_empty() => parts
            .iter()
            .filter(|p| **p != "free")
            .map(|p| title(p))
            .collect::<Vec<_>>()
            .join(" "),
        _ => id.to_string(),
    }
}
fn name(model: &Model) -> String {
    if model.name.is_empty() || model.name == model.id {
        display(&model.id)
    } else {
        model.name.trim_end_matches(" Free").to_owned()
    }
}
fn free(model: &Model) -> bool {
    model.id.starts_with("opencode/")
}
/// What sets this model apart, in its provider's words.
fn about(model: &Model) -> String {
    let mut words = model.note.trim().to_owned();
    if !model.images {
        if !words.is_empty() && !words.ends_with('.') {
            words.push('.');
        }
        words = format!("{words} Reads text only.").trim().to_owned();
    }
    words
}

/// Every word of the query appears in the model's name or its account.
fn matches(query: &str, p: Provider, model: &Model) -> bool {
    let hay = format!("{} {} {}", name(model), model.id, account_name(p)).to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| hay.contains(word))
}

impl Desk {
    pub(super) fn choice(&self, p: Provider) -> Choice {
        if let Some(c) = self
            .models
            .choices
            .get(&self.index)
            .filter(|c| c.provider == p)
            .or_else(|| {
                self.agents
                    .panels
                    .get(&self.index)?
                    .choice
                    .as_ref()
                    .filter(|c| c.provider == p)
            })
        {
            return c.clone();
        }
        self.standard(p)
    }
    /// What the project's own profile asks for.
    fn standard(&self, p: Provider) -> Choice {
        let (model, effort) = self
            .project
            .profile
            .as_ref()
            .map(|profile| profile.agents.default_for(p))
            .unwrap_or_default();
        Choice {
            login: None,
            provider: p,
            model: model.into(),
            effort: effort.into(),
        }
    }

    /// An unsent conversation starts with the last model that was picked, or
    /// with one that a connected account really has.
    pub(super) fn settle_model(&mut self, cx: &App) {
        let i = self.index;
        if self.project.profile.is_none()
            || !self.is_chat()
            || self.has_task()
            || self.models.picked.contains(&i)
        {
            return;
        }
        let Some(catalogs) = cx.try_global::<Catalogs>() else {
            return;
        };
        let own = self.agents.provider(i);
        let first = |p: Provider| {
            let standard = self.standard(p);
            catalogs.usable(&standard).or_else(|| {
                let model = catalogs.models(p).iter().find(|m| !m.efforts.is_empty())?;
                Some(Choice {
                    login: None,
                    provider: p,
                    model: model.id.clone(),
                    effort: effort_for(&model.efforts, &standard.effort)?,
                })
            })
        };
        let choice = catalogs
            .last
            .as_ref()
            .and_then(|last| catalogs.usable(last))
            .or_else(|| first(own))
            .or_else(|| {
                // Wait for an answer before leaving the usual account.
                catalogs
                    .access(own)
                    .closed()
                    .then(|| Provider::ALL.into_iter().find_map(first))
                    .flatten()
            });
        if let Some(choice) = choice {
            self.agents.set_provider(i, choice.provider);
            if choice == self.standard(choice.provider) {
                self.models.choices.remove(&i);
            } else {
                self.models.choices.insert(i, choice);
            }
        }
    }

    pub(super) fn supports_views(&self, p: Provider, cx: &App) -> bool {
        if p == Provider::OpenCode {
            return false;
        }
        let choice = self.choice(p);
        cx.try_global::<Catalogs>()
            .and_then(|lists| lists.models(p).iter().find(|m| m.id == choice.model))
            .is_none_or(|model| model.images)
    }

    pub(super) fn reviewer_owner(&self, action: &Action, cx: &App) -> Option<String> {
        let review = match action {
            Action::Chat(_, text)
            | Action::Create(_, text)
            | Action::Continue(_, text)
            | Action::Enqueue(text)
            | Action::Resume(text) => crate::harness::delegation::instruction(text)
                .grant
                .reviews(),
            Action::Goal(_, GoalEdit::Run | GoalEdit::Unlimit) => self
                .agents
                .panels
                .get(&self.index)?
                .goal
                .as_ref()?
                .team
                .reviews(),
            _ => false,
        };
        if !review {
            return None;
        }
        cx.try_global::<Catalogs>()?.account[Provider::Claude.slot()].clone()
    }

    pub(super) fn model_request(&self, action: Action, cx: &App) -> Request {
        let p = match &action {
            Action::Chat(p, _)
            | Action::Create(p, _)
            | Action::Continue(p, _)
            | Action::AnalyzeVisual(_, p) => Some(*p),
            Action::Resume(_)
            | Action::Compact
            | Action::Goal(_, GoalEdit::Run | GoalEdit::Unlimit) => {
                self.agents.panels.get(&self.index).and_then(|p| p.provider)
            }
            _ => None,
        };
        let choice = self
            .models
            .choices
            .get(&self.index)
            .or_else(|| self.agents.panels.get(&self.index)?.choice.as_ref());
        let known = choice.filter(|c| Some(c.provider) == p);
        if let Some(provider) = p
            && matches!(
                action,
                Action::Chat(..)
                    | Action::Create(..)
                    | Action::Continue(..)
                    | Action::AnalyzeVisual(..)
            )
            && let Some(owner) = cx
                .try_global::<Catalogs>()
                .and_then(|lists| lists.account[provider.slot()].as_ref())
        {
            let mut selected = known.cloned().unwrap_or_else(|| self.standard(provider));
            if !selected.model.is_empty() {
                selected.login = Some(owner.clone());
                return Request::ModelFlow(self.index, selected, action);
            }
        }
        match known {
            Some(c) => Request::ModelFlow(self.index, c.clone(), action),
            None => Request::Flow(self.index, action),
        }
    }

    /// Read the lists that are missing or old, or all of them with `force`.
    pub(super) fn fetch_models(&mut self, force: bool, cx: &mut Context<Self>) {
        for provider in Provider::ALL {
            if accounts::signing_in(provider, cx) {
                continue;
            }
            let catalogs = cx.default_global::<Catalogs>();
            let ix = provider.slot();
            let stale =
                catalogs.lists[ix].is_none() || now().saturating_sub(catalogs.read_at[ix]) > FRESH;
            if catalogs.loading[ix].is_none() && (force || stale) {
                self.fetch_model_list(provider, cx);
            }
        }
    }
    /// Ask one client again, even while an earlier answer is on its way.
    pub(super) fn fetch_model_list(&mut self, provider: Provider, cx: &mut Context<Self>) {
        if !accounts::signing_in(provider, cx) {
            cx.default_global::<Catalogs>().request(provider, &self.tx);
        }
        cx.notify();
    }
    /// Ready the menu before anyone opens it. Waits for the saved lists.
    pub(super) fn preload_models(&mut self, cx: &mut Context<Self>) -> bool {
        let ready = cx
            .try_global::<Catalogs>()
            .is_some_and(|catalogs| catalogs.restored);
        if ready {
            self.fetch_models(false, cx);
        }
        ready
    }

    pub(super) fn toggle_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.models.open {
            self.models.open = false;
            self.focus_composer(window, cx);
            cx.notify();
            return;
        }
        if self.project.profile.is_none() || !self.may_choose_model() {
            return;
        }
        self.dismiss(window, cx);
        self.models.open = true;
        self.models.filter.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        self.fetch_models(false, cx);
        let current = self.choice(self.agents.provider(self.index));
        self.models.cursor = Some(Target::Model(current.provider, current.model));
        self.show_cursor(cx);
        cx.notify();
    }

    fn query(&self, cx: &App) -> String {
        self.models.filter.read(cx).value().trim().to_owned()
    }

    /// The models of one account that match the filter.
    fn listed(&self, p: Provider, cx: &App) -> Vec<(usize, Model)> {
        let query = self.query(cx);
        cx.try_global::<Catalogs>()
            .map(|catalogs| {
                catalogs
                    .models(p)
                    .iter()
                    .enumerate()
                    .filter(|(_, model)| matches(&query, p, model))
                    .map(|(ix, model)| (ix, model.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every row that can be chosen, from top to bottom.
    fn targets(&self, cx: &App) -> Vec<Target> {
        let connect = self.query(cx).is_empty();
        Provider::ALL
            .into_iter()
            .flat_map(|p| {
                let mut rows: Vec<_> = self
                    .listed(p, cx)
                    .into_iter()
                    .filter(|(_, model)| !model.efforts.is_empty())
                    .map(|(_, model)| Target::Model(p, model.id))
                    .collect();
                if connect && access(p, cx).closed() {
                    rows.push(Target::Connect(p));
                }
                rows
            })
            .collect()
    }

    /// Bring the highlighted row into view. Names of accounts are rows too.
    fn show_cursor(&self, cx: &App) {
        let targets = self.targets(cx);
        let Some(at) = targets
            .iter()
            .position(|t| Some(t) == self.models.cursor.as_ref())
        else {
            return;
        };
        let mut headings = 0;
        let mut last = None;
        for target in &targets[..=at] {
            if let Target::Model(p, _) = target
                && last != Some(p)
            {
                last = Some(p);
                headings += 1;
            }
        }
        // The first model also shows the name above it.
        self.models
            .scroll
            .scroll_to_item(if at == 0 { 0 } else { at + headings });
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if self.agents.provider(self.index) != choice.provider {
            self.extensions = Default::default();
        }
        self.agents.set_provider(self.index, choice.provider);
        self.models.picked.insert(self.index);
        self.models.choices.insert(self.index, choice.clone());
        cx.default_global::<Catalogs>();
        cx.update_global::<Catalogs, _>(|catalogs, cx| {
            catalogs.last = Some(choice);
            catalogs.save(cx);
        });
        cx.notify();
    }

    fn pick(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Connect(p) => return self.connect(p, window, cx),
            Target::Model(provider, model) => {
                let effort = self.choice(self.agents.provider(self.index)).effort;
                let choice = cx.try_global::<Catalogs>().and_then(|catalogs| {
                    catalogs.usable(&Choice {
                        login: None,
                        provider,
                        model,
                        effort,
                    })
                });
                if let Some(choice) = choice {
                    self.choose(choice, cx);
                }
            }
        }
        self.models.open = false;
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Returns whether the key was used. The filter takes the others.
    pub(super) fn model_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let empty = self.models.filter.read(cx).value().is_empty();
        if !self.models.open || (key.modifiers.control && key.key == "m") {
            self.toggle_models(window, cx);
            return true;
        }
        match key.key.as_str() {
            "escape" if !empty => {
                self.models
                    .filter
                    .update(cx, |field, cx| field.set_value("", window, cx));
                self.models.cursor = self.targets(cx).into_iter().next();
                cx.notify();
            }
            "escape" => self.toggle_models(window, cx),
            "enter" => {
                if let Some(target) = self.models.cursor.clone()
                    && self.targets(cx).contains(&target)
                {
                    self.pick(target, window, cx);
                }
            }
            "up" | "down" => {
                let targets = self.targets(cx);
                if targets.is_empty() {
                    return true;
                }
                let at = targets
                    .iter()
                    .position(|t| Some(t) == self.models.cursor.as_ref());
                let next = match (at, key.key.as_str()) {
                    (None, _) => 0,
                    (Some(at), "up") => (at + targets.len() - 1) % targets.len(),
                    (Some(at), _) => (at + 1) % targets.len(),
                };
                self.models.cursor = Some(targets[next].clone());
                self.show_cursor(cx);
                cx.notify();
            }
            "left" | "right" if empty => {
                let mut choice = self.choice(self.agents.provider(self.index));
                let efforts = self.efforts(&choice, cx);
                if let Some(at) = efforts.iter().position(|e| *e == choice.effort) {
                    let next = if key.key == "left" {
                        at.saturating_sub(1)
                    } else {
                        (at + 1).min(efforts.len() - 1)
                    };
                    if next != at {
                        choice.effort = efforts[next].clone();
                        self.choose(choice, cx);
                    }
                }
            }
            "tab" => {}
            _ => return false,
        }
        true
    }

    fn efforts(&self, choice: &Choice, cx: &App) -> Vec<String> {
        cx.try_global::<Catalogs>()
            .and_then(|catalogs| {
                catalogs
                    .models(choice.provider)
                    .iter()
                    .find(|m| m.id == choice.model)
            })
            .map(|m| m.efforts.clone())
            .unwrap_or_default()
    }

    /// The name of a model as its account reports it.
    pub(super) fn model_name(&self, choice: &Choice, cx: &App) -> String {
        if choice.model.is_empty() {
            return "Choose a model".into();
        }
        cx.try_global::<Catalogs>()
            .and_then(|catalogs| {
                catalogs
                    .models(choice.provider)
                    .iter()
                    .find(|m| m.id == choice.model)
            })
            .map_or_else(|| display(&choice.model), name)
    }

    pub(super) fn picker(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.agents.provider(self.index);
        let c = self.choice(selected);
        let open = self.models.open;
        div()
            .relative()
            .min_w_0()
            .child(
                row()
                    .id("model-picker")
                    .min_w_0()
                    .max_w_full()
                    .role(Role::Button)
                    .aria_label("Choose model and effort")
                    .aria_expanded(open)
                    .test_support()
                    .tab_index(0)
                    .h(px(ROW))
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .text_size(px(META))
                    .text_color(rgb(BODY))
                    .when(open, |r| r.bg(rgb(SELECTED)))
                    .hover(|r| r.bg(rgb(SELECTED)))
                    .focus_visible(|r| r.bg(rgb(SELECTED)))
                    .child(
                        div()
                            .max_w(px(200.))
                            .min_w_0()
                            .truncate()
                            .child(self.model_name(&c, cx)),
                    )
                    .children(
                        effort_label(&c.effort).map(|effort| text(effort.to_owned(), META, MUTED)),
                    )
                    .child(icon(IconName::ChevronDown, 12., MUTED))
                    .when(!open, |r| {
                        r.tooltip(|w, cx| Tooltip::new("Model and effort  Ctrl M").build(w, cx))
                    })
                    .on_click(cx.listener(|this, event, window, cx| {
                        if !this.just_shut(event) {
                            this.toggle_models(window, cx)
                        }
                    })),
            )
            .when(open, |el| {
                el.child(
                    div().absolute().bottom(px(ROW + 6.)).right_0().child(
                        // Above the button, or as close as a small window allows.
                        deferred(
                            anchored()
                                .anchor(Anchor::BottomRight)
                                .snap_to_window_with_margin(px(8.))
                                .child(appear("model-menu-in", self.model_menu(cx))),
                        )
                        .with_priority(2),
                    ),
                )
            })
    }

    /// One account: its name, then its models or the way to connect it.
    fn model_group(
        &self,
        provider: Provider,
        current: &Choice,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let searching = !self.query(cx).is_empty();
        let access = access(provider, cx);
        let models = self.listed(provider, cx);
        if searching && models.is_empty() {
            return rows;
        }
        if access.closed() {
            // One row says which account and what to do about it.
            let target = Target::Connect(provider);
            let on = self.models.cursor.as_ref() == Some(&target);
            let label = format!("Connect {}…", account_name(provider));
            rows.push(
                item(format!("connect-model-{provider:?}"), label.clone(), on)
                    .mt_1()
                    .child(label)
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.pick(target.clone(), window, cx)
                        }),
                    )
                    .test_support()
                    .into_any_element(),
            );
            return rows;
        }
        let elsewhere = self
            .agents
            .panels
            .get(&self.index)
            .filter(|t| t.can_resume)
            .and_then(|t| t.provider)
            .is_some_and(|p| p != provider);
        let note = match &access {
            Access::Ready if elsewhere => Some("Starts a new session".to_owned()),
            Access::Ready
                if cx
                    .try_global::<Catalogs>()
                    .is_some_and(|lists| lists.problems[provider.slot()].is_some()) =>
            {
                Some("Last known models".to_owned())
            }
            Access::Unknown => Some("Reading models".into()),
            Access::Trouble(reason) => Some(reason.clone()),
            _ => None,
        };
        rows.push(
            row()
                .h(px(28.))
                .px_2()
                .flex_shrink_0()
                .child(
                    caption(account_name(provider))
                        .font_weight(FontWeight::MEDIUM)
                        .flex_shrink_0(),
                )
                .child(div().flex_1())
                .children(note.map(|note| {
                    text(
                        note.lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(120)
                            .collect::<String>(),
                        META,
                        if matches!(access, Access::Trouble(_)) {
                            AMBER
                        } else {
                            MUTED
                        },
                    )
                    .min_w_0()
                    .truncate()
                }))
                .into_any_element(),
        );
        for (ix, model) in models {
            let selected = provider == current.provider && model.id == current.model;
            let enabled = !model.efforts.is_empty();
            let target = Target::Model(provider, model.id.clone());
            let on = self.models.cursor.as_ref() == Some(&target);
            let name = name(&model);
            rows.push(
                item(format!("pick-model-{provider:?}-{ix}"), name.clone(), on)
                    .aria_selected(selected)
                    .text_color(rgb(match (enabled, on || selected) {
                        (false, _) => FAINT,
                        (true, true) => INK,
                        (true, false) => BODY,
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(free(&model), |r| r.child(caption("Free")))
                    .child(
                        div()
                            .size(px(14.))
                            .flex_shrink_0()
                            .when(selected, |r| r.child(icon(IconName::Check, 14., INK))),
                    )
                    .when(enabled, |r| {
                        // The pointer and the arrow keys share one highlight.
                        r.on_mouse_move(cx.listener({
                            let target = target.clone();
                            move |this, _, _, cx| {
                                if this.models.cursor.as_ref() != Some(&target) {
                                    this.models.cursor = Some(target.clone());
                                    cx.notify();
                                }
                            }
                        }))
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.pick(target.clone(), window, cx),
                        ))
                    })
                    .test_support()
                    .into_any_element(),
            );
        }
        rows
    }

    fn model_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choice = self.choice(self.agents.provider(self.index));
        let rows = Provider::ALL
            .into_iter()
            .flat_map(|p| self.model_group(p, &choice, cx))
            .collect::<Vec<_>>();
        let none = rows.is_empty();
        let list = column()
            .id("catalog-model-list")
            .max_h(px(332.))
            .overflow_y_scroll()
            .track_scroll(&self.models.scroll)
            .p_1()
            .children(rows)
            .when(none, |l| {
                l.child(caption("No model with that name").px_2().py(px(6.)))
            });
        let words = match &self.models.cursor {
            Some(Target::Model(p, id)) => cx
                .try_global::<Catalogs>()
                .and_then(|c| c.models(*p).iter().find(|m| m.id == *id))
                .map(about)
                .unwrap_or_default(),
            _ => String::new(),
        };
        let mut efforts = row().gap(px(2.)).flex_wrap();
        let levels = self.efforts(&choice, cx);
        // A single level is not a choice.
        let fixed = levels.len() < 2;
        for e in levels.into_iter().filter(|_| !fixed) {
            let on = choice.effort == e;
            let next = Choice {
                effort: e.clone(),
                ..choice.clone()
            };
            efforts = efforts.child(
                div()
                    .id(SharedString::from(format!("effort-{e}")))
                    .role(Role::Button)
                    .aria_label(format!("{e} effort"))
                    .aria_selected(on)
                    .h(px(24.))
                    .px(px(7.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_size(px(META))
                    .cursor_pointer()
                    .text_color(rgb(if on { INK } else { MUTED }))
                    .when(on, |r| r.bg(rgb(SELECTED)))
                    .hover(|r| r.text_color(rgb(INK)))
                    .child(e)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(next.clone(), cx)))
                    .test_support(),
            );
        }
        let loading = cx
            .try_global::<Catalogs>()
            .is_some_and(|c| c.loading.iter().any(Option::is_some));
        surface()
            .id("model-menu")
            .w(px(WIDTH))
            .on_mouse_down_out(cx.listener(|this, event, _, cx| this.shut(event, cx)))
            .child(
                row()
                    .h(px(38.))
                    .pl_3()
                    .pr(px(6.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(icon(IconName::Search, 14., MUTED))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.models.filter)
                                .appearance(false)
                                .text_size(px(UI))
                                .px_0()
                                .id("model-filter")
                                .aria_label("Find a model"),
                        ),
                    )
                    .child(
                        tool("reload-models", IconName::RefreshCw, "Read the lists again")
                            .disabled(loading)
                            .on_click(cx.listener(|this, _, _, cx| this.fetch_models(true, cx))),
                    ),
            )
            .child(list)
            .child(
                // Two lines are always reserved, so moving through the list
                // never changes the height of the menu.
                column()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .px_3()
                    .pt_2()
                    .pb(px(6.))
                    .gap(px(6.))
                    .child(
                        caption(words)
                            .h(px(34.))
                            .line_height(px(17.))
                            .overflow_hidden()
                            .line_clamp(2),
                    )
                    .child(
                        row()
                            .min_h(px(24.))
                            .child(
                                caption(if fixed { "No effort levels" } else { "Effort" })
                                    .flex_shrink_0(),
                            )
                            .child(efforts.flex_1()),
                    ),
            )
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, efforts: &[&str]) -> Model {
        Model {
            id: id.into(),
            efforts: efforts.iter().map(|e| e.to_string()).collect(),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn changing_model_keeps_a_supported_effort() {
        let options = ["low", "medium", "high"].map(String::from);
        assert_eq!(effort_for(&options, "high").as_deref(), Some("high"));
        assert_eq!(effort_for(&options, "ultra").as_deref(), Some("medium"));
        assert_eq!(effort_for(&options[..1], "ultra").as_deref(), Some("low"));
        assert_eq!(effort_for(&[], "high"), None);
    }

    #[::core::prelude::v1::test]
    fn models_are_named_and_found_by_the_words_people_use() {
        assert_eq!(display("claude-opus-5-6"), "Claude Opus 5.6");
        assert_eq!(display("gpt-6.2-astra"), "GPT 6.2 Astra");
        assert_eq!(display("opencode-go/kimi-k3"), "Kimi K3");
        assert_eq!(display("opencode/hy4-flash-free"), "Hy4 Flash");
        let astra = model("gpt-6.2-astra", &["high"]);
        for query in ["", "astra", "gpt 6.2", "chatgpt ASTRA"] {
            assert!(matches(query, Provider::Codex, &astra), "{query}");
        }
        assert!(!matches("opus", Provider::Codex, &astra));
        let note = Model {
            note: "Fast and small".into(),
            ..astra
        };
        assert_eq!(about(&note), "Fast and small. Reads text only.");
    }

    #[::core::prelude::v1::test]
    fn a_first_quota_reply_binds_models_without_a_stale_account_overwrite() {
        let p = Provider::Codex;
        let i = p.slot();
        let mut catalogs = Catalogs::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        catalogs.request(p, &tx);
        let Ok(Request::Models(_, id)) = rx.try_recv() else {
            panic!("expected a model query")
        };
        catalogs.bind(p, Some("confirmed".into()));
        let initial = catalogs.loading[i].take().unwrap();
        assert_eq!(initial.id, id);
        assert!(initial.stale(catalogs.account[i].as_deref(), Some("previous")));
        assert!(initial.stale(catalogs.account[i].as_deref(), None));
        assert!(!initial.stale(catalogs.account[i].as_deref(), Some("confirmed")));
        // A lookup issued *after* binding can still observe a real switch.
        catalogs.request(p, &tx);
        let fresh = catalogs.loading[i].unwrap();
        assert_ne!(fresh.id, id);
        assert!(!fresh.stale(catalogs.account[i].as_deref(), Some("changed")));
        catalogs.bind(p, Some("changed".into()));
        assert!(catalogs.loading[i].is_none());
    }

    #[::core::prelude::v1::test]
    fn only_a_matching_live_identity_unlocks_cached_models_and_preferences() {
        let p = Provider::Claude;
        let i = p.slot();
        let old = Choice {
            login: None,
            provider: p,
            model: "previous".into(),
            effort: "high".into(),
        };
        for account in ["old", "new"] {
            let mut catalogs = Catalogs {
                remembered: Some(old.clone()),
                ..Default::default()
            };
            catalogs.cached[i] = Some(Entry {
                account: Some("old".into()),
                provider: p,
                source: "fixture".into(),
                models: vec![model("previous", &["high"])],
                at: now(),
            });
            catalogs.bind(p, None);
            assert!(catalogs.models(p).is_empty() && catalogs.last.is_none());
            catalogs.bind(p, Some(account.into()));
            assert_eq!(catalogs.usable(&old).is_some(), account == "old");
            assert_eq!(catalogs.last.is_some(), account == "old");
            catalogs.bind(p, Some("another".into()));
            assert!(catalogs.models(p).is_empty() && catalogs.last.is_none());
        }
    }

    #[::core::prelude::v1::test]
    fn a_failed_check_keeps_the_list_and_a_lost_sign_in_does_not_offer_it() {
        let mut catalogs = Catalogs::default();
        let p = Provider::Claude;
        assert_eq!(catalogs.access(p), Access::Unknown);
        catalogs.problems[p.slot()] = Some(Problem::Other("offline".into()));
        assert!(matches!(catalogs.access(p), Access::Trouble(_)));
        catalogs.lists[p.slot()] = Some(Catalog {
            account: None,
            source: "Fixture".into(),
            models: vec![model("claude-opus-5-6", &["low", "high"])],
        });
        assert_eq!(catalogs.access(p), Access::Ready);
        catalogs.problems[p.slot()] = Some(Problem::SignedOut("Sign in".into()));
        assert!(catalogs.access(p).closed());
        let choice = |effort: &str| Choice {
            login: None,
            provider: p,
            model: "claude-opus-5-6".into(),
            effort: effort.into(),
        };
        assert_eq!(catalogs.usable(&choice("max")), Some(choice("low")));
        assert_eq!(
            catalogs.usable(&Choice {
                model: "claude-gone-1-0".into(),
                ..choice("low")
            }),
            None
        );
    }
}
