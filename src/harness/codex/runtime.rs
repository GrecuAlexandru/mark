//! Single reader for the live app-server stream. In particular, never call a
//! synchronous RPC helper once a turn can be sending approvals or tool events.
use super::*;
use tokio::time::Instant;

enum Input {
    Lead(Value),
    Team(delegation::Change),
}

enum Pending {
    Steer { thread: String, turn: String },
    Interrupt { thread: String, turn: String },
    Metadata { thread: String, required: bool },
    Pause,
}

pub(super) struct Runtime<'a> {
    feed: Feed<'a>,
    team: delegation::Team<'a>,
    request: &'a Turn,
    turn: String,
    last_turn: Option<String>,
    ended: HashSet<String>,
    acknowledged: bool,
    next_id: u64,
    outstanding: HashMap<u64, Pending>,
    goal: Option<goals::Goal<'a>>,
    saved: Option<goals::Snapshot>,
    deadline: Instant,
}

impl<'a> Runtime<'a> {
    pub(super) fn new(
        thread: &'a str,
        t: &'a Turn,
        emit: Sink<'a>,
        saved: Option<goals::Snapshot>,
        approvals: &'a delegation::Permissions<'a>,
    ) -> Self {
        Self {
            feed: Feed::new(thread, emit, t),
            team: delegation::Team::new(approvals),
            request: t,
            turn: String::new(),
            last_turn: None,
            ended: HashSet::new(),
            acknowledged: false,
            next_id: 32,
            outstanding: HashMap::new(),
            goal: goals::Goal::new(t),
            saved,
            deadline: Instant::now() + Duration::from_secs(45),
        }
    }

    fn status(&self, message: impl Into<String>) {
        (self.feed.emit)(Signal::Status(message.into()));
    }

    async fn send(
        &mut self,
        pipe: &mut Pipe,
        method: &str,
        params: Value,
        pending: Pending,
    ) -> Result<()> {
        ensure!(
            self.outstanding.len() < 128,
            "Too many unanswered Codex requests"
        );
        let id = self.next_id;
        self.next_id += 1;
        pipe.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        self.outstanding.insert(id, pending);
        Ok(())
    }

    async fn interrupt(&mut self, pipe: &mut Pipe, thread: String, turn: String) -> Result<()> {
        if self.outstanding.values().any(|request| matches!(request,
            Pending::Interrupt { thread:target,turn:target_turn } if *target == thread && *target_turn == turn))
        {
            return Ok(());
        }
        self.send(
            pipe,
            "turn/interrupt",
            json!({"threadId":thread,"turnId":turn}),
            Pending::Interrupt { thread, turn },
        )
        .await
    }

    async fn steer(
        &mut self,
        pipe: &mut Pipe,
        thread: String,
        turn: String,
        text: String,
    ) -> Result<()> {
        if turn.is_empty() || text.trim().is_empty() {
            self.status("No active turn. Steering was not delivered.");
            return Ok(());
        }
        let mut input = vec![json!({"type":"text","text":text,"text_elements":[]})];
        if let Some(scope) = &self.request.options.uploads
            && crate::uploads::referenced(&text)
        {
            let paths = match scope.publish(&text) {
                Ok(paths) => paths,
                Err(error) => {
                    self.status(format!(
                        "Attachment unavailable. Steering was not delivered. {error:#}"
                    ));
                    return Ok(());
                }
            };
            for png in attachments::previews(&paths, pipe.vision, self.feed.emit).await {
                input.push(json!({"type":"image","url":format!("data:image/png;base64,{png}")}));
            }
        }
        let result = self
            .send(
                pipe,
                "turn/steer",
                json!({
                    "threadId":thread,
                    "expectedTurnId":turn,
                    "clientUserMessageId":Uuid::new_v4().to_string(),
                    "input":input
                }),
                Pending::Steer { thread, turn },
            )
            .await;
        if result.is_err() {
            self.status("Steering delivery not confirmed");
        }
        result
    }

    async fn control(&mut self, pipe: &mut Pipe, control: Option<Control>) -> Result<()> {
        match control {
            Some(Control::Decide(key, allow)) => {
                if self.team.decide(&key, allow) {
                    if !allow {
                        (self.feed.emit)(Signal::Denied);
                        ensure!(
                            self.goal.is_none(),
                            "Specialist permission denied. Check the goal before resuming."
                        );
                    }
                } else if let Some(ticket) = self.feed.pending.resolve(&key, self.feed.emit) {
                    if !allow {
                        (self.feed.emit)(Signal::Denied);
                    }
                    pipe.send(ticket.response(allow)).await?;
                    ensure!(
                        allow || self.goal.is_none(),
                        "Permission denied. Check the goal before resuming."
                    );
                } else {
                    self.status("Approval expired");
                }
            }
            Some(Control::Steer(text))
                if !self.request.options.read_only
                    && matches!(self.request.options.operation, NativeOperation::Message) =>
            {
                self.steer(pipe, self.feed.root.into(), self.turn.clone(), text)
                    .await?;
            }
            Some(Control::Steer(_)) => self.status("Steering is unavailable for this action."),
            Some(Control::SteerGoal { turn, text }) => {
                // A goal shares one control channel across several native
                // turns. A click on a prior turn must never cross that boundary,
                // even if the next turn has already started in the app-server.
                if self.goal.is_some()
                    && !self.request.options.read_only
                    && !turn.is_empty()
                    && turn == self.turn
                {
                    self.steer(pipe, self.feed.root.into(), turn, text).await?;
                } else {
                    self.status("No matching goal turn. The instruction was not sent.");
                }
            }
            Some(Control::Child { thread, turn, text }) => {
                if self.team.control(&thread, &turn, text.as_deref()) {
                    return Ok(());
                }
                let target = self.feed.children.get(&thread);
                if target
                    .is_none_or(|a| a.turn.as_deref() != Some(&turn) || text.is_some() && !a.direct)
                {
                    self.status("Subagent is no longer available. The instruction was not sent.");
                } else if let Some(text) = text {
                    self.steer(pipe, thread, turn, text).await?;
                } else {
                    self.interrupt(pipe, thread, turn).await?;
                }
            }
            Some(Control::Stop) | None => {
                bail!("Codex stopped. Check the local files before resuming")
            }
        }
        Ok(())
    }

    // One dispatch may own several *provider-initiated* goal turns. In all
    // other modes an unrelated second root turn is never ours to consume.
    async fn started(&mut self, pipe: &mut Pipe, turn: &Value) -> Result<()> {
        let id = turn["id"]
            .as_str()
            .filter(|s| identifier(s))
            .context("Invalid Codex turn ID")?;
        if self.ended.contains(id) || id == self.turn {
            return Ok(());
        }
        ensure!(
            self.turn.is_empty() && (self.ended.is_empty() || self.goal.is_some()),
            "Unexpected concurrent Codex turn. Check the conversation before resuming."
        );
        ensure!(
            !matches!(
                self.request.options.operation,
                NativeOperation::ClearGoal | NativeOperation::CompleteGoal
            ),
            "Codex unexpectedly started a turn during a goal update"
        );
        ensure!(
            self.goal.is_none() || self.acknowledged,
            "Codex started a goal turn before confirming its identity."
        );
        self.turn = id.into();
        if let Some(goal) = &mut self.goal {
            if goal.begin(&self.feed)? {
                goal.pause_requested = true;
                self.send(
                    pipe,
                    "thread/goal/set",
                    goals::pause(self.feed.root),
                    Pending::Pause,
                )
                .await?;
                self.status("Last authorized Codex turn · pausing continuation");
            }
            if !self.request.options.read_only {
                (self.feed.emit)(Signal::GoalSteerable(self.turn.clone()));
            }
        } else if !self.request.options.read_only
            && matches!(self.request.options.operation, NativeOperation::Message)
        {
            (self.feed.emit)(Signal::Steerable);
            self.status(format!(
                "Codex · {} · {}",
                self.request.model, self.request.effort
            ));
        }
        Ok(())
    }

    fn completed(&mut self, turn: &Value) -> Result<()> {
        if self.turn.is_empty() || turn["id"] != self.turn {
            return Ok(());
        }
        ensure!(
            self.feed.pending.pending.is_empty(),
            "Codex completed with unresolved approvals"
        );
        if turn["status"] != "completed" {
            if turn["error"].is_object() {
                return Err(provider_error(&turn["error"]));
            }
            if turn["status"] == "interrupted" {
                bail!("Codex was interrupted. Check the local files before resuming.");
            }
            bail!("Codex did not complete the turn. Check the local files before resuming.");
        }
        ensure!(
            !self.team.busy(),
            "The lead ended with a specialist still running. Check the partial work before resuming."
        );
        if matches!(self.request.options.operation, NativeOperation::Compact) {
            ensure!(
                self.feed.compacted,
                "Codex did not confirm context compaction."
            );
        }
        self.last_turn = Some(self.turn.clone());
        self.ended.insert(std::mem::take(&mut self.turn));
        self.deadline = Instant::now() + Duration::from_secs(45);
        if let Some(goal) = &mut self.goal {
            if !self.request.options.read_only {
                (self.feed.emit)(Signal::SteeringClosed);
            }
            goal.check_progress(&mut self.feed)?;
        }
        Ok(())
    }

    async fn response(&mut self, pipe: &mut Pipe, msg: &Value) -> Result<()> {
        let Some(id) = msg["id"].as_u64() else {
            return Ok(());
        };
        let result = &msg["result"];
        let feed = &mut self.feed;
        if id == 31 && !self.acknowledged {
            rpc_ok(msg)?;
            self.acknowledged = true;
            if matches!(
                self.request.options.operation,
                NativeOperation::Goal { .. } | NativeOperation::CompleteGoal
            ) && !self.request.options.fresh_goal
            {
                let next = goals::Snapshot::read(&result["goal"], feed.root)?;
                ensure!(
                    self.saved.as_ref().is_some_and(
                        |s| s.confirms_activation(&next, &self.request.options.operation)
                    ),
                    "Codex changed the saved goal or reset its usage. Check the original session."
                );
            }
            match &self.request.options.operation {
                NativeOperation::Message => self.started(pipe, &result["turn"]).await?,
                NativeOperation::Compact => self.status("Compacting Codex context"),
                NativeOperation::Goal { .. } => {
                    let goal = self.goal.as_mut().context("Missing native goal")?;
                    goal.update(&result["goal"], feed)?;
                }
                NativeOperation::ClearGoal => {
                    ensure!(
                        result["cleared"] == true,
                        "Codex did not confirm clearing the goal"
                    );
                    self.status("Codex goal cleared");
                }
                NativeOperation::CompleteGoal => {
                    let goal = goals::Snapshot::read(&result["goal"], feed.root)?;
                    goal.verify(self.request)?;
                    ensure!(
                        goal.status == "complete",
                        "Codex did not confirm goal completion"
                    );
                    goal.emit(feed.emit);
                }
            }
        } else if let Some(pending) = self.outstanding.remove(&id) {
            match pending {
                Pending::Steer { thread, turn } => {
                    if result["turnId"] == turn && msg.get("error").is_none() {
                        if thread == feed.root {
                            self.status("Steering delivered");
                        } else {
                            let message = format!(
                                "Steering delivered to {}",
                                feed.children
                                    .get(&thread)
                                    .map(|a| &a.name)
                                    .unwrap_or(&thread)
                            );
                            self.status(message);
                        }
                    } else {
                        self.status("Steering declined or stale. Send a new follow-up.");
                    }
                }
                Pending::Interrupt { .. } => {
                    if msg.get("error").is_some() {
                        self.status("Codex could not confirm the subagent interruption.");
                    }
                }
                Pending::Metadata { thread, required } => {
                    if result["thread"]["id"] == thread && msg.get("error").is_none() {
                        feed.metadata(&result["thread"], &self.request.cwd)?;
                    } else if required || msg.get("error").is_none() {
                        ensure!(
                            !feed.children.contains_key(&thread),
                            "Codex could not confirm the admitted subagent. Check the local checkout before resuming."
                        );
                    }
                }
                Pending::Pause => {
                    rpc_ok(msg)?;
                    let goal = self.goal.as_mut().context("Missing native goal")?;
                    goal.update(&result["goal"], feed)?;
                    ensure!(!goal.active(), "Codex did not acknowledge the goal pause.");
                }
            }
        }
        Ok(())
    }

    async fn event(&mut self, pipe: &mut Pipe, msg: Value) -> Result<()> {
        let Some(method) = msg["method"].as_str() else {
            ensure!(msg.get("id").is_some(), "Malformed Codex event");
            return self.response(pipe, &msg).await;
        };
        let p = &msg["params"];
        if let Some(id) = msg.get("id") {
            if method == "item/tool/call" {
                if let Some(reply) = self.team.request(
                    self.request,
                    pipe.account.as_deref(),
                    delegation::Callback {
                        root: self.feed.root,
                        turn: &self.turn,
                        rpc: id,
                        params: p,
                        completed: self.feed.completed.contains(&item_key(
                            self.feed.root,
                            &self.turn,
                            string(&p["callId"]),
                        )),
                    },
                )? {
                    pipe.send(reply).await?;
                }
                return Ok(());
            }
            let handled = self
                .feed
                .request(pipe, method, p, id, &self.request.cwd, &self.turn)
                .await?;
            if !handled {
                (self.feed.emit)(Signal::Denied);
            }
            ensure!(
                handled || self.goal.is_none(),
                "A permission request blocked the Codex goal."
            );
            return Ok(());
        }
        let root = self.feed.root;
        if self.team.busy() && p["threadId"] == root {
            if method == "serverRequest/resolved" {
                self.team.withdraw(&p["requestId"], true);
            } else if method == "item/completed"
                && p["turnId"] == self.turn
                && p["item"]["type"] == "dynamicToolCall"
            {
                self.team.withdraw(&p["item"]["id"], false);
            }
        }
        match method {
            "item/started" | "item/completed"
                if self.request.options.read_only
                    && p["threadId"] == root
                    && p["turnId"] == self.turn
                    && matches!(
                        string(&p["item"]["type"]),
                        "commandExecution"
                            | "fileChange"
                            | "collabAgentToolCall"
                            | "mcpToolCall"
                            | "dynamicToolCall"
                            | "webSearch"
                            | "imageGeneration"
                    ) =>
            {
                bail!("Codex unexpectedly reported tool use during read-only visual review.")
            }
            "account/rateLimits/updated" => {
                let limits = usage::codex_limits(p);
                if !limits.is_empty() {
                    (self.feed.emit)(Signal::Limits(limits));
                }
            }
            "account/updated" => {
                if let Err(error) = check_account_event(p) {
                    self.goal = None;
                    return Err(error);
                }
            }
            "turn/started" if p["threadId"] == root => self.started(pipe, &p["turn"]).await?,
            "turn/completed" if p["threadId"] == root => self.completed(&p["turn"])?,
            "thread/closed" if p["threadId"] == root => {
                bail!("Codex closed this thread before completion. Check the local changes.")
            }
            "thread/goal/updated" if self.acknowledged && p["threadId"] == root => {
                if let Some(goal) = &mut self.goal {
                    // Out-of-order completion from an earlier activation must
                    // never mark the new objective complete. Null is reserved
                    // for thread-level updates, including our own pause.
                    let current = if self.turn.is_empty() {
                        self.last_turn.as_deref()
                    } else {
                        Some(self.turn.as_str())
                    };
                    if p["turnId"].is_null() || current.is_some_and(|id| p["turnId"] == id) {
                        goal.update(&p["goal"], &self.feed)?;
                    }
                } else if p["goal"]["status"] == "active" {
                    bail!("Unexpected Codex goal activation. Check the goal before continuing.");
                }
            }
            "thread/goal/cleared"
                if self.acknowledged && p["threadId"] == root && self.goal.is_some() =>
            {
                self.goal = None;
                bail!("The Codex goal was cleared while running.")
            }
            "mcpServer/startupStatus/updated"
                if self
                    .request
                    .options
                    .mcp
                    .as_ref()
                    .is_some_and(|(server, _)| p["name"] == *server)
                    && (p["threadId"].is_null() || p["threadId"] == root)
                    && matches!(string(&p["status"]), "failed" | "cancelled") =>
            {
                bail!(
                    "The selected MCP server is unavailable. Check its configuration and sign-in."
                )
            }
            // Metadata can arrive between two provider-initiated goal turns.
            _ if !self.turn.is_empty()
                || (method == "thread/started"
                    && (p["thread"]["id"] == root
                        || self.feed.children.contains_key(string(&p["thread"]["id"])))) =>
            {
                let pending = self.feed.pending.pending.len();
                if self.feed.notify(method, p, &self.turn, &self.request.cwd)? {
                    self.send(
                        pipe,
                        "thread/read",
                        json!({"threadId":p["threadId"],"includeTurns":false}),
                        Pending::Metadata {
                            thread: string(&p["threadId"]).into(),
                            required: !self.feed.children.contains_key(string(&p["threadId"])),
                        },
                    )
                    .await?;
                }
                // A request withdrawn before a decision, or declined by the
                // provider itself, cannot authorize a follow-up or goal turn.
                let declined = std::mem::take(&mut self.feed.declined);
                if declined {
                    (self.feed.emit)(Signal::Denied);
                }
                if declined || self.feed.pending.pending.len() < pending {
                    ensure!(
                        self.goal.is_none(),
                        "A permission was declined or withdrawn. Check the goal before resuming."
                    );
                }
                if method == "thread/tokenUsage/updated"
                    && p["threadId"] == root
                    && p["turnId"] == self.turn
                    && let Some(goal) = &mut self.goal
                {
                    goal.usage(&p["tokenUsage"], self.feed.emit)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn done(&self) -> bool {
        if !self.acknowledged || !self.turn.is_empty() {
            return false;
        }
        match &self.request.options.operation {
            NativeOperation::CompleteGoal | NativeOperation::ClearGoal => true,
            NativeOperation::Goal { .. } => {
                self.goal.as_ref().is_some_and(|g| !g.active())
                    && !self
                        .outstanding
                        .values()
                        .any(|msg| matches!(msg, Pending::Pause))
            }
            _ => !self.ended.is_empty(),
        }
    }

    // Give Stop and explicit decisions priority, while letting the lead
    // and specialists make progress even during large command output.
    async fn read(&mut self, pipe: &mut Pipe, waiting: bool) -> Result<Input> {
        tokio::select! {
            msg = pipe.read_event(waiting) => msg.map(Input::Lead),
            update = self.team.next(), if self.team.busy() => update.map(Input::Team),
        }
    }

    async fn specialist(&mut self, pipe: &mut Pipe, update: delegation::Change) -> Result<()> {
        if self.team.missing_usage
            && let Some(goal) = &mut self.goal
            && goal.active()
            && goal.budgeted()
            && !goal.pause_requested
        {
            // Let the lead integrate this answer, but stop a budgeted run
            // if we can no longer account for the configured limit.
            goal.finalize_after_turn()?;
            goal.pause_requested = true;
            self.send(
                pipe,
                "thread/goal/set",
                goals::pause(self.feed.root),
                Pending::Pause,
            )
            .await?;
            self.status("Missing specialist usage · pausing after this turn");
        }
        match update {
            delegation::Change::Denied => ensure!(
                self.goal.is_none(),
                "Specialist permission declined. Check the goal before resuming."
            ),
            delegation::Change::Report(reply) => pipe.send(reply).await?,
            delegation::Change::Usage(spend) => {
                if let Some(goal) = &mut self.goal {
                    goal.delegates(spend, self.feed.emit)?;
                }
            }
            delegation::Change::Continue => {}
        }
        Ok(())
    }

    pub(super) async fn drive(
        &mut self,
        pipe: &mut Pipe,
        controls: &mut Controls,
        request: Value,
    ) -> Result<()> {
        // The engine limits unverified resumes before dispatch. Only a
        // brand-new goal learns its owner for the first time at this point.
        if self.request.session.is_none()
            && pipe.account.is_none()
            && self.request.options.dispatch_id.is_some()
            && let Some(goal) = &mut self.goal
        {
            goal.limit_to_one();
        }
        pipe.send(request).await?;
        while !self.done() {
            let waiting = !self.feed.pending.pending.is_empty() || self.team.busy();
            tokio::select! {
                biased;
                control = controls.recv() => self.control(pipe, control).await?,
                _ = tokio::time::sleep_until(self.deadline), if self.turn.is_empty() && !waiting =>
                    bail!("Codex did not confirm the operation. Verify the conversation before resuming."),
                input = self.read(pipe, waiting) => match input? {
                    Input::Lead(msg) => self.event(pipe, msg).await?,
                    Input::Team(change) => self.specialist(pipe, change).await?,
                },
            }
        }
        Ok(())
    }

    // Do not wait indefinitely for acknowledgments while shutting down a
    // broken stream. Pipe::close owns the final process-group boundary.
    pub(super) async fn finish(&mut self, pipe: &mut Pipe, interrupted: bool) {
        if !self.turn.is_empty()
            && !self.request.options.read_only
            && matches!(self.request.options.operation, NativeOperation::Goal { .. })
        {
            (self.feed.emit)(Signal::SteeringClosed);
        }
        for pending in self.outstanding.values() {
            if matches!(pending, Pending::Steer { .. }) {
                self.status("Steering delivery not confirmed");
            }
        }
        // No ticket can still be answered after the reader exits. Dismiss
        // them together before attempting bounded provider cleanup.
        self.team.interrupt();
        self.feed.pending.cancel(|_| true, self.feed.emit);
        if let Some(goal) = &mut self.goal {
            goal.finish_turn(self.feed.emit);
        }
        let _ = timeout(Duration::from_secs(1), async {
            if self
                .goal
                .as_ref()
                .is_some_and(|goal| goal.active() && !goal.pause_requested)
            {
                let _ = self
                    .send(
                        pipe,
                        "thread/goal/set",
                        goals::pause(self.feed.root),
                        Pending::Pause,
                    )
                    .await;
            }
            if interrupted && !self.turn.is_empty() {
                let _ = self
                    .interrupt(pipe, self.feed.root.into(), self.turn.clone())
                    .await;
            }
            let mut active: Vec<_> = self
                .feed
                .children
                .iter()
                .filter_map(|(id, child)| Some((id.clone(), child.turn.clone()?)))
                .collect();
            active.sort_unstable();
            for (id, turn) in active {
                let _ = self.interrupt(pipe, id, turn).await;
            }
        })
        .await;
        let spend = self.team.shutdown().await;
        if let Some(goal) = &mut self.goal {
            // Persist reports already queued when Stop won the select.
            // There is no further turn to interrupt on budget exhaustion.
            let _ = goal.delegates(spend, self.feed.emit);
        }
        if !interrupted && let Some(access) = &self.request.options.delegation {
            self.team.check_reports(access);
        }
        self.feed.finish_children(interrupted);
    }
}
