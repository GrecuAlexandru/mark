use super::*;

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;

fn rpc_ok(value: &Value) -> Result<()> {
    if let Some(error) = value.get("error") {
        bail!(
            "Codex: {}",
            label(error["message"].as_str().unwrap_or("request failed"))
        );
    }
    ensure!(value.get("result").is_some(), "Missing Codex result");
    Ok(())
}

async fn unsupported(pipe: &mut Pipe, id: &Value) -> Result<()> {
    pipe.send(json!({"id":id,"error":{"code":-32601,"message":"Unsupported by Mark"}}))
        .await
}

async fn call(pipe: &mut Pipe, id: u64, method: &str, params: Value) -> Result<Value> {
    let mut request = json!({"id":id, "method":method});
    if !params.is_null() {
        request["params"] = params;
    }
    pipe.send(request).await?;
    loop {
        let mut v = pipe.next().await?;
        if v.get("method").is_some() {
            if let Some(id) = v.get("id") {
                unsupported(pipe, id).await?;
            }
        } else if v["id"] == id {
            rpc_ok(&v)?;
            return Ok(v["result"].take());
        }
    }
}

async fn authenticate(pipe: &mut Pipe) -> Result<()> {
    call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")}
        }),
    )
    .await?;
    pipe.send(json!({"method":"initialized"})).await?;
    let account = call(pipe, 2, "account/read", json!({"refreshToken":false})).await?;
    ensure!(
        account["account"]["type"] == "chatgpt",
        Problem::SignedOut(
            if account["account"].is_null() {
                "Sign in with your ChatGPT plan"
            } else {
                "Codex uses an API key. Sign in with your ChatGPT plan instead"
            }
            .into()
        )
    );
    Ok(())
}

pub(super) async fn limits(pipe: &mut Pipe) -> Result<Vec<Limit>> {
    authenticate(pipe).await?;
    let reply = call(pipe, 3, "account/rateLimits/read", Value::Null).await?;
    Ok(usage::codex_limits(&reply))
}

pub(super) async fn initialize(pipe: &mut Pipe) -> Result<Catalog> {
    authenticate(pipe).await?;
    let mut list = Catalog {
        source: "Codex · ChatGPT".into(),
        models: vec![],
    };
    let mut cursor = Value::Null;
    for page in 0..16 {
        let result = call(
            pipe,
            3 + page,
            "model/list",
            json!({
                "limit":100, "includeHidden":false, "cursor":cursor
            }),
        )
        .await?;
        for entry in result["data"]
            .as_array()
            .context("Unsupported Codex model catalog")?
        {
            let Some(name) = entry["model"].as_str() else {
                continue;
            };
            let efforts = entry["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e["reasoningEffort"].as_str().map(String::from))
                .collect();
            let images = entry["inputModalities"]
                .as_array()
                .is_some_and(|v| v.iter().any(|e| e == "image"));
            list.models.push(Model {
                id: name.into(),
                name: label(string(&entry["displayName"])),
                note: label(string(&entry["description"])),
                efforts,
                images,
            });
        }
        let Some(next) = result["nextCursor"].as_str() else {
            break;
        };
        ensure!(cursor != next, "Repeated Codex model cursor");
        cursor = json!(next);
    }
    ensure!(!list.models.is_empty(), "Empty Codex model catalog");
    Ok(list)
}

pub(super) async fn start_thread(pipe: &mut Pipe, t: &Turn) -> Result<String> {
    let mut params = json!({
        "cwd":t.cwd, "model":t.model, "modelProvider":"openai",
        "approvalPolicy":"on-request", "approvalsReviewer":"user", "sandbox":"workspace-write",
        "config":{"model_reasoning_effort":t.effort}
    });
    let method = if let Some(id) = &t.session {
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        "thread/resume"
    } else {
        "thread/start"
    };
    let reply = call(pipe, 30, method, params).await?;
    ensure!(
        reply["modelProvider"] == "openai"
            && reply["model"] == t.model
            && reply["reasoningEffort"] == t.effort,
        "Codex changed the model or reasoning effort"
    );
    let sandbox = &reply["sandbox"];
    ensure!(
        reply["cwd"] == json!(t.cwd)
            && reply["approvalPolicy"] == "on-request"
            && reply["approvalsReviewer"] == "user"
            && sandbox["type"] == "workspaceWrite"
            && sandbox["writableRoots"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && sandbox["networkAccess"] == false
            && sandbox["excludeSlashTmp"] == true
            && sandbox["excludeTmpdirEnvVar"] == true,
        "Codex did not confirm the requested workspace sandbox"
    );
    let id = reply["thread"]["id"]
        .as_str()
        .context("Missing Codex thread ID")?;
    ensure!(
        identifier(id) && t.session.as_deref().is_none_or(|old| old == id),
        "Codex resumed a different thread"
    );
    ensure!(
        reply["thread"]["status"]["type"] != "active",
        "Codex already has an active turn. Reconcile it before continuing"
    );
    Ok(id.into())
}

pub(super) async fn run(
    pipe: &mut Pipe,
    t: &Turn,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    let thread = tokio::select! {
        biased;
        _ = super::cancel_before_start(controls, emit) => bail!("Stopped before sending"),
        r = timeout(Duration::from_secs(30), start_thread(pipe, t)) => r.context("Codex thread handshake timed out")??,
    };
    emit(Signal::Session(thread.clone()));
    let mut input = vec![json!({"type":"text","text":t.prompt,"text_elements":[]})];
    input.extend(
        images
            .iter()
            .map(|png| json!({"type":"image","url":format!("data:image/png;base64,{png}")})),
    );
    pipe.send(json!({"id":31,"method":"turn/start","params":{
        "threadId":thread,"input":input,"cwd":t.cwd,"model":t.model,"effort":t.effort,"summary":"auto",
        "approvalPolicy":"on-request","approvalsReviewer":"user",
        "sandboxPolicy":{"type":"workspaceWrite","writableRoots":[],"networkAccess":false,
          "excludeSlashTmp":true,"excludeTmpdirEnvVar":true}
    }}))
    .await?;
    let mut turn = String::new();
    let mut feed = Feed::new(&thread, emit);
    let mut steering = HashMap::<u64, String>::new();
    let mut next = 32u64;
    let start_limit = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let msg = tokio::select! {
            _ = tokio::time::sleep_until(start_limit), if turn.is_empty() => bail!("Codex did not confirm turn start. Verify session before retrying"),
            control = controls.recv() => {
                match control {
                    Some(Control::Decide(key, allow)) => {
                        if let Some(Approval { id, .. }) = feed.pending.resolve(&key,emit) {
                            let decision = if allow {"accept"} else {"decline"};
                            pipe.send(json!({"id":id,"result":{"decision":decision}})).await?;
                        } else { emit(Signal::Status("Approval expired".into())); }
                    }
                    Some(Control::Steer(text)) if !turn.is_empty() && !text.trim().is_empty() => {
                        next+=1;
                        pipe.send(json!({"id":next,"method":"turn/steer","params":{
                            "threadId":thread,"expectedTurnId":turn,"input":[{"type":"text","text":text}]
                        }})).await?;
                        steering.insert(next, turn.clone());
                    }
                    Some(Control::Steer(_)) => emit(Signal::Status("No active turn. Steering was not delivered.".into())),
                    Some(Control::Stop) | None => {
                        if !turn.is_empty(){
                            pipe.send(json!({"id":next+1,"method":"turn/interrupt",
                                "params":{"threadId":thread,"turnId":turn}})).await?;
                        }
                        bail!("Codex stopped. Check the local files before resuming");
                    }
                }
                continue;
            },
            v = pipe.next() => v?,
        };
        let Some(method) = msg["method"].as_str() else {
            if msg["id"] == 31 {
                rpc_ok(&msg)?;
                let id = msg["result"]["turn"]["id"]
                    .as_str()
                    .context("Missing Codex turn ID")?;
                ensure!(
                    identifier(id) && (turn.is_empty() || turn == id),
                    "Unexpected Codex turn"
                );
                turn = id.into();
                emit(Signal::Steerable);
                emit(Signal::Status(format!(
                    "Codex · {} · {}",
                    t.model, t.effort
                )));
            } else if let Some(id) = msg["id"].as_u64().and_then(|id| steering.remove(&id)) {
                let text = if msg["result"]["turnId"] == id {
                    "Steering delivered"
                } else {
                    "Steering declined or stale. Send a new follow-up."
                };
                emit(Signal::Status(text.into()));
            }
            continue;
        };
        let p = &msg["params"];
        if let Some(id) = msg.get("id") {
            if feed.active(p, &turn) {
                feed.request(pipe, method, p, id, &t.cwd).await?;
            } else {
                unsupported(pipe, id).await?;
            }
            continue;
        }
        match method {
            "account/rateLimits/updated" => {
                let limits = usage::codex_limits(p);
                if !limits.is_empty() {
                    emit(Signal::Limits(limits));
                }
            }
            "account/updated" if p["authMode"].as_str().is_some_and(|s| s != "chatgpt") => {
                bail!("Codex account changed")
            }
            "turn/started" if p["threadId"] == thread && turn.is_empty() => {
                let id = p["turn"]["id"].as_str().context("Missing turn ID")?;
                ensure!(identifier(id), "Invalid turn ID");
                turn = id.into();
            }
            "turn/completed"
                if !turn.is_empty() && p["threadId"] == thread && p["turn"]["id"] == turn =>
            {
                ensure!(
                    feed.pending.pending.is_empty(),
                    "Codex completed with unresolved approvals"
                );
                if !steering.is_empty() {
                    emit(Signal::Status("Steering delivery not confirmed".into()));
                }
                ensure!(
                    p["turn"]["status"] == "completed",
                    "Codex {}: {}",
                    p["turn"]["status"].as_str().unwrap_or("ended"),
                    label(
                        p["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("check the local files")
                    )
                );
                return Ok(());
            }
            _ if !turn.is_empty() => feed.notify(method, p, &turn, &t.cwd)?,
            _ => {}
        }
    }
}

struct Approval {
    id: Value,
    thread: String,
}

struct Agent {
    parent: String,
    name: String,
    task: String,
    turn: Option<String>,
    ended: HashSet<String>,
}

// Each app-server process owns one root turn. Never resume or inject a turn to
// observe a subagent. Only native spawn records can extend this routing table.
struct Feed<'a> {
    root: &'a str,
    emit: Sink<'a>,
    children: HashMap<String, Agent>,
    pending: Approvals<Approval>,
    text_bytes: HashMap<String, usize>,
    file_output: HashSet<String>,
    summary_parts: HashMap<String, u64>,
    thoughts: HashMap<String, std::time::Instant>,
    commands: HashMap<String, String>,
    usage: usage::Codex,
}

impl<'a> Feed<'a> {
    fn new(root: &'a str, emit: Sink<'a>) -> Self {
        Self {
            root,
            emit,
            children: HashMap::new(),
            pending: Approvals::new(),
            text_bytes: HashMap::new(),
            file_output: HashSet::new(),
            summary_parts: HashMap::new(),
            thoughts: HashMap::new(),
            commands: HashMap::new(),
            usage: usage::Codex::default(),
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

    async fn request(
        &mut self,
        pipe: &mut Pipe,
        method: &str,
        p: &Value,
        id: &Value,
        cwd: &Path,
    ) -> Result<()> {
        let emit = self.emit;
        let thread = string(&p["threadId"]);
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let command = string(&p["command"]);
                let allowed = !command.is_empty()
                    && command.len() <= 1500
                    && method == "item/commandExecution/requestApproval"
                    && p["networkApprovalContext"].is_null()
                    && (p.get("kind").is_none() || p["kind"] == "command")
                    && p["cwd"].as_str().is_some_and(|dir| {
                        Path::new(dir).is_absolute()
                            && Path::new(dir)
                                .canonicalize()
                                .is_ok_and(|d| d.starts_with(cwd))
                    });
                if !allowed {
                    pipe.send(json!({"id":id,"result":{"decision":"decline"}}))
                        .await?;
                    emit(Signal::Status(
                        "Declined an unsupported command or extended write request".into(),
                    ));
                    return Ok(());
                }
                let who = self
                    .children
                    .get(thread)
                    .map(|a| format!("Subagent {} · {thread}\n", a.name))
                    .unwrap_or_default();
                self.pending.ask(
                    id.to_string(),
                    format!(
                        "{who}Run once with network access in {}?\n{command}",
                        string(&p["cwd"])
                    ),
                    Approval {
                        id: id.clone(),
                        thread: thread.into(),
                    },
                    emit,
                )?;
            }
            "item/permissions/requestApproval" => {
                pipe.send(json!({"id":id,"result":{"permissions":{},"scope":"turn"}}))
                    .await?;
                emit(Signal::Status(
                    "Declined additional filesystem or network access".into(),
                ));
            }
            _ => {
                unsupported(pipe, id).await?;
                emit(Signal::Status(format!(
                    "Unsupported Codex request · {}",
                    label(method)
                )));
            }
        }
        Ok(())
    }

    fn register(&mut self, parent: &str, id: &str, name: &str, task: &str) {
        if id == self.root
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
            ended: HashSet::new(),
        });
        if child.parent != parent {
            return;
        }
        if !name.is_empty() {
            child.name = label(name);
        }
        if !task.is_empty() && (child.task.is_empty() || name.is_empty()) {
            child.task = label(task);
        }
        self.state(id, "running", "");
    }

    fn state(&mut self, id: &str, status: &str, text: &str) {
        let Some(a) = self.children.get_mut(id) else {
            return;
        };
        if status != "running" {
            if let Some(turn) = a.turn.take() {
                a.ended.insert(turn);
            }
            self.pending.cancel(|req| req.thread == id, self.emit);
        }
        let title = if a.task.is_empty() {
            "Subagent".into()
        } else {
            format!("Subagent · {}", a.task)
        };
        (self.emit)(Signal::Activity(Activity {
            key: format!("agent/{id}"),
            kind: "subagent".into(),
            title,
            agent: a.name.clone(),
            text: text.into(),
            status: status.into(),
            ..Default::default()
        }));
    }

    fn notify(&mut self, method: &str, p: &Value, turn: &str, cwd: &Path) -> Result<()> {
        let id = string(&p["threadId"]);
        match method {
            "thread/started" => {
                let t = &p["thread"];
                let source = &t["source"]["subAgent"]["thread_spawn"];
                let parent = t["parentThreadId"]
                    .as_str()
                    .unwrap_or_else(|| string(&source["parent_thread_id"]));
                if !parent.is_empty()
                    && source["parent_thread_id"]
                        .as_str()
                        .is_none_or(|s| s == parent)
                    && t["cwd"].as_str().is_some_and(|s| Path::new(s) == cwd)
                    && t["modelProvider"].as_str().is_none_or(|s| s == "openai")
                {
                    self.register(
                        parent,
                        string(&t["id"]),
                        t["agentNickname"]
                            .as_str()
                            .unwrap_or_else(|| string(&source["agent_nickname"])),
                        string(&t["agentRole"]),
                    );
                }
            }
            "turn/started" => {
                let started = &p["turn"];
                let key = string(&started["id"]);
                if let Some(a) = self.children.get_mut(id)
                    && identifier(key)
                    && a.turn.is_none()
                    && !a.ended.contains(key)
                    && started["rootTurnId"].as_str().is_none_or(|s| s == turn)
                {
                    a.turn = Some(key.into());
                    self.state(id, "running", "");
                }
            }
            "turn/completed" => {
                if self
                    .children
                    .get(id)
                    .and_then(|a| a.turn.as_deref())
                    .is_some_and(|s| p["turn"]["id"] == s)
                {
                    self.state(
                        id,
                        status(&p["turn"], true),
                        string(&p["turn"]["error"]["message"]),
                    );
                }
            }
            "thread/closed" => {
                self.state(id, "ended", "");
                self.children.remove(id);
            }
            "thread/status/changed" => match string(&p["status"]["type"]) {
                "active" => self.state(id, "running", ""),
                "systemError" => self.state(id, "failed", ""),
                "idle" if self.children.get(id).is_some_and(|a| a.turn.is_some()) => {
                    self.state(id, "done", "")
                }
                _ => {}
            },
            "serverRequest/resolved" => self.pending.cancel(
                |req| req.thread == id && req.id == p["requestId"],
                self.emit,
            ),
            _ if !self.active(p, turn) => {}
            "thread/tokenUsage/updated" if id == self.root => {
                self.usage.snapshot(&p["tokenUsage"], self.emit)
            }
            "model/rerouted" => bail!("Codex rerouted to another model. Stopped the attempt"),
            "error" => {
                let reason = label(p["error"]["message"].as_str().unwrap_or("Codex error"));
                if p["willRetry"] == true {
                    (self.emit)(Signal::Status(format!("Retrying · {reason}")))
                } else if id == self.root {
                    bail!("{reason}")
                } else {
                    self.state(id, "failed", &reason)
                }
            }
            "turn/plan/updated" => self.item(method, p, id),
            _ if method.starts_with("item/") => self.item(method, p, id),
            _ => {}
        }
        Ok(())
    }

    fn item(&mut self, method: &str, p: &Value, thread: &str) {
        // Do not copy raw reasoning deltas into a timeline row, even temporarily.
        if method.starts_with("item/reasoning/")
            && !matches!(
                method,
                "item/reasoning/summaryTextDelta" | "item/reasoning/summaryPartAdded"
            )
        {
            return;
        }
        let i = &p["item"];
        let complete = method == "item/completed";
        let update = matches!(method, "item/started" | "item/completed");
        let (kind, id) = if update {
            let kind = string(&i["type"]);
            if kind.contains('/') {
                return;
            }
            (kind, string(&i["id"]))
        } else {
            (method, string(&p["itemId"]))
        };
        let mut key = format!("item/{thread}/{}/{id}", string(&p["turnId"]));
        if key.len() > 300 {
            key = blake3::hash(key.as_bytes()).to_string();
        }
        let mut row = Activity {
            key,
            status: status(i, complete).into(),
            agent: self
                .children
                .get(thread)
                .map(|a| a.name.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        if !update {
            row.append = true;
            row.text = string(&p["delta"]).into();
        }
        let (category, title) = match kind {
            "agentMessage" | "item/agentMessage/delta" => {
                if update {
                    row.text = string(&i["text"]).into();
                }
                if thread == self.root {
                    if !update && !row.text.is_empty() {
                        let n = self.text_bytes.entry(row.key.clone()).or_default();
                        *n = n.saturating_add(row.text.len());
                        (self.emit)(Signal::Text(row.text.clone()));
                    } else if complete {
                        let sent = self.text_bytes.remove(&row.key).unwrap_or_default();
                        if let Some(tail) = row.text.get(sent..).filter(|s| !s.is_empty()) {
                            (self.emit)(Signal::Text(tail.into()));
                        }
                    }
                }
                ("assistant", "Codex".into())
            }
            "commandExecution" => {
                let cmd = string(&i["command"]);
                let title = cmd.to_owned();
                row.text = string(&i["aggregatedOutput"]).to_owned();
                row.cwd = string(&i["cwd"]).to_owned();
                if complete {
                    self.commands.remove(&row.key);
                    if let Some(ms) = i["durationMs"].as_u64() {
                        if let Some(code) = i["exitCode"].as_i64() {
                            row.status.push_str(&format!(" · Exit {code}"));
                        }
                        row.status
                            .push_str(&format!(" · {:.1}s", ms as f64 / 1000.));
                    }
                    if let Some(code) = i["exitCode"].as_i64().filter(|c| *c != 0) {
                        row.append = row.text.is_empty();
                        row.text.push_str(&format!("\nExit code {code}"));
                    }
                } else {
                    self.commands.insert(row.key.clone(), title.clone());
                }
                ("command", title)
            }
            "item/commandExecution/outputDelta" => (
                "command",
                self.commands.get(&row.key).cloned().unwrap_or_default(),
            ),
            "fileChange" | "item/fileChange/patchUpdated" => {
                let changes = if update { &i["changes"] } else { &p["changes"] };
                row.append = false;
                let mut paths = Vec::new();
                for change in array(changes) {
                    let path = string(&change["path"]);
                    let action = string(&change["kind"]["type"]);
                    let display = if let Some(to) = change["kind"]["move_path"].as_str() {
                        format!("{path} → {to}")
                    } else {
                        path.to_owned()
                    };
                    row.text.push_str(&format!(
                        "{action} {display}\n{}\n",
                        string(&change["diff"])
                    ));
                    paths.push(display);
                }
                let title = if paths.is_empty() {
                    "File edit".into()
                } else {
                    label(&paths.join(", "))
                };
                if complete && self.file_output.remove(&format!("{}/output", row.key)) {
                    (self.emit)(Signal::Activity(Activity {
                        key: format!("{}/output", row.key),
                        status: row.status.clone(),
                        ..Default::default()
                    }))
                }
                ("file", title)
            }
            "item/fileChange/outputDelta" => {
                row.key.push_str("/output");
                self.file_output.insert(row.key.clone());
                ("file", "Patch output".into())
            }
            "webSearch" => {
                let action = &i["action"];
                let query = i["query"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| string(&action["url"]));
                row.text = array(&i["results"])
                    .iter()
                    .filter_map(|s| {
                        let url = s["url"].as_str().or_else(|| s.as_str())?;
                        Some(format!("{} {url}", string(&s["title"])).trim().into())
                    })
                    .collect::<Vec<String>>()
                    .join("\n");
                ("tool", format!("Search · {}", label(query)))
            }
            "item/mcpToolCall/progress" => {
                row.text = format!("{}\n", string(&p["message"]));
                ("tool", String::new())
            }
            "mcpToolCall" | "dynamicToolCall" | "functionCallOutput" => {
                let source = i["server"]
                    .as_str()
                    .or_else(|| i["namespace"].as_str())
                    .unwrap_or_default();
                let tool = i["tool"].as_str().unwrap_or_else(|| string(&i["name"]));
                let output = match kind {
                    "mcpToolCall" => &i["result"]["content"],
                    "dynamicToolCall" => &i["contentItems"],
                    _ => &i["output"],
                };
                row.text = if let Some(error) = i["error"]["message"].as_str() {
                    error.into()
                } else if let Some(s) = output.as_str() {
                    s.into()
                } else {
                    array(output)
                        .iter()
                        .filter_map(|v| v["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                ("tool", label(&format!("{source} {tool}")))
            }
            "item/reasoning/summaryPartAdded" | "item/reasoning/summaryTextDelta" | "reasoning" => {
                // Only the provider's public summary belongs in the conversation.
                if id.is_empty() {
                    return;
                }
                if update && !complete {
                    self.thoughts
                        .insert(row.key.clone(), std::time::Instant::now());
                }
                let since = complete.then(|| self.thoughts.remove(&row.key)).flatten();
                if update {
                    let parts = array(&i["summary"])
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>();
                    row.text = parts.join("\n\n");
                    if complete {
                        if self.summary_parts.remove(&row.key).is_none() && row.text.is_empty() {
                            if let Some(row) =
                                since.and_then(|since| thought(row.key, &row.agent, since))
                            {
                                (self.emit)(Signal::Activity(row));
                            }
                            return;
                        }
                        if let Some(took) = since.map(|at| at.elapsed().as_secs_f64())
                            && took >= 1.
                        {
                            row.status.push_str(&format!(" · {took:.1}s"));
                        }
                    } else if parts.is_empty() {
                        return;
                    } else {
                        self.summary_parts
                            .insert(row.key.clone(), (parts.len() - 1) as u64);
                    }
                } else {
                    // Some clients announce a boundary, others send a new
                    // summaryIndex directly. Insert a single paragraph break.
                    let boundary = method == "item/reasoning/summaryPartAdded";
                    let index = p["summaryIndex"].as_u64();
                    if boundary {
                        row.text.clear();
                    } else if row.text.is_empty() {
                        return;
                    }
                    if let Some(previous) = self.summary_parts.get_mut(&row.key) {
                        let next =
                            index.unwrap_or_else(|| previous.saturating_add(boundary as u64));
                        if next > *previous {
                            row.text.insert_str(0, "\n\n");
                            *previous = next;
                        } else if boundary || next < *previous {
                            return;
                        }
                    } else if boundary {
                        return;
                    } else {
                        self.summary_parts
                            .insert(row.key.clone(), index.unwrap_or_default());
                    }
                }
                ("reasoning", "Reasoning summary".into())
            }
            "item/plan/delta" | "plan" => {
                if update {
                    row.text = string(&i["text"]).into();
                }
                ("plan", "Plan".into())
            }
            "turn/plan/updated" => {
                row.key.push_str("/plan");
                row.append = false;
                let plan = array(&p["plan"]);
                row.text = plan
                    .iter()
                    .map(|s| format!("{} · {}", string(&s["status"]), string(&s["step"])))
                    .collect::<Vec<_>>()
                    .join("\n");
                if plan.iter().all(|s| s["status"] == "completed") {
                    row.status = "done".into();
                }
                ("plan", label(p["explanation"].as_str().unwrap_or("Plan")))
            }
            "contextCompaction" if thread == self.root => {
                if complete {
                    self.usage.compacted(id, self.emit);
                }
                return;
            }
            "contextCompaction" => ("system", "Compacting context".into()),
            "imageView" => (
                "tool",
                format!("View image · {}", label(string(&i["path"]))),
            ),
            "subAgentActivity" => {
                let id = string(&i["agentThreadId"]);
                match string(&i["kind"]) {
                    "started" => self.register(thread, id, string(&i["agentPath"]), ""),
                    "interacted" => self.state(id, "running", ""),
                    "completed" => self.state(id, "done", ""),
                    "interrupted" => self.state(id, "interrupted", ""),
                    _ => {}
                }
                return;
            }
            "collabAgentToolCall" if i["senderThreadId"] == thread => {
                self.collaboration(thread, i, row);
                return;
            }
            _ => return,
        };
        row.kind = category.into();
        row.title = title;
        (self.emit)(Signal::Activity(row));
    }

    fn collaboration(&mut self, thread: &str, item: &Value, mut row: Activity) {
        let operation = string(&item["tool"]);
        let prompt = string(&item["prompt"]);
        let targets = array(&item["receiverThreadIds"]);
        if operation == "spawnAgent" && row.status == "done" {
            for id in targets.iter().filter_map(Value::as_str) {
                self.register(thread, id, "", prompt);
            }
        }
        // The parent may only receive the aggregate report. Include reports
        // from earlier sessions without authorizing those threads to run tools.
        row.text = prompt.into();
        if let Some(states) = item["agentsStates"].as_object() {
            for (id, s) in states {
                let message = string(&s["message"]);
                if self.children.contains_key(id) {
                    self.state(id, status(s, false), message);
                } else if !message.is_empty() {
                    row.text.push_str(&format!("\n{id} · {message}"));
                }
            }
        }
        if operation == "spawnAgent" {
            // A pending spawn lacks a receiver ID. Don't leave a second
            // permanently running row when the child ID arrives.
            if row.status == "running" {
                (self.emit)(Signal::Status(format!(
                    "Spawning subagent · {}",
                    label(prompt)
                )));
                return;
            }
            if row.status == "done" && !targets.is_empty() {
                return;
            }
        }
        let names = targets
            .iter()
            .filter_map(Value::as_str)
            .map(|id| self.children.get(id).map(|a| a.name.as_str()).unwrap_or(id))
            .collect::<Vec<_>>()
            .join(", ");
        if !names.is_empty() {
            row.agent = names;
        }
        row.kind = "subagent".into();
        row.title = match operation {
            "spawnAgent" => "Spawn subagent",
            "wait" => "Wait for subagents",
            "closeAgent" => "Close subagent",
            "listAgents" => "List subagents",
            "resumeAgent" | "followupTask" => "Resume subagent",
            "interruptAgent" => "Interrupt subagent",
            _ => "Message to subagent",
        }
        .into();
        (self.emit)(Signal::Activity(row));
    }
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn status(item: &Value, complete: bool) -> &'static str {
    match string(&item["status"]) {
        "failed" | "errored" | "notFound" | "declined" => "failed",
        "interrupted" => "interrupted",
        _ if item["success"] == false || item["exitCode"].as_i64().is_some_and(|n| n != 0) => {
            "failed"
        }
        "completed" | "shutdown" => "done",
        _ if complete => "done",
        _ => "running",
    }
}
