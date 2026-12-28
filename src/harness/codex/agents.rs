//! An app-server instance belongs to one root conversation. A child may have a
//! nickname in common with another agent or receive its name after its first
//! command. Thread IDs, never display labels, own approvals and tool output.
use super::*;

pub(super) struct Approval {
    pub(super) id: Value,
    pub(super) thread: String,
    pub(super) mcp: bool,
}

impl Approval {
    pub(super) fn response(&self, allow: bool) -> Value {
        let decision = if allow { "accept" } else { "decline" };
        if self.mcp {
            let content = if allow { json!({}) } else { Value::Null };
            // Never echo an _meta.persist suggestion back to Codex.
            json!({"id":self.id,"result":{"action":decision,"content":content,"_meta":null}})
        } else {
            json!({"id":self.id,"result":{"decision":decision}})
        }
    }
}

pub(super) struct Agent {
    pub(super) parent: String,
    pub(super) name: String,
    task: String,
    pub(super) turn: Option<String>,
    pub(super) direct: bool,
    metadata_checked: bool,
    ended: HashSet<String>,
    closed: bool,
    status: String,
}

// Listener attachment races the parent's spawn report. Only buffer turns
// explicitly correlated to this active root. Never buffer permission requests.
struct Orphan {
    turn: String,
    activity: Vec<(String, Value)>,
    bytes: usize,
    finished: Option<(String, String)>,
}

// Only retain the child metadata needed to prove its ancestry. The thread
// object can contain a large history, including material outside this turn.
struct Lineage {
    parent: String,
    name: String,
    role: String,
    direct: Option<bool>,
}

pub(super) struct Feed<'a> {
    pub(super) root: &'a str,
    pub(super) emit: Sink<'a>,
    pub(super) children: HashMap<String, Agent>,
    pub(super) pending: Approvals<Approval>,
    pub(super) declined: bool,
    read_only: bool,
    full_access: bool,
    provider: &'static str,
    mcp: Option<&'a (String, String)>,
    orphans: HashMap<String, Orphan>,
    descendants: HashMap<String, Lineage>,
    rejected: HashSet<String>,
    pub(super) started: HashSet<String>,
    pub(super) completed: HashSet<String>,
    pub(super) text_bytes: HashMap<String, usize>,
    pub(super) file_output: HashSet<String>,
    pub(super) summary_parts: HashMap<String, u64>,
    pub(super) thoughts: HashMap<String, std::time::Instant>,
    pub(super) commands: HashMap<String, String>,
    pub(super) usage: usage::Codex,
    pub(super) compacted: bool,
    pub(super) measure_progress: bool,
    pub(super) progress: Option<blake3::Hasher>,
}

impl<'a> Feed<'a> {
    pub(super) fn new(root: &'a str, emit: Sink<'a>, t: &'a Turn) -> Self {
        Self {
            root,
            emit,
            children: HashMap::new(),
            pending: Approvals::new(),
            declined: false,
            read_only: t.options.read_only,
            full_access: t.options.full_access(),
            provider: model_provider(t),
            mcp: t.options.mcp.as_ref(),
            orphans: HashMap::new(),
            descendants: HashMap::new(),
            rejected: HashSet::new(),
            started: HashSet::new(),
            completed: HashSet::new(),
            text_bytes: HashMap::new(),
            file_output: HashSet::new(),
            summary_parts: HashMap::new(),
            thoughts: HashMap::new(),
            commands: HashMap::new(),
            usage: usage::Codex::default(),
            compacted: false,
            // Codex sees tool activity, child work and compaction that may
            // produce no visible transcript delta. Let its native blocker
            // detection govern continuous goals.
            measure_progress: matches!(t.options.operation, NativeOperation::Goal { max_turns, .. } if max_turns != 0),
            progress: None,
        }
    }

    pub(super) fn scope(&self, thread: &str, row: &mut Activity) {
        if let Some(agent) = self.children.get(thread) {
            row.actor = thread.into();
            if agent.parent != self.root {
                row.parent.clone_from(&agent.parent);
            }
            row.agent.clone_from(&agent.name);
        }
    }

    fn active(&self, p: &Value, root_turn: &str) -> bool {
        let (Some(thread), Some(turn)) = (p["threadId"].as_str(), p["turnId"].as_str()) else {
            return false;
        };
        !root_turn.is_empty()
            && if thread == self.root {
                turn == root_turn
            } else {
                self.children.get(thread).and_then(|a| a.turn.as_deref()) == Some(turn)
            }
    }

    // Returns false if this turn is blocked by an unsupported request.
    pub(super) async fn request(
        &mut self,
        pipe: &mut Pipe,
        method: &str,
        p: &Value,
        id: &Value,
        cwd: &Path,
        turn: &str,
    ) -> Result<bool> {
        ensure!(
            id.is_i64() || id.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 256),
            "Malformed Codex approval ID"
        );
        let key = id.to_string();
        if self.pending.seen.contains(&key) {
            // A repeated callback must not create another ticket or replay a
            // decision that may already have reached the server.
            return Ok(true);
        }
        let thread = string(&p["threadId"]);
        let active = self.active(p, turn);
        let mcp = method == "mcpServer/elicitation/request";
        let ticket = Approval {
            id: id.clone(),
            thread: thread.into(),
            mcp,
        };
        let question = if mcp {
            let meta = &p["_meta"];
            let schema = &p["requestedSchema"];
            let trusted = !self.read_only
                && active
                && thread == self.root
                && p["environmentId"].is_null()
                && local_scope(p, cwd, false)
                && p["mode"] == "form"
                && schema["type"] == "object"
                && schema["properties"]
                    .as_object()
                    .is_some_and(|properties| properties.is_empty())
                && (schema["required"].is_null()
                    || schema["required"].as_array().is_some_and(Vec::is_empty))
                && meta["codex_approval_kind"] == "mcp_tool_call"
                && meta["codex_requires_user_input"] != true
                && self.mcp.is_some_and(|(server, tool)| {
                    p["serverName"] == *server && meta["tool_name"] == *tool
                });
            if !trusted {
                pipe.send(ticket.response(false)).await?;
                self.pending.seen.insert(key);
                (self.emit)(Signal::Status(
                    "Declined an unselected MCP tool or unsupported form".into(),
                ));
                return Ok(!active);
            }
            let (server, tool) = self.mcp.take().context("Missing selected MCP tool")?;
            format!("Allow {server} to run {tool} once?")
        } else if !active {
            unsupported(pipe, id).await?;
            self.pending.seen.insert(key);
            return Ok(true);
        } else {
            match method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    let command = string(&p["command"]);
                    let decisions = &p["availableDecisions"];
                    let allowed = !self.read_only
                        && !command.is_empty()
                        && (self.full_access || command.len() <= 1500)
                        && local_scope(p, cwd, false)
                        && method == "item/commandExecution/requestApproval"
                        && p["networkApprovalContext"].is_null()
                        && p["additionalPermissions"].is_null()
                        && (p.get("kind").is_none() || p["kind"] == "command")
                        && (decisions.is_null() || array(decisions).iter().any(|d| d == "accept"))
                        && p["cwd"].as_str().is_some_and(|dir| {
                            Path::new(dir).is_absolute()
                                && Path::new(dir)
                                    .canonicalize()
                                    .is_ok_and(|d| d.starts_with(cwd))
                        });
                    if !allowed {
                        pipe.send(ticket.response(false)).await?;
                        self.pending.seen.insert(key);
                        (self.emit)(Signal::Status(if self.read_only {
                            "Declined tool access during read-only visual review".into()
                        } else {
                            "Declined an unsupported command or extended write request".into()
                        }));
                        return Ok(false);
                    }
                    let who = self
                        .children
                        .get(thread)
                        .map(|a| format!("Subagent {} · {thread}\n", a.name))
                        .unwrap_or_default();
                    format!(
                        "{who}Run once with elevated access in {}?\n{command}",
                        string(&p["cwd"])
                    )
                }
                "item/permissions/requestApproval" => {
                    pipe.send(json!({"id":id,"result":{"permissions":{},"scope":"turn"}}))
                        .await?;
                    self.pending.seen.insert(key);
                    (self.emit)(Signal::Status(
                        "Declined additional filesystem or network access".into(),
                    ));
                    return Ok(false);
                }
                _ => {
                    unsupported(pipe, id).await?;
                    self.pending.seen.insert(key);
                    (self.emit)(Signal::Status(
                        "Declined an unsupported Codex request".into(),
                    ));
                    return Ok(false);
                }
            }
        };
        if self.full_access {
            self.pending.seen.insert(key);
            pipe.send(ticket.response(true)).await?;
            (self.emit)(Signal::Status(if mcp {
                "Allowed the selected local tool for this message".into()
            } else {
                "Allowed local command".into()
            }));
            return Ok(true);
        }
        let actor = if thread == self.root {
            String::new()
        } else {
            thread.into()
        };
        self.pending
            .ask_for(actor, key, question, ticket, self.emit)?;
        Ok(true)
    }

    pub(super) fn register(&mut self, parent: &str, id: &str, name: &str, task: &str) {
        if id == self.root
            || self.rejected.contains(id)
            || self.rejected.contains(parent)
            || self
                .descendants
                .get(id)
                .is_some_and(|metadata| metadata.parent != parent)
            || !identifier(id)
            || (parent != self.root && !self.children.get(parent).is_some_and(|a| a.turn.is_some()))
        {
            return;
        }
        let child = self.children.entry(id.into()).or_insert_with(|| Agent {
            parent: parent.into(),
            name: id.into(),
            task: String::new(),
            turn: None,
            direct: false,
            metadata_checked: false,
            closed: false,
            status: "running".into(),
            ended: HashSet::new(),
        });
        if child.parent != parent || child.closed {
            return;
        }
        if !name.is_empty() {
            child.name = label(name);
        }
        if !task.is_empty() && (child.task.is_empty() || name.is_empty()) {
            child.task = label(task);
        }
        if let Some(orphan) = self.orphans.remove(id)
            && child.turn.is_none()
            && !child.ended.contains(&orphan.turn)
        {
            child.turn = Some(orphan.turn);
            self.report(id, "");
            for (method, params) in orphan.activity {
                self.item(&method, &params, id);
            }
            self.attach_descendants(id);
            if let Some((status, error)) = orphan.finished {
                self.state(id, &status, &error);
            }
        } else {
            self.report(id, "");
        }
    }

    // An unrecognized foreign branch can be ignored. If a valid spawn
    // already admitted it, stop reading the stream immediately and retain
    // all turn IDs so Runtime::finish can interrupt surviving descendants.
    fn reject_branch(&mut self, id: &str) -> Result<()> {
        ensure!(
            !self.children.contains_key(id),
            "Codex returned conflicting subagent metadata. Check the local checkout before resuming."
        );
        let mut branch = vec![id.to_owned()];
        while let Some(id) = branch.pop() {
            if !self.rejected.insert(id.clone()) {
                continue;
            }
            branch.extend(
                self.descendants
                    .iter()
                    .filter(|(_, child)| child.parent == id)
                    .map(|(key, _)| key.clone()),
            );
            self.orphans.remove(&id);
            self.descendants.remove(&id);
        }
        Ok(())
    }

    pub(super) fn metadata(&mut self, t: &Value, cwd: &Path) -> Result<()> {
        let source = &t["source"];
        let spawn = &source.get("subagent").unwrap_or(&source["subAgent"])["thread_spawn"];
        let parent = t["parentThreadId"]
            .as_str()
            .unwrap_or_else(|| string(&spawn["parent_thread_id"]));
        let id = string(&t["id"]);
        if id == self.root || !identifier(id) {
            return Ok(());
        }
        let depth = spawn["depth"].as_u64();
        if self.read_only
            || !identifier(parent)
            || id == parent
            || self.rejected.contains(parent)
            || self.rejected.contains(id)
            || self
                .descendants
                .get(id)
                .is_some_and(|metadata| metadata.parent != parent)
            || (parent != self.root
                && !self.children.contains_key(parent)
                && !depth.is_some_and(|n| n >= 2))
            || self
                .children
                .get(id)
                .is_some_and(|agent| agent.parent != parent)
            || spawn["parent_thread_id"]
                .as_str()
                .is_some_and(|s| s != parent)
            || !t["cwd"].as_str().is_some_and(|s| Path::new(s) == cwd)
            || !local_scope(t, cwd, false)
            || t["modelProvider"]
                .as_str()
                .is_some_and(|s| s != self.provider)
            || matches!(source, Value::Object(_)) && spawn.is_null()
        {
            // A foreign workspace or conflicting ancestry can never become
            // eligible merely by repeating an otherwise plausible turn ID.
            return self.reject_branch(id);
        }
        let metadata = Lineage {
            parent: parent.into(),
            name: label(
                t["agentNickname"]
                    .as_str()
                    .or_else(|| spawn["agent_nickname"].as_str())
                    .unwrap_or_else(|| string(&spawn["agent_path"])),
            ),
            role: label(
                t["agentRole"]
                    .as_str()
                    .unwrap_or_else(|| string(&spawn["agent_role"])),
            ),
            direct: t["canAcceptDirectInput"].as_bool(),
        };
        if parent != self.root && !self.children.get(parent).is_some_and(|a| a.turn.is_some()) {
            if self.descendants.len() < 16 {
                self.descendants.insert(id.into(), metadata);
            }
            return Ok(());
        }
        self.attach(id, metadata);
        Ok(())
    }

    fn attach_descendants(&mut self, parent: &str) {
        let mut children: Vec<_> = self
            .descendants
            .iter()
            .filter(|(_, meta)| meta.parent == parent)
            .map(|(id, _)| id.clone())
            .collect();
        children.sort_unstable();
        for id in children {
            if let Some(metadata) = self.descendants.remove(&id) {
                self.attach(&id, metadata);
            }
        }
    }

    fn attach(&mut self, id: &str, metadata: Lineage) {
        self.register(&metadata.parent, id, &metadata.name, &metadata.role);
        if let Some(agent) = self.children.get_mut(id)
            && agent.parent == metadata.parent
            && !agent.closed
        {
            agent.metadata_checked = true;
            if let Some(direct) = metadata.direct
                && agent.direct != direct
            {
                agent.direct = direct;
                self.report(id, "");
            }
        }
    }

    fn report(&self, id: &str, text: &str) {
        let Some(a) = self.children.get(id) else {
            return;
        };
        let mut row = Activity {
            key: format!("agent/{id}"),
            kind: "subagent".into(),
            title: if a.task.is_empty() {
                "Subagent".into()
            } else {
                format!("Subagent · {}", a.task)
            },
            text: text.into(),
            status: a.status.clone(),
            live_turn: a.turn.clone().unwrap_or_default(),
            direct_input: a.turn.is_some() && a.direct,
            ..Default::default()
        };
        self.scope(id, &mut row);
        (self.emit)(Signal::Activity(row));
    }

    // agentsStates and subAgentActivity have no receiver turn ID. Their
    // last-known status can arrive after a subsequent turn has started.
    // Keep unbound reports on the sender instead of invalidating a live
    // receiver or rewriting the result of a specific completed turn.
    pub(super) fn aggregate(&mut self, id: &str, status: &str, text: &str) -> bool {
        let Some(agent) = self.children.get(id) else {
            return false;
        };
        if agent.closed || agent.turn.is_some() {
            return false;
        }
        if !agent.ended.is_empty() {
            if agent.ended.len() == 1
                && status == "done"
                && agent.status.split(" · ").next() == Some(status)
                && !text.is_empty()
            {
                // A sole completed child can also have its result delivered
                // by the parent. Retain the qualified status and duration.
                self.report(id, text);
                return true;
            }
            return false;
        }
        self.state(id, status, text);
        true
    }

    pub(super) fn state(&mut self, id: &str, status: &str, text: &str) {
        let Some(a) = self.children.get_mut(id) else {
            return;
        };
        if a.closed || (status == "running" && !a.ended.is_empty() && a.turn.is_none()) {
            return;
        }
        // A later aggregate wait/close report may omit duration or merely
        // describe the agent exiting. Preserve the actual turn failure.
        if a.turn.is_none() && !a.ended.is_empty() {
            let previous = a.status.split(" · ").next().unwrap_or_default();
            if previous == status {
                if !text.is_empty() {
                    self.report(id, text);
                }
                return;
            }
            if matches!(previous, "failed" | "interrupted") || status == "ended" {
                return;
            }
        }
        if status != "running" {
            if let Some(turn) = a.turn.take() {
                a.ended.insert(turn);
            }
            self.pending.cancel(|req| req.thread == id, self.emit);
        }
        if a.status == status && text.is_empty() {
            return;
        }
        a.status = status.into();
        self.report(id, text);
    }

    pub(super) fn finish_children(&mut self, interrupted: bool) {
        self.orphans.clear();
        let mut active: Vec<_> = self
            .children
            .iter()
            .filter(|(_, a)| a.turn.is_some() || a.status == "running")
            .map(|(id, _)| id.clone())
            .collect();
        active.sort_unstable();
        for id in active {
            self.state(&id, if interrupted { "interrupted" } else { "ended" }, "");
        }
    }

    // The app server can deliver a child's first turn without thread/started,
    // even after a confirmed spawn. Read metadata once to get its name and
    // input capability. Never load a child transcript just to inspect it.
    fn begin_child(&mut self, id: &str, started: &Value, root_turn: &str) -> bool {
        let key = string(&started["id"]);
        if !identifier(key)
            || !identifier(id)
            || id == self.root
            || self.rejected.contains(id)
            || started["rootTurnId"]
                .as_str()
                .is_some_and(|s| s != root_turn)
        {
            return false;
        }
        if let Some(a) = self.children.get_mut(id) {
            if !a.closed && a.turn.is_none() && !a.ended.contains(key) {
                a.turn = Some(key.into());
                a.status = "running".into();
                let lookup = !std::mem::replace(&mut a.metadata_checked, true);
                self.report(id, "");
                self.attach_descendants(id);
                return lookup;
            }
        } else if started["rootTurnId"] == root_turn
            && !self.orphans.contains_key(id)
            && self.orphans.len() < 16
        {
            self.orphans.insert(
                id.into(),
                Orphan {
                    turn: key.into(),
                    activity: Vec::new(),
                    bytes: 0,
                    finished: None,
                },
            );
            return !self.descendants.contains_key(id);
        }
        false
    }

    pub(super) fn notify(
        &mut self,
        method: &str,
        p: &Value,
        turn: &str,
        cwd: &Path,
    ) -> Result<bool> {
        let id = string(&p["threadId"]);
        match method {
            "thread/started" if p["thread"]["id"] == self.root => {
                let root = &p["thread"];
                ensure!(
                    local_scope(root, cwd, self.read_only)
                        && root
                            .get("cwd")
                            .is_none_or(|v| v.as_str().is_some_and(|s| Path::new(s) == cwd)),
                    "Codex changed the local checkout. Check the conversation before resuming."
                );
            }
            "thread/started" => self.metadata(&p["thread"], cwd)?,
            "turn/started" => return Ok(self.begin_child(id, &p["turn"], turn)),
            "turn/completed" => {
                let state = match string(&p["turn"]["status"]) {
                    "completed" => "done",
                    "interrupted" => "interrupted",
                    "failed" => "failed",
                    _ => "ended",
                };
                let status = if let Some(ms) = p["turn"]["durationMs"].as_u64() {
                    format!("{state} · {:.1}s", ms as f64 / 1000.)
                } else {
                    state.into()
                };
                let error = if p["turn"]["error"].is_object() {
                    provider_error(&p["turn"]["error"]).to_string()
                } else {
                    String::new()
                };
                if self
                    .children
                    .get(id)
                    .and_then(|a| a.turn.as_deref())
                    .is_some_and(|s| p["turn"]["id"] == s)
                {
                    self.state(id, &status, &error);
                } else if let Some(orphan) = self.orphans.get_mut(id)
                    && p["turn"]["id"] == orphan.turn
                    && orphan.finished.is_none()
                {
                    orphan.finished = Some((status, error));
                }
            }
            "thread/closed" => {
                self.orphans.remove(id);
                self.descendants.remove(id);
                if self.children.get(id).is_some_and(|a| a.status == "running") {
                    self.state(id, "ended", "");
                }
                if let Some(a) = self.children.get_mut(id) {
                    a.closed = true;
                }
            }
            "thread/status/changed" if p["status"]["type"] == "systemError" => {
                self.state(id, "failed", "");
            }
            "serverRequest/resolved" => self.pending.cancel(
                |req| req.thread == id && req.id == p["requestId"],
                self.emit,
            ),
            _ if !self.active(p, turn) => {
                if method.starts_with("item/")
                    && !method.starts_with("item/reasoning/")
                    && p["item"]["type"] != "reasoning"
                    && let Some(a) = self.orphans.get_mut(id)
                    && p["turnId"] == a.turn
                    && a.finished.is_none()
                    && a.activity.len() < 32
                    && a.bytes < 128 * 1024
                {
                    a.bytes = a.bytes.saturating_add(serde_json::to_vec(p)?.len());
                    if a.bytes <= 128 * 1024 {
                        a.activity.push((method.into(), p.clone()));
                    }
                }
            }
            "thread/tokenUsage/updated" if id == self.root => {
                self.usage.snapshot(&p["tokenUsage"], self.emit)
            }
            "model/rerouted" => bail!("Codex rerouted to another model. Stopped the attempt"),
            "error" => {
                let reason = provider_error(&p["error"]);
                if p["willRetry"] == true {
                    (self.emit)(Signal::Status(format!("Retrying · {reason}")))
                } else if id == self.root {
                    return Err(reason);
                } else {
                    self.state(id, "failed", &reason.to_string())
                }
            }
            "turn/plan/updated" => self.item(method, p, id),
            _ if method.starts_with("item/") => self.item(method, p, id),
            _ => {}
        }
        Ok(false)
    }
}
