//! A goal is a checkpoint on one local conversation. The allowance for
//! follow-ups is deliberately *not* recoverable from SQLite.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Milestone {
    pub title: String,
    pub checked: bool,
    pub reported: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum State {
    Paused,
    Running,
    Blocked,
    Cancelled,
    Complete,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paused => "Paused",
            Self::Running => "Running",
            Self::Blocked => "Blocked",
            Self::Cancelled => "Cancelled",
            Self::Complete => "Complete",
        }
    }

    pub fn finished(self) -> bool {
        matches!(self, Self::Cancelled | Self::Complete)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Goal {
    pub id: String,
    project: String,
    task: String,
    pub outcome: String,
    /// The owner's role selection belongs to the goal, never to all future chat messages.
    #[serde(default)]
    pub(crate) team: harness::delegation::Grant,
    /// Opaque account binding for this goal's cross-provider reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reviewer: Option<String>,
    pub milestones: Vec<Milestone>,
    pub state: State,
    pub checkpoint: String,
    pub blocker: Option<String>,
    pub evidence: Vec<String>,
    /// Zero disables the corresponding limit. Positive values are explicit or saved limits.
    pub token_budget: u64,
    pub max_turns: u32,
    pub tokens: Option<u64>,
    /// Measured requests outside the native counter (team delegates and
    /// the remainder of an in-flight turn after a native goal pause).
    /// Keep these separate from the provider's own saved goal counter.
    #[serde(default)]
    pub extra_tokens: u64,
    pub seconds: Option<u64>,
    pub turns: u32,
    pub failures: u8,
    pub native: bool,
    pub session: Option<String>,
    pub provider: Option<Provider>,
    pub reconcile: bool,
    /// Save the exact objective sent to this thread, including the then-current
    /// local rules. A future upgrade must not retarget a saved provider goal.
    #[serde(default)]
    request: Option<String>,
    /// Preserve the user's actual outline (including formatting and images)
    /// for long objectives. The native session is bound to the short request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) brief: Option<String>,
    #[serde(default)]
    linked: bool,
    #[serde(skip)]
    switch_after_clear: bool,
    /// Single-use foreground consent. This field must never deserialize.
    #[serde(skip)]
    allowance: u32,
    #[serde(skip)]
    continuous: bool,
    /// Between the durable dispatch receipt and confirmation of a budget
    /// removal, the saved provider goal may still have the original budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) previous_budget: Option<u64>,
    /// Debited deltas relative to this attempt, not the entire thread.
    #[serde(skip)]
    charged: u64,
    #[serde(skip)]
    cancel_after_stop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Create {
        outline: String,
        max_turns: u32,
        token_budget: u64,
        native: bool,
    },
    Run,
    Unlimit,
    Pause,
    Cancel,
    Complete,
    Toggle(usize),
    Evidence(String),
    Checklist,
}

impl Goal {
    pub(crate) fn new(
        project: String,
        task: String,
        outline: &str,
        max_turns: u32,
        token_budget: u64,
        native: bool,
    ) -> Result<Self> {
        ensure!(
            token_budget <= i64::MAX as u64,
            "Goal budget exceeds the provider's supported range"
        );
        ensure!(
            outline.len() <= harness::MAX_MESSAGE_BYTES,
            "This message exceeds 1 MB. Split it before sending."
        );
        let request = harness::delegation::instruction(outline);
        ensure!(
            request
                .requested_budget()?
                .is_none_or(|limit| limit == token_budget),
            "Use the budget control in the goal editor, or send the command in chat."
        );
        let mut lines = request
            .text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let outcome = lines
            .next()
            .context("Describe a verifiable outcome")?
            .to_owned();
        let mut steps = lines.map(str::to_owned).collect::<Vec<_>>();
        if steps.is_empty() {
            steps.push(outcome.clone());
        }
        Ok(Self {
            id: new_key(),
            project,
            task,
            outcome,
            team: request.grant,
            reviewer: None,
            milestones: steps
                .into_iter()
                .map(|title| Milestone {
                    title,
                    checked: false,
                    reported: false,
                })
                .collect(),
            state: State::Paused,
            checkpoint: "Ready to start".into(),
            blocker: None,
            evidence: Vec::new(),
            token_budget,
            max_turns,
            tokens: None,
            extra_tokens: 0,
            seconds: None,
            turns: 0,
            failures: 0,
            native,
            session: None,
            provider: None,
            reconcile: false,
            request: None,
            brief: native.then(|| request.text.to_owned()),
            linked: false,
            switch_after_clear: false,
            allowance: 0,
            continuous: false,
            previous_budget: None,
            charged: 0,
            cancel_after_stop: false,
        })
    }

    pub fn spent(&self) -> u64 {
        self.tokens
            .unwrap_or_default()
            .saturating_add(self.extra_tokens)
    }

    pub(crate) fn budget_exhausted(&self) -> bool {
        self.token_budget != 0 && self.spent() >= self.token_budget
    }

    pub fn next_step(&self) -> Option<usize> {
        self.milestones
            .iter()
            .position(|m| !m.checked && !m.reported)
    }

    fn record(&mut self, evidence: String) {
        if self.evidence.len() == 32 {
            self.evidence.remove(0);
        }
        self.evidence.push(limit(&evidence, 1200));
    }

    fn pause(&mut self, note: &str) {
        self.allowance = 0;
        self.continuous = false;
        if !self.state.finished() && self.state != State::Blocked {
            self.state = State::Paused;
            self.checkpoint = note.into();
        }
    }

    fn block(&mut self, reason: &str) {
        self.allowance = 0;
        self.continuous = false;
        self.state = State::Blocked;
        self.blocker = Some(limit(reason, 800));
    }

    fn step(&self) -> Result<Job> {
        let n = self
            .next_step()
            .context("Review the reported steps and mark the goal complete")?;
        let step = &self.milestones[n];
        Ok(Job::Step(
            n,
            format!(
                "Goal: {}\nWork only on milestone {}: {}\nVerify this milestone. End with a single line beginning MARK_EVIDENCE: followed by specific results, or MARK_BLOCKED: followed by what is needed. Do not start the next milestone.",
                self.outcome,
                n + 1,
                step.title
            ),
        ))
    }

    pub(crate) fn linked(&self) -> bool {
        self.native && !self.state.finished() && (self.linked || self.reconcile || self.turns > 0)
    }

    pub(super) fn expected(&self) -> Option<(String, u64)> {
        self.request
            .as_ref()
            .map(|s| (s.clone(), self.token_budget))
    }

    fn use_checklist(&mut self) {
        self.native = false;
        self.state = State::Paused;
        self.blocker = None;
        self.session = None;
        self.provider = None;
        self.request = None;
        self.brief = None;
        self.previous_budget = None;
        self.linked = false;
        self.reconcile = false;
        self.checkpoint = "Mark checklist. Choose Resume goal to send the next step.".into();
    }

    /// Codex checks the native field after Mark adds its routing and local
    /// rules. Mirror the Codex TUI's file handoff for longer assignments.
    fn native_objective(&mut self) -> Result<String> {
        if let Some(sent) = &self.request {
            return Ok(sent.clone());
        }
        let mut inline = self.outcome.clone();
        for step in self.milestones.iter().filter(|s| s.title != self.outcome) {
            inline.push_str("\n- ");
            inline.push_str(&step.title);
        }
        let owner = self.brief.as_deref().unwrap_or(&inline);
        let mut rules = String::new();
        if self.team.enabled() {
            rules.push('\n');
            rules.push_str(self.team.routing());
        }
        if crate::uploads::referenced(owner) {
            rules.push('\n');
            rules.push_str(crate::uploads::GUIDANCE);
        }
        rules.push_str("\nWork only in this checkout on the current branch with shared local files. Preserve other edits. No worktrees, commits, pushes or design approval. Verify the outcome and report evidence.");
        let body = if inline.chars().count().max(owner.chars().count()) + rules.chars().count()
            > harness::MAX_GOAL_CHARS
        {
            // Keep a useful outcome in Codex's own goal UI. Never split an
            // attachment token or make this heading the whole assignment.
            let heading = crate::uploads::title_preview(&self.outcome, 512);
            let path = crate::uploads::goal_path(owner);
            if self.brief.is_none() {
                self.brief = Some(inline);
            }
            format!(
                "{heading}\nRead the complete owner instructions in {path} before starting or resuming, including after compaction. Read in sections if needed. That file defines the full goal and completion criteria. Follow every requirement. If unavailable, report the blocker."
            )
        } else {
            self.brief = None;
            inline
        };
        let request = body + &rules;
        ensure!(
            request.chars().count() <= harness::MAX_GOAL_CHARS,
            "Could not fit the goal reference and execution rules in Codex"
        );
        self.request = Some(request.clone());
        Ok(request)
    }

    fn run(&mut self, provider: Provider, session: Option<String>, verified: bool) -> Result<Job> {
        ensure!(
            !self.state.finished() && self.state != State::Running,
            "No paused goal"
        );
        ensure!(
            self.session
                .as_ref()
                .is_none_or(|old| Some(old) == session.as_ref() && self.provider == Some(provider)),
            "The original session changed. Cancel this goal and create a new one here."
        );
        ensure!(
            !self.budget_exhausted(),
            "Goal token budget reached. Choose Continue without limits to keep working."
        );
        // The confirmation for a legacy session can only authorize one turn.
        // On a fresh session the adapter enforces the same rule after login.
        ensure!(
            !self.team.enabled() || provider == Provider::Codex,
            "Use a Codex conversation to lead a Mark team."
        );
        let allowance = if session.is_some() && !verified {
            1
        } else {
            self.max_turns
        };
        let job = if self.native {
            ensure!(
                provider == Provider::Codex,
                "Choose Mark checklist for this provider"
            );
            let objective = self.native_objective()?;
            Job::Native(NativeOperation::Goal {
                objective,
                token_budget: self.token_budget,
                max_turns: allowance,
            })
        } else {
            self.step()?
        };
        self.session = session;
        self.provider = Some(provider);
        self.state = State::Running;
        self.blocker = None;
        self.checkpoint = "Waiting for the provider".into();
        self.allowance = allowance;
        self.continuous = allowance == 0;
        Ok(job)
    }

    pub(super) fn decision(&mut self, allowed: bool) {
        if self.state == State::Running && !allowed {
            self.block("Permission denied. Check the last request before resuming.");
        }
    }

    pub(super) fn sent(&mut self, job: &Job) {
        match job {
            Job::Native(NativeOperation::Goal { .. }) => {
                self.linked = true;
                self.reconcile = true;
                self.state = State::Running;
                self.checkpoint =
                    "Activation requested. Check the provider before resuming.".into();
            }
            Job::Step(n, _) => {
                self.charged = 0;
                self.allowance = self.allowance.saturating_sub(1);
                self.turns = self.turns.saturating_add(1);
                self.checkpoint = format!(
                    "Step {} dispatched. Verify local changes before continuing.",
                    n + 1
                );
            }
            _ => {}
        }
    }

    pub(super) fn native_turn(&mut self) {
        self.turns = self.turns.saturating_add(1);
        self.failures = 0;
        self.allowance = self.allowance.saturating_sub(1);
        self.checkpoint = format!("Codex turn {} started", self.turns);
    }

    pub(super) fn notified(&mut self, status: &str, tokens: u64, seconds: u64) {
        if !self.native {
            return;
        }
        self.tokens = Some(tokens);
        self.seconds = Some(seconds);
        if self.state.finished() {
            return;
        }
        self.reconcile = status == "active";
        match status {
            "active" => self.checkpoint = "Codex is working on the goal".into(),
            "complete" => {
                self.blocker = None;
                self.state = State::Complete;
                self.checkpoint = "Codex reported the goal complete. Review the evidence.".into();
            }
            "paused" => self.pause("Codex paused. Check the latest turn before resuming."),
            "blocked" => self.block("Codex reported a blocker. Check the latest response."),
            "usageLimited" => {
                self.block("Subscription limit reached. Check the account reset time.")
            }
            "budgetLimited" => self.block("Codex reached the goal token budget."),
            _ => {}
        }
    }

    pub(super) fn charge(&mut self, tokens: Option<u64>) {
        if let Some(total) = tokens
            && total >= self.charged
        {
            self.tokens = Some(
                self.tokens
                    .unwrap_or_default()
                    .saturating_add(total - self.charged),
            );
            self.charged = total;
        }
    }

    /// Only a checklist is metered here. Codex owns enforcement and
    /// notifications for a native goal, including its final request.
    pub(super) fn charge_step(&mut self, tokens: Option<u64>) -> bool {
        self.charge(tokens);
        if !self.budget_exhausted() || self.state.finished() {
            return false;
        }
        self.block("Goal token budget reached. Choose Continue without limits to keep working.");
        self.checkpoint =
            "Stopped at the reported budget. Inspect the last turn and local edits.".into();
        true
    }

    fn reported(&mut self, step: usize, output: &str, tokens: Option<u64>) -> Option<Job> {
        self.charge(tokens);
        let last = output
            .trim_end()
            .lines()
            .next_back()
            .unwrap_or_default()
            .trim();
        if self.state == State::Blocked {
            return None;
        }
        if let Some(reason) = last.strip_prefix("MARK_BLOCKED:") {
            self.failures = self.failures.saturating_add(1);
            let reason = reason.trim();
            self.block(if reason.is_empty() {
                "The provider reported a blocker."
            } else {
                reason
            });
            return None;
        }
        let Some(evidence) = last
            .strip_prefix("MARK_EVIDENCE:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            self.failures = self.failures.saturating_add(1);
            self.block("No verification was reported. Review the turn before continuing.");
            return None;
        };
        self.record(format!("Step {} · provider report · {evidence}", step + 1));
        self.milestones[step].reported = true;
        self.failures = 0;
        self.checkpoint = format!("Step {} reported. Verify the result locally.", step + 1);
        if self.next_step().is_none() {
            if self.continuous && self.token_budget == 0 {
                self.state = State::Complete;
                self.continuous = false;
                self.checkpoint = "All steps reported evidence. Review the results locally.".into();
            } else {
                self.pause("Review the reported steps before marking the goal complete.");
            }
        } else if self.token_budget != 0 && tokens.is_none() {
            self.block("No token reading was supplied. Automatic continuation stopped.");
        } else if self.budget_exhausted() {
            self.block("Goal token budget reached.");
        } else if !self.continuous && self.allowance == 0 {
            self.pause("Run paused. Review the result before the next step.");
        } else {
            return self.step().ok();
        }
        None
    }
}

impl Task {
    /// Start a native goal as the first model request. The session remains
    /// unbound until the provider confirms it, before the delivery receipt.
    pub(super) fn composer_goal(&mut self, project: String, text: &str) -> Result<Job> {
        ensure!(
            self.goal.as_ref().is_none_or(|g| g.state.finished()),
            "Finish or cancel the current goal first."
        );
        ensure!(
            self.pending.is_none()
                && self.queued.is_none()
                && self.dispatched.is_none()
                && self.extension.is_none()
                && self.operation.is_none(),
            "Resolve pending work and remove extensions before starting a goal."
        );
        let limit = harness::delegation::instruction(text)
            .requested_budget()?
            .unwrap_or_default();
        let mut goal = Goal::new(project, self.key.clone(), text, 0, limit, true)?;
        if goal.team.reviews() {
            goal.reviewer = self.reviewer.take();
        }
        let job = goal.run(
            self.provider.context("Select Codex first")?,
            self.session.clone(),
            self.account.is_some(),
        )?;
        self.previous_goal = self.goal.replace(Box::new(goal));
        Ok(job)
    }

    pub(super) fn stop_goal(&mut self) {
        if let Some(goal) = &mut self.goal {
            goal.switch_after_clear = false;
            if goal.state != State::Running {
                return;
            }
            if matches!(self.queued, Some(Job::Step(..) | Job::Native(_))) {
                self.queued = None;
            }
            goal.pause("Stopped. Inspect the last turn and local edits, then choose Resume goal.");
        }
    }

    pub(super) fn goal_finished(
        &mut self,
        active: &Active,
        result: &Result<Outcome>,
        closing: bool,
    ) -> Option<Job> {
        let goal = self.goal.as_mut()?;
        if !matches!(
            active.job,
            Job::Step(..)
                | Job::Native(
                    NativeOperation::Goal { .. }
                        | NativeOperation::ClearGoal
                        | NativeOperation::CompleteGoal
                )
        ) {
            return None;
        }
        let cancel = std::mem::take(&mut goal.cancel_after_stop);
        if goal.state.finished() && (active.stopping || closing || result.is_err()) {
            // A confirmed provider completion survives a later transport or
            // capture failure. The enclosing turn still reports the error.
            goal.switch_after_clear = false;
            return None;
        }
        if active.stopping || closing {
            goal.switch_after_clear = false;
            goal.pause("Interrupted. Inspect the last turn before resuming.");
            if cancel && !closing {
                if goal.linked() {
                    return Some(Job::Native(NativeOperation::ClearGoal));
                }
                goal.state = State::Cancelled;
                goal.checkpoint = "Cancelled by you".into();
            }
            return None;
        }
        if let Err(e) = result {
            goal.switch_after_clear = false;
            goal.failures = goal.failures.saturating_add(1);
            goal.block(&format!("{e:#}"));
            return None;
        }
        match active.job {
            Job::Step(n, _) => {
                if active.account.is_none() {
                    goal.allowance = 0;
                    goal.continuous = false;
                }
                return goal.reported(
                    n,
                    active.answer.as_deref().unwrap_or_default(),
                    if active.missing_usage {
                        None
                    } else {
                        self.metrics.last.total.and(self.metrics.step_spend())
                    },
                );
            }
            Job::Native(NativeOperation::ClearGoal) => {
                let prior = self.prior_binding.take();
                self.provider_goal = if active.previous_goal { prior } else { None };
                if !active.previous_goal {
                    self.goal_version = None;
                }
                goal.reconcile = false;
                goal.linked = false;
                if std::mem::take(&mut goal.switch_after_clear) {
                    goal.use_checklist();
                    return None;
                }
                goal.state = State::Cancelled;
                goal.checkpoint = "Cancelled by you".into();
            }
            Job::Native(NativeOperation::CompleteGoal) => {
                self.prior_binding = None;
                goal.state = State::Complete;
                goal.reconcile = false;
                goal.linked = false;
                goal.checkpoint = "Marked complete by you".into();
            }
            Job::Native(NativeOperation::Goal { .. }) => {
                self.prior_binding = None;
                if let Some(output) = active.answer.as_ref().filter(|v| !v.trim().is_empty()) {
                    let end = output.ceil_char_boundary(output.len().saturating_sub(1100));
                    goal.record(format!("Codex report · {}", &output[end..]));
                }
                if goal.state == State::Running {
                    goal.pause("Run ended. Review the last turn before resuming.");
                }
            }
            _ => {}
        }
        None
    }
}

#[derive(Default, Debug)]
pub struct Archive {
    pub items: Vec<Goal>,
    pub older: Option<i64>,
}

impl Engine {
    /// Read one small page only when the goal view is opened. Do not fetch
    /// evidence for other threads or projects, or rehydrate execution state.
    pub fn goal_history(&self, i: usize, before: i64) -> Result<Archive> {
        let task = self.tasks.get(&i).context("No active conversation")?;
        let project = self.project.id();
        let mut stmt=self.db.prepare_cached(
            "SELECT rowid,body FROM goal_history WHERE task=? AND rowid<? ORDER BY rowid DESC LIMIT 9"
        )?;
        let mut rows = stmt.query(params![task.key, before])?;
        let mut archive = Archive::default();
        while let Some(row) = rows.next()? {
            if archive.items.len() == 8 {
                archive.older = Some(row.get::<_, i64>(0)?.saturating_add(1));
                break;
            }
            let item: Goal = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
            ensure!(
                item.task == task.key && item.project == project && item.state.finished(),
                "Could not verify an earlier goal in this conversation"
            );
            archive.items.push(item);
        }
        Ok(archive)
    }

    pub(super) fn goal_action(
        &mut self,
        i: usize,
        id: Option<String>,
        edit: Edit,
        choice: Option<Choice>,
        reviewer: Option<String>,
    ) -> Result<()> {
        let project = self.project.id();
        let active = self.active.contains_key(&i) || self.queue.contains(&i);
        let task = self.tasks.entry(i).or_insert_with(|| Task {
            local: true,
            key: new_key(),
            ..Default::default()
        });
        ensure!(
            task.local && task.phase != Phase::Conflict && task.operation.is_none(),
            "This history is read-only"
        );
        ensure!(
            task.goal.as_ref().map(|g| &g.id) == id.as_ref(),
            "The goal changed. Review it again."
        );
        if let Edit::Create {
            outline,
            max_turns,
            token_budget,
            native,
        } = edit
        {
            ensure!(!active, "Wait until the current operation has finished");
            ensure!(
                task.goal.as_ref().is_none_or(|g| g.state.finished()),
                "Finish or cancel the current goal first"
            );
            let goal = Goal::new(
                project,
                task.key.clone(),
                &outline,
                max_turns,
                token_budget,
                native,
            )?;
            task.previous_goal = task.goal.replace(Box::new(goal));
            return self.save(i);
        }
        let goal = task.goal.as_mut().context("Create a goal first")?;
        ensure!(
            goal.project == project && goal.task == task.key,
            "This goal belongs to another conversation"
        );
        let mut job = None;
        let mut stop = false;
        match edit {
            Edit::Create { .. } => unreachable!(),
            Edit::Toggle(n) => {
                ensure!(
                    !goal.state.finished() && !active,
                    "Pause the goal before changing a step"
                );
                let step = goal.milestones.get_mut(n).context("Unknown milestone")?;
                step.checked = !step.checked;
                if !step.checked {
                    step.reported = false;
                }
            }
            Edit::Evidence(text) => {
                ensure!(
                    !text.trim().is_empty() && text.len() <= 1000,
                    "Enter a short checkpoint"
                );
                goal.record(format!("You · {}", text.trim()));
                goal.failures = 0;
                goal.checkpoint = text.trim().into();
            }
            Edit::Checklist => {
                ensure!(
                    !active && !goal.state.finished() && goal.native && !goal.reconcile,
                    "Pause the native goal before using a checklist"
                );
                if goal.linked() {
                    ensure!(
                        goal.session == task.session && goal.provider == task.provider,
                        "Return to the original Codex session first"
                    );
                    goal.switch_after_clear = true;
                    job = Some(Job::Native(NativeOperation::ClearGoal));
                } else {
                    goal.use_checklist();
                }
            }
            Edit::Run | Edit::Unlimit => {
                ensure!(
                    !active
                        && task.pending.is_none()
                        && task.queued.is_none()
                        && task.dispatched.is_none()
                        && !self.writes_blocked,
                    "Resolve pending or uncertain work before resuming the goal"
                );
                ensure!(
                    task.session.is_some()
                        || (goal.native
                            && task.provider == Some(Provider::Codex)
                            && !task.objective.is_empty()
                            && !goal.linked()),
                    "Start a conversation first"
                );
                if goal.team.reviews() && goal.reviewer.is_none() {
                    goal.reviewer = reviewer;
                }
                let mut candidate = goal.clone();
                if matches!(edit, Edit::Unlimit) {
                    if candidate.linked() && task.provider_goal.is_none() {
                        task.provider_goal = candidate.expected();
                    }
                    candidate.max_turns = 0;
                    candidate.token_budget = 0;
                }
                let next = candidate.run(
                    task.provider.context("Choose a provider")?,
                    task.session.clone(),
                    task.account.is_some(),
                )?;
                *goal = candidate;
                if choice.is_some() {
                    task.set_choice(choice);
                }
                job = Some(next);
            }
            Edit::Pause | Edit::Cancel | Edit::Complete => {
                ensure!(!goal.state.finished(), "Goal already closed");
                let cancel = matches!(edit, Edit::Cancel);
                if !active {
                    goal.switch_after_clear = false;
                }
                if active {
                    ensure!(
                        !matches!(edit, Edit::Complete)
                            && (self.active.get(&i).is_some_and(|a| a.job.goal_run())
                                || task.queued.as_ref().is_some_and(Job::goal_run)),
                        "Finish the current turn first"
                    );
                    stop = true;
                    goal.cancel_after_stop = cancel;
                    goal.allowance = 0;
                    goal.continuous = false;
                    if cancel && !self.active.contains_key(&i) {
                        goal.cancel_after_stop = false;
                        if goal.linked() {
                            self.queue.retain(|v| *v != i);
                            goal.pause("Clearing the saved goal");
                            return self.plan(i, Job::Native(NativeOperation::ClearGoal));
                        }
                        goal.state = State::Cancelled;
                        goal.checkpoint = "Cancelled by you".into();
                        task.queued = None;
                    }
                } else if !matches!(edit, Edit::Pause) {
                    if goal.linked() {
                        ensure!(
                            goal.session.is_some()
                                && goal.session == task.session
                                && goal.provider == task.provider,
                            "Return to the goal’s original session first"
                        );
                        job = Some(Job::Native(if cancel {
                            NativeOperation::ClearGoal
                        } else {
                            NativeOperation::CompleteGoal
                        }));
                    } else {
                        goal.state = if cancel {
                            State::Cancelled
                        } else {
                            State::Complete
                        };
                        goal.checkpoint = if cancel {
                            "Cancelled by you"
                        } else {
                            "Marked complete by you"
                        }
                        .into();
                    }
                }
            }
        }
        if stop {
            return self.action(i, Action::Stop, None);
        }
        if let Some(job) = job {
            return self.plan(i, job);
        }
        self.save(i)
    }
}

impl Job {
    pub(super) fn goal_run(&self) -> bool {
        matches!(
            self,
            Self::Step(..) | Self::Native(NativeOperation::Goal { .. })
        )
    }
}
