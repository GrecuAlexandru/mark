//! What each conversation or component task can do next, and what it sends.
use super::*;
#[path = "conversation.rs"]
pub(super) mod conversation;
use conversation::Conversation;

pub(super) fn count_label(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Confirm {
    Session(uuid::Uuid, Box<Action>),
    Inspect(String),
    Check(String),
    Undo,
    Archive,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Followup {
    Resume,
    Steer,
    Queue,
    Start(Provider),
}

pub(super) struct Patch {
    pub(super) key: uuid::Uuid,
    pub(super) path: String,
    pub(super) value: Option<Result<String, String>>,
    pub(super) visible: usize,
}

/// The parts of a panel that change what the window offers. Streamed text
/// and counters are left out, so most updates repaint one region.
#[derive(PartialEq)]
pub(super) struct Shape<'a> {
    phase: Phase,
    status: &'a str,
    can: [bool; 7],
    approval: Option<&'a (String, String)>,
    pending: Option<&'a String>,
    participants: &'a [crate::flow::Participant],
    tickets: &'a [(String, String)],
    designs: &'a [crate::design::Summary],
    scheduled: bool,
    uncertain: bool,
    can_compact: bool,
    problem: bool,
    unknown_owner: Option<uuid::Uuid>,
    goal: Option<&'a crate::engine::goals::Goal>,
    goal_running: bool,
    goal_turn: Option<&'a str>,
    replaces_goal: bool,
    workspace: Option<&'a String>,
    revisions: Vec<(&'a str, bool)>,
    choice: Option<&'a crate::flow::Choice>,
    provider: Option<Provider>,
    visual: Option<(&'a String, bool)>,
    empty: bool,
    metered: bool,
}
impl<'a> Shape<'a> {
    pub(super) fn of(p: &'a Panel) -> Self {
        Self {
            phase: p.phase,
            status: &p.status,
            can: [
                p.can_queue,
                p.can_resume,
                p.can_steer,
                p.can_undo,
                p.can_check,
                p.needs_check,
                p.meter_at.is_some(),
            ],
            approval: p.approval.as_ref(),
            pending: p.pending.as_ref(),
            participants: &p.participants,
            tickets: &p.tickets,
            designs: &p.designs,
            scheduled: p.scheduled,
            uncertain: p.uncertain,
            can_compact: p.can_compact,
            problem: p.problem,
            unknown_owner: p.unknown_owner,
            goal: p.goal.as_deref(),
            goal_running: p.goal_running,
            goal_turn: p.goal_turn.as_deref(),
            replaces_goal: p.replaces_goal,
            workspace: p.workspace.as_ref(),
            revisions: p
                .revisions
                .iter()
                .map(|v| (v.id.as_str(), v.reviewed))
                .collect(),
            choice: p.choice.as_ref(),
            provider: p.provider,
            visual: p.visual.as_ref().map(|v| (&v.ids[1], v.historical())),
            empty: p.timeline.is_empty(),
            metered: p.metrics.is_some(),
        }
    }
}

// Conversations keep their scroll position and expanded rows while you work
// elsewhere. The least recently used ones are dropped.
const PARKED: usize = 8;

pub(super) struct AgentUi {
    pub(super) thread: Conversation,
    parked: Vec<(usize, Conversation)>,
    pub(super) patch: Option<Patch>,
    pub(super) panels: HashMap<usize, Panel>,
    providers: HashMap<usize, Provider>,
    pub(super) reply: Entity<TextareaState>,
    pub(super) unsent: HashMap<usize, String>,
    pub(super) confirm: Option<Confirm>,
    pub(super) dialog_focus: FocusHandle,
    pub(super) cancel_focus: FocusHandle,
    pub(super) confirm_focus: FocusHandle,
    pub(super) focus_cancel: bool,
    pub(super) edit_brief: bool,
    pub(super) local: bool,
    pub(super) copied: bool,
    pub(super) error: Option<String>,
}

pub(super) fn active(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Queued | Phase::Running | Phase::Checking | Phase::Applying
    )
}

pub(super) fn editable(p: &Panel) -> bool {
    !p.legacy && !active(p.phase) && !matches!(p.phase, Phase::Applied | Phase::Conflict)
}

pub(super) fn status(p: &Panel) -> (&'static str, u32) {
    if p.approval.is_some() {
        return ("Needs you", AMBER);
    }
    match p.phase {
        Phase::Idle => ("Idle", MUTED),
        Phase::Queued => ("Queued", FOCUS),
        Phase::Running => ("Running", FOCUS),
        Phase::Checking => ("Checking", FOCUS),
        Phase::Applying => ("Applying", FOCUS),
        Phase::Paused => ("Paused", AMBER),
        Phase::Ready => ("Ready", MUTED),
        Phase::Applied if p.needs_check => ("Needs verification", AMBER),
        Phase::Applied => ("Applied", MUTED),
        Phase::Failed => ("Failed", WARN),
        Phase::Conflict => ("Conflict", WARN),
        Phase::Undone => ("Undone", MUTED),
    }
}

pub(super) fn provider_name(p: Provider) -> &'static str {
    match p {
        Provider::Codex => "Codex",
        Provider::Claude => "Claude",
        Provider::OpenCode => "OpenCode",
    }
}

impl AgentUi {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Desk>) -> Self {
        let reply = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Send a follow-up")
        });
        cx.subscribe_in(
            &reply,
            window,
            |this, field, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if this.loaded {
                        uploads::refresh(field, cx);
                        this.save_reply(this.index, field.read(cx).value().to_string());
                    }
                }
                InputEvent::PressEnter { shift: false, .. }
                    if this.loaded && !field.read(cx).value().trim().is_empty() =>
                {
                    this.submit_followup(window, cx)
                }
                _ => {}
            },
        )
        .detach();
        Self {
            thread: Conversation::default(),
            parked: Vec::new(),
            panels: HashMap::new(),
            patch: None,
            providers: HashMap::new(),
            reply,
            unsent: HashMap::new(),
            confirm: None,
            dialog_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle().tab_stop(true),
            confirm_focus: cx.focus_handle().tab_stop(true),
            focus_cancel: false,
            edit_brief: false,
            local: false,
            copied: false,
            error: None,
        }
    }

    pub(super) fn switch(
        &mut self,
        from: usize,
        to: usize,
        window: &mut Window,
        cx: &mut Context<Desk>,
    ) {
        let message = self.reply.read(cx).value().to_string();
        if !message.is_empty() {
            self.unsent.insert(from, message);
        } else {
            self.unsent.remove(&from);
        }
        let next = self.unsent.remove(&to).unwrap_or_default();
        self.reply
            .update(cx, |s, cx| s.set_value(uploads::content(next), window, cx));
        let next = self
            .parked
            .iter()
            .position(|(i, _)| *i == to)
            .map(|at| self.parked.remove(at).1)
            .unwrap_or_default();
        let left = std::mem::replace(&mut self.thread, next);
        self.parked.push((from, left));
        if self.parked.len() > PARKED {
            self.parked.remove(0);
        }
        self.confirm = None;
        self.edit_brief = false;
        self.local = false;
        self.copied = false;
    }

    pub(super) fn evict(&mut self, i: usize) {
        if let Some(panel) = self.panels.get_mut(&i) {
            panel.timeline = Default::default();
        }
        // The worker pins active and queued tasks, so it can evict a thread
        // that is still in the desktop's smaller recently viewed list.
        if let Some((_, thread)) = self.parked.iter_mut().find(|(ix, _)| *ix == i) {
            thread.evict();
        }
    }

    pub(super) fn receive_diff(&mut self, token: uuid::Uuid, value: Result<String, String>) {
        if let Some(patch) = &mut self.patch
            && patch.key == token
        {
            patch.value = Some(value);
        }
    }

    pub(super) fn status(&self, i: usize) -> Option<(&'static str, u32)> {
        self.panels
            .get(&i)
            .filter(|p| p.phase != Phase::Idle)
            .map(status)
    }

    pub(super) fn set_provider(&mut self, i: usize, p: Provider) {
        self.providers.insert(i, p);
    }

    pub(super) fn provider(&self, i: usize) -> Provider {
        self.providers.get(&i).copied().unwrap_or_else(|| {
            if self.panels.get(&i).is_some_and(|p| p.workspace.is_some()) {
                Provider::Claude
            } else {
                Provider::Codex
            }
        })
    }
}

impl Desk {
    pub(super) fn save_reply(&mut self, i: usize, value: String) {
        if self.tx.send(Request::Reply(i, value)).is_err() {
            self.agents.error = Some("The worker closed. Copy your message before leaving.".into());
        }
    }

    pub(super) fn has_task(&self) -> bool {
        self.project.profile.is_some()
            && self.agents.panels.get(&self.index).is_some_and(|p| {
                !matches!(p.phase, Phase::Idle | Phase::Failed | Phase::Paused)
                    || p.legacy
                    || p.workspace.is_some()
                    || p.can_resume
                    || !p.revisions.is_empty()
            })
    }

    pub(super) fn latest_revision(&self, id: &str) -> bool {
        self.agents
            .panels
            .get(&self.index)
            .and_then(|p| p.revisions.last())
            .is_some_and(|v| v.id == id)
    }

    pub(super) fn receive_panel(
        &mut self,
        i: usize,
        panel: Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if i >= self.project.items.len() {
            return;
        }
        if i == self.index {
            let cleared = panel.timeline.is_empty()
                && self
                    .agents
                    .panels
                    .get(&i)
                    .is_some_and(|old| !old.timeline.is_empty());
            if cleared {
                // Archived, or replaced by a new task.
                self.agents.thread = Conversation::default();
            } else if self.agents.thread.agent.as_ref().is_some_and(|agent| {
                !agent.is_empty()
                    && !panel.participants.iter().any(|child| &child.id == agent)
                    && !panel.timeline.iter().any(|line| line.identity() == agent)
            }) {
                self.agents.thread.show(None);
            }
            self.update_conversation(&panel);
            // An owner confirmation always describes the exact panel they just saw.
            self.agents.confirm = None;
            if panel.phase == Phase::Idle && self.has_task() {
                self.agents.edit_brief = false;
                if self.loaded && !self.agents.reply.read(cx).value().is_empty() {
                    self.save_reply(i, String::new());
                }
                self.agents
                    .reply
                    .update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        if self.project.items[i].is_chat()
            && let Some(provider) = panel.provider
        {
            // The component reviewer default does not apply to a restored chat.
            self.agents.providers.entry(i).or_insert(provider);
        }
        if panel.workspace.is_some()
            && !self.project.items[i].is_chat()
            && self
                .agents
                .panels
                .get(&i)
                .is_none_or(|old| old.workspace.is_none())
        {
            // A new component defaults to the reviewer. Discovery preserves the chosen agent.
            if !self.models.choices.contains_key(&i) {
                self.agents.providers.remove(&i);
            }
        }
        if panel.phase == Phase::Idle && self.agents.status(i).is_some() {
            if self.agents.unsent.remove(&i).is_some() && self.loaded {
                self.save_reply(i, String::new());
            }
            if self.agents.panels[&i].workspace.is_some() {
                self.agents.providers.remove(&i);
                self.models.forget(i);
            }
        }
        if i != self.index {
            for (_, thread) in self.agents.parked.iter_mut().filter(|(ix, _)| *ix == i) {
                thread.changed();
            }
        }
        self.agents.panels.insert(i, panel);
    }

    pub(super) fn command(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        if self.uploading()
            && matches!(
                action,
                Action::Chat(..)
                    | Action::Create(..)
                    | Action::Continue(..)
                    | Action::Resume(..)
                    | Action::Enqueue(..)
                    | Action::Steer(..)
                    | Action::SteerGoal { .. }
                    | Action::Child(_, Some(_))
            )
        {
            return false;
        }
        if let Some(panel) = self.agents.panels.get(&self.index)
            && let Some(nonce) = panel.unknown_owner
            && action.reuses_session(panel.goal.as_deref())
        {
            self.agents.confirm = Some(Confirm::Session(nonce, Box::new(action)));
            self.agents.focus_cancel = true;
            cx.notify();
            return false;
        }
        self.dispatch_command(action, None, cx)
    }

    pub(super) fn confirm_session(
        &mut self,
        nonce: uuid::Uuid,
        action: &Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reply = matches!(action, Action::Resume(text) if !text.is_empty());
        if let Action::Resume(text) = action
            && reply
            && self.agents.reply.read(cx).value().as_ref() != text
        {
            self.agents.error = Some("The message changed. Review it and send it again.".into());
            self.restore_focus(window, cx);
            cx.notify();
            return;
        }
        if self.dispatch_command(action.clone(), Some(nonce), cx) && reply {
            self.agents
                .reply
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.agents.thread.show(None);
            self.agents.thread.latest();
        }
        self.restore_focus(window, cx);
    }

    fn dispatch_command(
        &mut self,
        action: Action,
        confirmed: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut request = self.request_with_extension(action, cx);
        if let Some(nonce) = confirmed {
            let wrap = |action| Action::ConfirmSession(nonce, Box::new(action));
            request = match request {
                Request::Flow(i, a) => Request::Flow(i, wrap(a)),
                Request::ModelFlow(i, choice, a) => Request::ModelFlow(i, choice, wrap(a)),
                _ => unreachable!("Only conversation actions can resume a session"),
            };
        }
        let sent = self.tx.send(request).is_ok();
        if !sent {
            self.agents.error = Some("The worker closed. Restart Mark to reconnect.".into());
        }
        cx.notify();
        sent
    }

    pub(super) fn jump_to(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project.items[i].is_chat() && !self.visible.contains(&i) {
            self.pinned_only = false;
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
            self.visible = self.available_components();
        }
        self.select(i, window, cx);
        self.focus.focus(window, cx);
    }

    /// Go on typing where the conversation takes text, or keep shortcuts alive.
    pub(super) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.goal_editor.is_some() || self.git.is_some() || self.extensions.showing() {
            self.focus.focus(window, cx);
            return;
        }
        let typing = self.is_chat()
            && self.agents.confirm.is_none()
            && self.capture.is_none()
            && !self.view_only();
        if typing {
            self.focus_composer(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.profile.is_none() || !self.loaded {
            self.focus.focus(window, cx);
            return;
        }
        let field = if self.has_task() && !self.agents.edit_brief {
            &self.agents.reply
        } else {
            &self.brief
        };
        field.update(cx, |field, cx| field.focus(window, cx));
    }

    pub(super) fn send_message(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.loaded {
            return;
        }
        let to_child = matches!(action, Action::Child(..));
        if self.command(action, cx) {
            // The worker clears the durable draft only after accepting the
            // command. Rejected messages return through Event::Unsent.
            self.agents
                .reply
                .update(cx, |s, cx| s.set_value("", window, cx));
            if !to_child {
                self.agents.thread.show(None);
            }
            self.agents.thread.latest();
        } else if self.agents.confirm.is_some() {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn followup_target(&self, p: &Panel) -> Option<Followup> {
        if !self.loaded || self.agents.confirm.is_some() || self.agents.edit_brief {
            return None;
        }
        if p.can_steer && p.approval.is_none() {
            return Some(Followup::Steer);
        }
        // The worker can append to a pending follow-up. It also exposes
        // queueing while a native goal is between steerable turns.
        if p.can_queue {
            return Some(Followup::Queue);
        }
        if p.goal_running {
            return None;
        }
        if (!self.busy() || self.is_chat()) && editable(p) {
            if p.can_resume {
                if (self.is_chat() || self.models.choices.contains_key(&self.index))
                    && p.workspace.is_some()
                    && p.pending.is_none()
                    && p.provider
                        .is_some_and(|v| v != self.agents.provider(self.index))
                {
                    return Some(Followup::Start(self.agents.provider(self.index)));
                }
                return Some(Followup::Resume);
            }
            if p.workspace.is_some() && p.pending.is_none() {
                return Some(Followup::Start(self.agents.provider(self.index)));
            }
        }
        None
    }

    // Keyboard submission and the primary button always use the current task's capability.
    pub(super) fn submit_followup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.agents.panels.get(&self.index) else {
            return;
        };
        let Some(target) = self.followup_target(p) else {
            return;
        };
        let msg = self.agents.reply.read(cx).value().to_string();
        if msg.trim().is_empty() && (target != Followup::Resume || p.uncertain) {
            return;
        }
        let action = match target {
            Followup::Steer => match &p.goal_turn {
                Some(turn) => Action::SteerGoal {
                    turn: turn.clone(),
                    text: msg,
                },
                None => Action::Steer(msg),
            },
            Followup::Queue => Action::Enqueue(msg),
            Followup::Resume => Action::Resume(msg),
            Followup::Start(provider) => Action::Continue(provider, msg),
        };
        self.send_message(action, window, cx);
    }
}
