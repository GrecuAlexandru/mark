use super::*;

#[cfg(test)]
#[path = "claude_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "claude/offline.rs"]
mod offline;

// Passed to the isolated process only. The client owns the context
// threshold, summary and continuation, including on resumed sessions.
pub(super) const SETTINGS: &str =
    r#"{"disableAllHooks":true,"autoMemoryEnabled":false,"autoCompactEnabled":true}"#;

pub(super) fn arguments(cmd: &mut Command, turn: Option<&Turn>) {
    cmd.args([
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--forward-subagent-text",
        "--permission-mode",
        "manual",
        "--permission-prompt-tool",
        "stdio",
        "--tools",
    ]);
    if turn.is_some_and(|t| t.options.read_only) {
        // Inline PNG blocks need no file reader, shell, or delegated agents.
        // The enclosing command also enforces --restricted --strict-mcp-config.
        cmd.args([
            "",
            "--disallowedTools",
            "mcp__*",
            "--no-session-persistence",
        ]);
    } else if turn.is_some_and(|t| matches!(t.options.operation, NativeOperation::Compact)) {
        // The built-in summary updates history, but needs no coding tools.
        cmd.args(["", "--disallowedTools", "mcp__*"]);
    } else {
        let specialist = turn.is_some_and(|t| t.options.delegate.is_some());
        let full = turn.is_some_and(|t| t.options.full_access());
        let mut tools = String::from("Read,Edit,Write,Glob,Grep,Bash");
        if !specialist {
            tools.push_str(",Agent");
        }
        if full {
            tools.push_str(",NotebookEdit,WebFetch,WebSearch");
        }
        cmd.arg(tools);
        if specialist {
            // Only the lead may delegate. A fresh specialist shares files,
            // while its history is managed by Mark for this dispatch only.
            cmd.args([
                "--disallowedTools",
                "mcp__*,Agent,Task",
                "--no-session-persistence",
            ]);
        }
        if full {
            // --restricted refuses bypassPermissions. Pre-authorize ordinary
            // tools and validate any Bash or Agent requests sent over stdio.
            // Claude may launch Agent without a callback. The process-level
            // CLAUDE_CODE_DISABLE_BACKGROUND_TASKS setting keeps it foreground.
            cmd.args([
                "--allowedTools",
                "Read,Edit,Write,Glob,Grep,NotebookEdit,WebFetch,WebSearch",
            ]);
        }
    }
    if let Some(t) = turn {
        cmd.arg("--model")
            .arg(&t.model)
            .arg("--effort")
            .arg(&t.effort);
        if let Some(id) = &t.session {
            cmd.arg("--resume").arg(id);
        }
    }
}

pub(super) fn limit_arguments(cmd: &mut Command) {
    // The global nonessential-traffic switch also disables fetching /usage.
    // Keep diagnostics off while permitting the requested quota read.
    cmd.env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1");
    cmd.args([
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--no-session-persistence",
        "--permission-mode",
        "manual",
        "--tools",
        "",
    ]);
}

// AccountInfo can omit both fields. An organization alone describes many
// people, so it is insufficient to identify a resumable account.
fn identity(account: &Value) -> Option<String> {
    let email = account["email"].as_str()?.trim();
    if email.is_empty() {
        return None;
    }
    // AccountInfo supplies a display label. Preserve the case-insensitive
    // identity used by existing Claude histories independently of opaque IDs.
    let organization = account["organization"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    account_id(Provider::Claude, &[email, &organization])
}

// Unknown slash commands can fall through to inference. SlashCommand.builtin
// identifies a command owned by this CLI instance. Also reject an alias
// collision or a duplicate definition from another source.
// https://code.claude.com/docs/en/agent-sdk/typescript#slashcommand
fn builtin(body: &Value, name: &str) -> bool {
    let mut choices = body["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|command| {
            command["name"] == name
                || command["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.iter().any(|a| a == name))
        });
    choices
        .next()
        .is_some_and(|c| c["name"] == name && c["builtin"] == true)
        && choices.next().is_none()
}

async fn authenticate(pipe: &mut Pipe) -> Result<Value> {
    let id = Uuid::new_v4().to_string();
    pipe.send(json!({"type":"control_request","request_id":id,"request":{"subtype":"initialize"}}))
        .await?;
    loop {
        let v = pipe.next().await?;
        if v["type"] == "control_request" {
            bail!("Claude requested access during initialization");
        }
        if v["type"] != "control_response" || v["response"]["request_id"] != id {
            continue;
        }
        ensure!(
            v["response"]["subtype"] == "success",
            "Claude refused initialization"
        );
        let body = &v["response"]["response"];
        let version = body["claude_code_version"]
            .as_str()
            .context("Missing Claude Code version")?;
        let patch = version
            .strip_prefix("2.1.")
            .and_then(|patch| patch.parse::<u32>().ok())
            .context("Unsupported Claude control protocol. Verify this client version first.")?;
        ensure!(
            matches!(
                body["current_permission_mode"].as_str(),
                Some("default" | "manual")
            ),
            "Claude did not confirm manual permission handling"
        );
        let account = &body["account"];
        let plan = account["subscriptionType"].as_str().unwrap_or_default();
        // Nothing is signed in, as opposed to something Mark must not use.
        ensure!(
            !(plan.is_empty() && account["apiKeySource"].is_null()),
            Problem::SignedOut("Sign in with your Claude plan".into())
        );
        ensure!(
            account["apiProvider"] == "firstParty"
                && account["apiKeySource"].is_null()
                && matches!(
                    plan,
                    "Claude Pro" | "Claude Max" | "Claude Team" | "Claude Enterprise"
                ),
            Problem::SignedOut(
                "Claude Code does not use a Claude subscription. Sign in with your Claude plan"
                    .into()
            )
        );
        pipe.account = identity(account);
        pipe.claude_compact = builtin(body, "compact");
        pipe.claude_literal = patch >= 248;
        return Ok(body.clone());
    }
}

pub(super) async fn initialize(pipe: &mut Pipe) -> Result<Catalog> {
    let body = authenticate(pipe).await?;
    let version = body["claude_code_version"].as_str().unwrap_or_default();
    let plan = body["account"]["subscriptionType"]
        .as_str()
        .unwrap_or_default();
    let mut catalog = Catalog {
        account: pipe.account.clone(),
        source: format!("Claude Code {version} · {plan}"),
        models: Vec::new(),
    };
    for entry in body["models"]
        .as_array()
        .context("Unsupported Claude model catalog")?
    {
        let Some(name) = entry["resolvedModel"].as_str() else {
            continue;
        };
        if !identifier(name) || catalog.models.iter().any(|m| m.id == name) {
            continue;
        }
        let efforts = entry["supportedEffortLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from))
            .collect();
        // The CLI accepts user image blocks. A successful transport is not a visual pass.
        catalog.models.push(Model {
            id: name.into(),
            name: String::new(),
            note: label(entry["description"].as_str().unwrap_or_default()),
            efforts,
            images: true,
        });
    }
    ensure!(
        !catalog.models.is_empty(),
        "Claude did not report model IDs"
    );
    Ok(catalog)
}

pub(super) async fn limits(pipe: &mut Pipe) -> Result<Vec<Limit>> {
    let body = authenticate(pipe).await?;
    ensure!(
        builtin(&body, "usage"),
        "Claude Code did not confirm its built-in /usage command"
    );
    pipe.send(
        json!({"type":"user","message":{"role":"user","content":"/usage"},
        "parent_tool_use_id":null}),
    )
    .await?;
    loop {
        let v = pipe.next().await?;
        match v["type"].as_str() {
            Some("assistant")
                if v["isReplay"] != true
                    && v["parent_tool_use_id"].is_null()
                    && v["agent_id"].is_null() =>
            {
                return usage::claude_report(&v["usage_report"])
                    .context("Claude Code did not provide structured subscription windows");
            }
            Some("system" | "rate_limit_event") => {}
            _ => bail!("Claude Code subscription report unavailable"),
        }
    }
}

struct Permission {
    id: String,
    delegation: Option<String>,
    actor: String,
    input: Value,
    tool_id: Value,
}

impl Permission {
    async fn answer(self, pipe: &mut Pipe, allow: bool) -> Result<()> {
        let result = if allow {
            json!({"behavior":"allow","updatedInput":self.input,"toolUseID":self.tool_id})
        } else {
            json!({"behavior":"deny","message":"Declined in Mark","toolUseID":self.tool_id})
        };
        pipe.send(
            json!({"type":"control_response","response":{"request_id":self.id,
            "subtype":"success","response":result}}),
        )
        .await
    }
}

async fn approval(
    pipe: &mut Pipe,
    v: &Value,
    pending: &mut Approvals<Permission>,
    transcript: &Transcript,
    options: &TurnOptions,
    emit: Sink<'_>,
) -> Result<()> {
    let id = field(v, "request_id")
        .filter(|id| id.len() <= 256)
        .context("Missing or invalid Claude approval ID")?;
    if (options.read_only || options.full_access()) && !pending.seen.insert(id.into()) {
        return Ok(());
    }
    let request = &v["request"];
    if request["subtype"] != "can_use_tool" {
        emit(Signal::Denied);
        return pipe
            .send(json!({"type":"control_response","response":{
            "subtype":"error","request_id":id,"error":"Unsupported request in Mark"}}))
            .await;
    }
    let mut permission = Permission {
        id: id.into(),
        delegation: None,
        actor: String::new(),
        input: request["input"].clone(),
        tool_id: request["tool_use_id"].clone(),
    };
    if options.read_only {
        emit(Signal::Denied);
        emit(Signal::Status(
            "Declined tool access during read-only visual review".into(),
        ));
        return permission.answer(pipe, false).await;
    }
    let Some((agent, delegation)) = transcript.permission_owner(v) else {
        emit(Signal::Denied);
        emit(Signal::Status(
            "Declined a stale or ambiguous Claude tool request".into(),
        ));
        return permission.answer(pipe, false).await;
    };
    permission.actor.clone_from(&agent.id);
    permission.delegation = delegation;
    let name = request["tool_name"].as_str().unwrap_or_default();
    let input = &permission.input;
    let description = match name {
        "Bash"
            if input["dangerouslyDisableSandbox"].is_null()
                || input["dangerouslyDisableSandbox"] == false =>
        {
            input["command"].as_str()
        }
        "Edit" | "Read" | "Write" => input["file_path"].as_str(),
        "Glob" | "Grep" => input["pattern"].as_str(),
        "NotebookEdit" if options.full_access() => input["notebook_path"].as_str(),
        "WebFetch" if options.full_access() => input["url"].as_str(),
        "WebSearch" if options.full_access() => input["query"].as_str(),
        // A foreground Agent inherits the same restricted client and local checkout.
        // Never grant a request to change its execution or permission boundary.
        "Agent" | "Task"
            if options.delegate.is_none()
                && input["isolation"].is_null()
                && input["team_name"].is_null()
                && (input["mode"].is_null() || input["mode"] == "default")
                && (input["run_in_background"].is_null()
                    || input["run_in_background"] == false)
                && input["prompt"]
                    .as_str()
                    .is_some_and(|p| !p.trim().is_empty()) =>
        {
            input["description"].as_str()
        }
        _ => None,
    };
    let Some(detail) = description.filter(|d| {
        !d.trim().is_empty()
            && (options.full_access() || d.len() <= 1500)
            && field(request, "tool_use_id").is_some()
    }) else {
        emit(Signal::Denied);
        emit(Signal::Status(
            "Declined an unsupported Claude tool request".into(),
        ));
        return permission.answer(pipe, false).await;
    };
    if options.full_access() {
        // Reply for this exact request, without modifying persistent policy.
        return permission.answer(pipe, true).await;
    }
    let mut description = match name {
        "Bash" => format!("Run once with network access in this local project?\n{detail}"),
        "Agent" | "Task" => format!(
            "Allow one foreground {} subagent in this local project?\n{detail}",
            label(input["subagent_type"].as_str().unwrap_or("general-purpose"))
        ),
        _ => format!("Allow {name} once in this local project?\n{detail}"),
    };
    if agent.name == agent.id && !agent.id.is_empty() {
        description = format!("Subagent {}\n{description}", agent.id);
    } else if !agent.id.is_empty() {
        description = format!("Subagent {} · {}\n{description}", agent.name, agent.id);
    }
    pending.ask_for(
        agent.id.clone(),
        id.to_owned(),
        description,
        permission,
        emit,
    )
}

pub(super) fn display_text(s: &str) -> String {
    const LIMIT: usize = 64 * 1024;
    if s.len() > LIMIT {
        // Keep the command's last diagnostic as well as its opening context.
        format!(
            "{}\n… [output truncated] …\n{}",
            &s[..s.floor_char_boundary(LIMIT / 2 - 32)],
            &s[s.ceil_char_boundary(s.len() - LIMIT / 2 + 32)..]
        )
    } else {
        s.to_owned()
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty())
}

// Only human-readable content belongs in a transcript. Never serialize a whole
// protocol envelope, image payload, model thinking block, or provider signature.
fn content(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return display_text(s);
    }
    let mut text = String::new();
    for block in v.as_array().into_iter().flatten() {
        if block["type"] == "text"
            && let Some(s) = field(block, "text")
        {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(s);
            if text.len() >= 64 * 1024 {
                break;
            }
        }
    }
    display_text(&text)
}

fn file_output(data: &Value, fallback: &Value) -> String {
    if data["type"] == "text"
        && let Some(s) = field(&data["file"], "content")
    {
        return display_text(s);
    }
    if let Some(patch) = field(&data["gitDiff"], "patch") {
        return display_text(patch);
    }
    let mut patch = String::new();
    for part in data["structuredPatch"].as_array().into_iter().flatten() {
        for line in part["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            patch.push_str(line);
            patch.push('\n');
            if patch.len() >= 64 * 1024 {
                return display_text(&patch);
            }
        }
    }
    if patch.is_empty() {
        content(fallback)
    } else {
        patch
    }
}

#[derive(Clone, Default)]
struct Actor {
    id: String,
    name: String,
    parent: String,
}

impl Actor {
    fn attach(&self, mut row: Activity) -> Activity {
        row.actor.clone_from(&self.id);
        row.agent.clone_from(&self.name);
        row.parent.clone_from(&self.parent);
        row
    }
}

fn tool(id: &str, name: &str, input: &Value, owner: &Actor) -> Activity {
    let mut agent = owner.clone();
    let text = String::new();
    let (kind, title) = match name {
        "Bash" => {
            let command = field(input, "command").unwrap_or(name);
            ("command", command.to_owned())
        }
        "Read" | "Edit" | "Write" | "NotebookEdit" => (
            "file",
            label(&format!(
                "{name} {}",
                field(input, "file_path")
                    .or_else(|| field(input, "notebook_path"))
                    .unwrap_or_default()
            )),
        ),
        "Glob" | "Grep" => (
            "tool",
            label(&format!(
                "{name} {}",
                field(input, "pattern").unwrap_or_default()
            )),
        ),
        "Agent" | "Task" => {
            let role = field(input, "subagent_type").unwrap_or("general-purpose");
            let alias = field(input, "name").unwrap_or(role);
            let short = &id[id.ceil_char_boundary(id.len().saturating_sub(6))..];
            agent = Actor {
                id: String::new(),
                name: format!("{} · {short}", label(alias)),
                parent: owner.id.clone(),
            };
            let description = field(input, "description").unwrap_or("Subagent");
            ("subagent", label(&format!("{role} · {description}")))
        }
        _ => ("tool", label(name)),
    };
    agent.attach(Activity {
        key: format!("tool:{id}"),
        kind: kind.into(),
        title,
        text,
        status: "running".into(),
        ..Default::default()
    })
}

#[derive(Default)]
struct Transcript {
    thoughts: HashMap<String, std::time::Instant>,
    tools: HashMap<String, Activity>,
    tasks: HashMap<String, String>,
    // Tool, task and agent IDs can differ. The first dispatched child
    // event pins the participant identity for the life of this tool call.
    actors: HashMap<String, String>,
    // Keep an old launch distinct from the current run of the same child.
    // The SDK can still use the original launch as parent_tool_use_id.
    superseded: HashMap<String, String>,
    // Bind each observed tool call to the launch that actually issued it.
    callers: HashMap<String, String>,
    // A result can precede its start frame. It still closes the tool ID.
    orphaned_results: HashSet<String>,
    streams: HashMap<String, (Activity, usize)>,
    next_text: usize,
    main_text: bool,
}

impl Transcript {
    fn delegation<'a>(&'a self, id: &'a str) -> Option<&'a str> {
        self.tasks.get(id).map(String::as_str).or_else(|| {
            (self.actors.contains_key(id)
                || self.tools.get(id).is_some_and(|r| r.kind == "subagent"))
            .then_some(id)
        })
    }

    fn live(&self, tool: &str) -> bool {
        !self.superseded.contains_key(tool)
            && !self.orphaned_results.contains(tool)
            && self.tools.get(tool).is_none_or(|r| r.status == "running")
    }

    fn expired(&self, p: &Permission) -> bool {
        p.tool_id.as_str().is_some_and(|id| !self.live(id))
            || p.delegation.as_deref().is_some_and(|id| !self.live(id))
            || self.delegation(&p.actor).is_some_and(|id| !self.live(id))
    }

    // A control request is evidence about its caller, never a lifecycle
    // update. Do not let a conflicting request rebind a task or tool alias.
    fn permission_owner(&self, v: &Value) -> Option<(Actor, Option<String>)> {
        let request = &v["request"];
        let claim = |key: &str| {
            let mut value = None;
            for frame in [request, v] {
                if frame[key].is_null() {
                    continue;
                }
                let id = field(frame, key)?;
                if value.is_some_and(|known| known != id) {
                    return None;
                }
                value = Some(id);
            }
            Some(value)
        };
        let agent = claim("agent_id")?;
        let task = claim("task_id")?;
        let run = claim("run_id")?;
        let parent = claim("parent_tool_use_id")?;
        let id = field(request, "tool_use_id")?;
        if claim("tool_use_id")? != Some(id) || !self.live(id) {
            return None;
        }
        // A delegation belongs to its caller, not the child it will start.
        let caller = self
            .tools
            .get(id)
            .map(|row| {
                if row.kind == "subagent" {
                    row.parent.as_str()
                } else {
                    row.actor.as_str()
                }
            })
            .filter(|s| !s.is_empty());
        let mut launch = self.callers.get(id).map(String::as_str);
        for alias in [agent, task, run, caller].into_iter().flatten() {
            if let Some(tool) = self.delegation(alias) {
                if launch.is_some_and(|known| known != tool) {
                    return None;
                }
                launch = Some(tool);
            }
        }
        if let Some(parent) = parent {
            if let Some(current) = launch {
                // A resumed child may still point at its original parent.
                // Only accept that link if both launches are the same task.
                if current != parent
                    && self
                        .superseded
                        .get(parent)
                        .and_then(|task| self.tasks.get(task))
                        .is_none_or(|latest| latest != current)
                {
                    return None;
                }
            } else {
                launch = Some(parent);
            }
        }
        if launch.is_some_and(|tool| !self.live(tool)) {
            return None;
        }
        // can_use_tool may precede the first task or assistant frame.
        let actor = launch
            .and_then(|tool| self.actors.get(tool).map(String::as_str))
            .or(agent)
            .or(task)
            .or(caller)
            .or(launch)
            .or(run)
            .unwrap_or_default();
        let row = launch.and_then(|tool| self.tools.get(tool));
        Some((
            Actor {
                id: actor.into(),
                name: row.map(|r| r.agent.clone()).unwrap_or_else(|| label(actor)),
                parent: row.map(|r| r.parent.clone()).unwrap_or_default(),
            },
            launch.map(str::to_owned),
        ))
    }

    fn agent(&mut self, v: &Value) -> Actor {
        let parent = field(v, "parent_tool_use_id");
        let child = field(v, "agent_id");
        // A resumed child keeps its original parent_tool_use_id, even when
        // the latest task has a new tool call. Prefer the SDK's stable ID.
        let tool = child
            .and_then(|id| self.tasks.get(id).map(String::as_str))
            .or(parent)
            .map(str::to_owned);
        let Some(tool) = tool else {
            let id = child.unwrap_or_default();
            return Actor {
                id: id.into(),
                name: label(id),
                parent: String::new(),
            };
        };
        if let Some(child) = child {
            self.tasks
                .entry(child.into())
                .or_insert_with(|| tool.clone());
        }
        let id = self
            .actors
            .entry(tool.clone())
            .or_insert_with(|| child.unwrap_or(&tool).to_owned());
        let row = self.tools.get(&tool).filter(|item| item.kind == "subagent");
        Actor {
            id: id.clone(),
            name: row.map(|r| r.agent.clone()).unwrap_or_else(|| label(id)),
            parent: row.map(|r| r.parent.clone()).unwrap_or_default(),
        }
    }

    // The complete assistant frame acknowledges a *block*, not the whole turn.
    // A child's frame can arrive between any two main-session deltas.
    fn text(&mut self, agent: &Actor, s: &str, delta: bool, emit: Sink<'_>) {
        if s.is_empty() {
            return;
        }
        let (mut row, streamed) = self.streams.remove(&agent.id).unwrap_or_else(|| {
            self.next_text += 1;
            (
                agent.attach(Activity {
                    key: format!("text:{}", self.next_text),
                    kind: "assistant".into(),
                    title: "Claude".into(),
                    status: "running".into(),
                    ..Activity::default()
                }),
                0,
            )
        });
        if agent.id.is_empty() {
            self.main_text = true;
            let fresh = if delta {
                s
            } else {
                s.get(streamed..).unwrap_or_default()
            };
            if !fresh.is_empty() {
                emit(Signal::Text(fresh.into()));
            }
        }
        if delta {
            emit(Signal::Activity(Activity {
                text: s.into(),
                append: true,
                ..row.clone()
            }));
            self.streams
                .insert(agent.id.clone(), (row, streamed.saturating_add(s.len())));
        } else {
            row.status = "done".into();
            row.text = s.into();
            emit(Signal::Activity(row));
        }
    }

    fn finish_text(&mut self, agent: &str, emit: Sink<'_>) {
        if let Some((mut item, _)) = self.streams.remove(agent) {
            item.status = "done".into();
            item.text.clear();
            emit(Signal::Activity(item));
        }
    }

    /// The content of these blocks is private. How long one took is not.
    fn thinking(&mut self, agent: &Actor, event: &Value, emit: Sink<'_>) {
        match event["type"].as_str() {
            Some("content_block_start") if event["content_block"]["type"] == "thinking" => {
                self.thoughts
                    .insert(agent.id.clone(), std::time::Instant::now());
            }
            Some("content_block_stop") => {
                if let Some(since) = self.thoughts.remove(&agent.id) {
                    self.next_text += 1;
                    let key = format!("thought:{}", self.next_text);
                    if let Some(row) = thought(key, &agent.name, since) {
                        emit(Signal::Activity(agent.attach(row)));
                    }
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, v: &Value, agent: &Actor, emit: Sink<'_>) {
        for part in v["message"]["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("text") => {
                    if let Some(s) = field(part, "text") {
                        self.text(agent, s, false, emit);
                    }
                }
                Some("tool_use") => {
                    let Some(name) = field(part, "name") else {
                        continue;
                    };
                    emit(Signal::Status(format!("Claude · {}", label(name))));
                    if let Some(id) = field(part, "id")
                        && !self.tools.contains_key(id)
                    {
                        if let Some(owner) = self.delegation(&agent.id).map(str::to_owned) {
                            self.callers.insert(id.into(), owner);
                        }
                        let row = tool(id, name, &part["input"], agent);
                        // The request can be refused before an agent exists.
                        // Publish the delegation once the SDK identifies it.
                        if row.kind != "subagent" {
                            emit(Signal::Activity(row.clone()));
                        }
                        self.tools.insert(id.into(), row);
                    }
                }
                _ => {}
            }
        }
    }

    fn results(&mut self, v: &Value, emit: Sink<'_>) {
        let Some(blocks) = v["message"]["content"].as_array() else {
            return;
        };
        let results = blocks.iter().filter(|b| b["type"] == "tool_result");
        // The extra, structured result is message-scoped. Mixed batches must
        // use their individual tool_result blocks to avoid cross-wiring output.
        let data = if results.clone().count() == 1 {
            &v["tool_use_result"]
        } else {
            &Value::Null
        };
        let agent = self.agent(v);
        for part in results {
            let Some(id) = field(part, "tool_use_id") else {
                continue;
            };
            let failed = part["is_error"] == true || data["interrupted"] == true;
            let background = match data["status"].as_str() {
                Some("async_launched") => field(data, "agentId"),
                Some("remote_launched") => field(data, "taskId"),
                _ => field(data, "backgroundTaskId"),
            };
            let Some(item) = self.tools.get_mut(id) else {
                if failed || background.is_none() {
                    self.orphaned_results.insert(id.into());
                    if let Some(alias) = field(data, "agentId") {
                        self.tasks.entry(alias.into()).or_insert_with(|| id.into());
                    }
                }
                continue;
            };
            if item.kind != "subagent" && !agent.id.is_empty() && item.actor != agent.id {
                continue;
            }
            if item.status == "failed" || (item.status == "done" && background.is_some()) {
                continue;
            }
            item.status = if failed {
                "failed"
            } else if let Some(task) = background {
                self.tasks.insert(task.into(), id.into());
                "running"
            } else {
                "done"
            }
            .into();
            if item.kind == "subagent" {
                let agent_id = field(data, "agentId");
                if let Some(alias) = agent_id {
                    self.tasks
                        .entry(alias.into())
                        .or_insert_with(|| id.to_owned());
                }
                item.actor.clone_from(
                    self.actors
                        .entry(id.into())
                        .or_insert_with(|| agent_id.unwrap_or(id).to_owned()),
                );
            }
            let mut row = item.clone();
            let output = match item.kind.as_str() {
                "command" if data["isImage"] == true => "Image output".into(),
                "command" if field(data, "stdout").is_some() || field(data, "stderr").is_some() => {
                    [field(data, "stdout"), field(data, "stderr")]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                "subagent" if data["status"] == "completed" => content(&data["content"]),
                "file" => file_output(data, &part["content"]),
                _ => content(&part["content"]),
            };
            if !row.text.is_empty() && !output.is_empty() {
                row.text.push_str("\n\n");
            }
            row.text.push_str(&display_text(&output));
            emit(Signal::Activity(row));
        }
    }

    fn task(&mut self, v: &Value, emit: Sink<'_>) {
        let Some(task) = field(v, "task_id") else {
            return;
        };
        if v["ambient"] == true {
            return;
        }
        // A resumed child keeps its task ID but gets a fresh run ID. Keep the
        // older run's mapping so a late notification cannot finish its successor.
        let run = field(v, "run_id").unwrap_or(task);
        let id = field(v, "tool_use_id")
            .or_else(|| self.tasks.get(run).map(String::as_str))
            .unwrap_or(run)
            .to_owned();
        let patch = &v["patch"];
        let status = field(v, "status").or_else(|| field(patch, "status"));
        if v["subtype"] == "task_started" {
            if field(v, "run_id").is_some() && self.tasks.contains_key(run) {
                return;
            }
            if let Some(old) = self.tasks.insert(task.into(), id.clone())
                && old != id
            {
                self.superseded.insert(old, task.into());
            }
            self.tasks.insert(run.into(), id.clone());
        }
        if matches!(status, Some("failed" | "killed" | "stopped" | "completed")) {
            // A late result for an old run must never replace a newer launch.
            self.tasks.entry(task.into()).or_insert_with(|| id.clone());
            self.tasks.entry(run.into()).or_insert_with(|| id.clone());
            if !self.tools.contains_key(&id) {
                self.orphaned_results.insert(id.clone());
            }
        }
        if !self.tools.contains_key(&id) {
            let name = match v["task_type"].as_str() {
                Some("local_agent" | "remote_agent") => "Agent",
                Some("local_bash") => "Bash",
                _ if field(v, "subagent_type").is_some() => "Agent",
                _ => return,
            };
            let mut row = tool(&id, name, v, &self.agent(v));
            if name == "Bash" {
                row.title = label(field(v, "description").unwrap_or(name));
            }
            self.tools.insert(id.clone(), row);
        }
        let parent = field(v, "parent_task_id").filter(|p| *p != task).map(|p| {
            self.tasks
                .get(p)
                .and_then(|t| self.actors.get(t))
                .cloned()
                .unwrap_or_else(|| p.to_owned())
        });
        let item = self.tools.get_mut(&id).unwrap();
        if item.kind == "subagent" {
            item.actor.clone_from(
                self.actors
                    .entry(id.clone())
                    .or_insert_with(|| task.to_owned()),
            );
            if let Some(parent) = parent {
                item.parent = parent;
            }
        } else if let Some(parent) = parent
            && item.actor.is_empty()
        {
            item.agent = label(&parent);
            item.actor = parent;
        }
        match status {
            Some("failed" | "killed" | "stopped") => item.status = "failed".into(),
            Some("completed") if item.status != "failed" => item.status = "done".into(),
            _ if item.status != "running" => return,
            _ => {}
        }
        let mut row = item.clone();
        if let Some(summary) = field(v, "summary").or_else(|| field(patch, "error")) {
            row.text = display_text(summary);
        } else if let Some(n) = v["usage"]["tool_uses"].as_u64() {
            row.text = format!("{n} tool calls");
            if let Some(last) = field(v, "last_tool_name") {
                row.text.push_str(&format!(" · {}", label(last)));
            }
        }
        emit(Signal::Activity(row));
    }
}

/// Only constructed as a returned error for a terminal provider rejection.
/// Never forward the service's free text: it can echo prompt or file data.
#[derive(Debug, Default)]
pub(super) struct ApiFailure {
    status: Option<u64>,
    hint: Option<&'static str>,
}

fn api_status(v: &Value) -> Option<u64> {
    v["api_error_status"]
        .as_u64()
        .filter(|code| (400..=599).contains(code))
}

impl ApiFailure {
    fn observe(&mut self, v: &Value) {
        self.status = api_status(v).or(self.status);
        for text in v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .chain(v["result"].as_str())
        {
            let text = text[..text.floor_char_boundary(4096.min(text.len()))].to_ascii_lowercase();
            if text.contains("image")
                && (text.contains("dimension")
                    || text.contains("pixel")
                    || text.contains("too large"))
            {
                self.hint = Some("Reduce the image dimensions or send fewer images.");
            } else if text.contains("prompt is too long")
                || text.contains("context length")
                || text.contains("too many tokens")
            {
                self.hint = Some(
                    "The input exceeds the context window. Shorten the assignment or its attachments.",
                );
            }
        }
    }
}

impl std::fmt::Display for ApiFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude API error")?;
        if let Some(code) = self.status {
            write!(f, " (HTTP {code})")?;
        }
        let guidance = match self.status {
            Some(403) => "Claude denied access. Check this account and model before continuing.",
            Some(413) => "The request was too large. Reduce the prompt or attachments.",
            Some(429) => {
                "Claude rate limit reached. Check the reset time under Accounts before continuing."
            }
            Some(500..=599) => {
                "Claude is temporarily unavailable. Inspect local edits before continuing."
            }
            Some(400 | 422) => self
                .hint
                .unwrap_or("Claude rejected the request. Check the prompt and attachments."),
            _ => self.hint.unwrap_or(
                "Claude did not complete the request. Check the connection and local edits.",
            ),
        };
        write!(f, ". {guidance}")
    }
}

impl std::error::Error for ApiFailure {}

pub(super) async fn run(
    pipe: &mut Pipe,
    t: &Turn,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    ensure!(
        matches!(
            t.options.operation,
            NativeOperation::Message | NativeOperation::Compact
        ),
        "Claude Code does not support this operation. Nothing was sent."
    );
    let compact = matches!(t.options.operation, NativeOperation::Compact);
    let input = if compact {
        ensure!(
            pipe.claude_compact,
            "Claude Code did not confirm its built-in /compact command. Nothing was sent."
        );
        ensure!(
            t.session.is_some()
                && images.is_empty()
                && t.options.skill.is_none()
                && t.options.mcp.is_none(),
            "Choose a saved Claude session without attachments to compact"
        );
        json!({"type":"user","message":{"role":"user","content":"/compact"},"parent_tool_use_id":null})
    } else {
        // Earlier clients can interpret pasted text as an implicit command
        // or @file attachment. Plain messages remain available on them.
        // https://code.claude.com/docs/en/agent-sdk/typescript#sdkusermessage
        ensure!(
            pipe.claude_literal
                || (!t.prompt.trim_start().starts_with('/') && !t.prompt.contains('@')),
            "Update Claude Code to 2.1.248 or later for literal slash and @ messages. Nothing was sent."
        );
        let mut blocks = vec![json!({"type":"text","text":t.prompt})];
        blocks.extend(images.iter().map(|png| {
            json!({"type":"image","source":{
                "type":"base64","media_type":"image/png","data":png
            }})
        }));
        let mut input = json!({"type":"user","message":{"role":"user","content":blocks}, "parent_tool_use_id":null});
        if pipe.claude_literal {
            input["client_composed"] = json!(true);
        }
        input
    };
    tokio::select! {
        biased;
        _ = cancel_before_start(controls, emit) => bail!("Stopped before sending"),
        result = before_send(t, emit) => result?,
    }
    pipe.send(input).await?;
    let mut session: Option<String> = None;
    let mut pending = Approvals::<Permission>::new();
    let mut transcript = Transcript::default();
    let mut usage = usage::Claude::default();
    let mut compacted = false;
    let mut seen = HashSet::new();
    let mut synthetic: Option<ApiFailure> = None;
    let start_limit = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let v = tokio::select! {
            _ = tokio::time::sleep_until(start_limit), if session.is_none() => bail!("Claude did not confirm session start. Check its state before retrying"),
            control=controls.recv() => {
                match control {
                    Some(Control::Decide(key, allow)) => {
                        if let Some(request)=pending.resolve(&key,emit) {request.answer(pipe,allow).await?}
                        else {emit(Signal::Status("Approval expired".into()));}
                    }
                    Some(Control::Steer(_) | Control::SteerGoal { .. }) => emit(Signal::Status("Claude has no verified live steering. Send a follow-up when it finishes.".into())),
                    Some(Control::Child { .. }) => emit(Signal::Status("Claude Code does not expose direct control of this subagent.".into())),
                    Some(Control::Stop) | None => {
                        pipe.send(json!({"type":"control_request","request_id":Uuid::new_v4().to_string(),
                             "request":{"subtype":"interrupt"}})).await?;
                        bail!("Claude stopped. Check the local files before resuming");
                    }
                }
                continue;
            }
            msg=pipe.read_event(!pending.pending.is_empty())=> msg?,
        };
        if v["isReplay"] == true {
            continue;
        }
        let root = v["parent_tool_use_id"].is_null() && v["agent_id"].is_null();
        let init = root && v["type"] == "system" && v["subtype"] == "init";
        if let Some(id) = session.as_deref() {
            ensure!(
                v["session_id"].is_null() || v["session_id"] == id,
                "Claude reported an unexpected session"
            );
        } else if !init {
            // Only a validated root init can bind the resume ID. Ignore old
            // activity before that boundary, even its deduplication IDs.
            // Terminal failures still need their specific diagnostics.
            match v["type"].as_str() {
                Some("control_request") => {
                    bail!("Claude requested a tool before confirming the session and model.")
                }
                Some("result") if root => {}
                Some("system") if root && v["subtype"] == "session_writes_lost" => {}
                _ => continue,
            }
        }
        // Deltas may legitimately contain the same text twice. Only dedupe
        // notifications identified as the very same SDK event.
        if let Some(uuid) = field(&v, "uuid").filter(|s| s.len() <= 128)
            && !seen.insert(uuid.to_owned())
        {
            continue;
        }
        // Claude Code emits local API diagnostics as assistant messages with
        // a sentinel model. They are never model output, even without HTTP
        // status. Only a matching failed terminal result confirms delivery.
        if v["type"] == "assistant" && v["message"]["model"] == "<synthetic>" {
            if root {
                synthetic.get_or_insert_default().observe(&v);
            }
            continue;
        }
        if synthetic.is_some() && !(root && v["type"] == "result") {
            ensure!(
                !matches!(
                    v["type"].as_str(),
                    Some("assistant" | "control_request" | "stream_event")
                ) && !init,
                "Claude continued after reporting an API error. Check the session before retrying."
            );
            continue;
        }
        if session.is_some() && root && !init {
            ensure!(
                v["type"] != "assistant"
                    || v["message"]["model"].is_null()
                    || v["message"]["model"] == t.model,
                "Claude returned a different model"
            );
            usage.observe(&v, &t.model, emit);
        }
        match v["type"].as_str() {
            Some("system") if init => {
                let id = field(&v, "session_id")
                    .filter(|id| {
                        identifier(id) && t.session.as_deref().is_none_or(|old| old == *id)
                    })
                    .context("Claude reported a missing or unexpected session")?;
                ensure!(v["model"] == t.model, "Claude changed the requested model");
                if t.options.delegate.is_some() {
                    let tools = v["tools"]
                        .as_array()
                        .context("Missing Claude specialist tools")?;
                    ensure!(
                        v["cwd"]
                            .as_str()
                            .is_some_and(|path| Path::new(path) == t.cwd)
                            && v["mcp_servers"].as_array().is_some_and(Vec::is_empty)
                            && ["Read", "Write", "Edit", "Bash"]
                                .into_iter()
                                .all(|tool| tools.iter().any(|name| name == tool))
                            && tools.iter().all(|name| name.as_str().is_some_and(|name| {
                                !matches!(name, "Agent" | "Task") && !name.starts_with("mcp__")
                            })),
                        "Claude did not confirm the project and coding tools for the Opus specialist."
                    );
                } else {
                    ensure!(
                        v.get("cwd").is_none_or(|cwd| cwd
                            .as_str()
                            .is_some_and(|path| Path::new(path) == t.cwd)),
                        "Claude changed working directory"
                    );
                }
                ensure!(
                    v.get("permissionMode")
                        .is_none_or(|mode| matches!(mode.as_str(), Some("default" | "manual"))),
                    "Claude changed its permission mode"
                );
                ensure!(
                    !t.options.read_only || v["tools"].as_array().is_some_and(Vec::is_empty),
                    "Claude did not confirm disabled tools for visual review. Update the client."
                );
                if session.is_some() {
                    continue;
                }
                session = Some(id.to_owned());
                emit(Signal::Session(id.to_owned()));
                emit(Signal::Status(format!(
                    "Claude · {} · {} requested",
                    t.model, t.effort
                )));
                if !compact
                    && !t.options.read_only
                    && t.options.delegate.is_none()
                    && v["tools"].as_array().is_some_and(|tools| {
                        !tools.iter().any(|name| name == "Task" || name == "Agent")
                    })
                {
                    emit(Signal::Status(
                        "Claude did not offer subagents for this session".into(),
                    ));
                }
            }
            Some("system")
                if matches!(
                    v["subtype"].as_str(),
                    Some("task_started" | "task_progress" | "task_updated" | "task_notification")
                ) =>
            {
                transcript.task(&v, emit);
                pending.cancel(|p| transcript.expired(p), emit);
            }
            Some("system") if root && v["subtype"] == "compact_boundary" => {
                compacted |= field(&v, "uuid").is_some();
            }
            Some("system") if v["subtype"] == "session_writes_lost" => bail!(
                "Claude Code could not save session changes. Free disk space and inspect local edits before starting a new session."
            ),
            Some("system") if v["subtype"] == "status" => {
                ensure!(
                    v["permissionMode"]
                        .as_str()
                        .is_none_or(|mode| matches!(mode, "default" | "manual")),
                    "Claude changed its permission mode"
                );
            }
            Some("control_request") => {
                ensure!(
                    !compact,
                    "Claude requested a tool during compaction. Check the session before continuing."
                );
                approval(pipe, &v, &mut pending, &transcript, &t.options, emit).await?;
            }
            Some("control_cancel_request") => pending.cancel(|p| v["request_id"] == p.id, emit),
            Some("stream_event") => {
                let event = &v["event"];
                let agent = transcript.agent(&v);
                if event["type"] == "message_start" || event["type"] == "content_block_start" {
                    transcript.finish_text(&agent.id, emit);
                }
                transcript.thinking(&agent, event, emit);
                if event["type"] == "content_block_delta"
                    && event["delta"]["type"] == "text_delta"
                    && let Some(s) = event["delta"]["text"].as_str()
                {
                    transcript.text(&agent, s, true, emit);
                }
            }
            Some("assistant") => {
                let agent = transcript.agent(&v);
                if agent.id.is_empty()
                    && let Some(limits) = usage::claude_report(&v["usage_report"])
                {
                    emit(Signal::Limits(limits));
                }
                ensure!(
                    !agent.id.is_empty()
                        || v["message"]["model"]
                            .as_str()
                            .is_none_or(|name| name == t.model),
                    "Claude returned a different model"
                );
                transcript.assistant(&v, &agent, emit);
            }
            Some("user") => {
                transcript.results(&v, emit);
                pending.cancel(|p| transcript.expired(p), emit);
            }
            Some("tool_progress") => {
                if let Some(item) = field(&v, "tool_use_id").and_then(|id| transcript.tools.get(id))
                    && item.status == "running"
                    && (item.kind != "subagent" || !item.actor.is_empty())
                    && let Some(seconds) = v["elapsed_time_seconds"].as_f64()
                {
                    emit(Signal::Activity(Activity {
                        status: format!("running · {seconds:.0}s"),
                        text: String::new(),
                        ..item.clone()
                    }));
                }
            }
            Some("rate_limit_event") if root => {
                if let Some(window) = usage::claude_limit(&v["rate_limit_info"]) {
                    emit(Signal::Limits(vec![window]));
                }
                if let Some(status) = v["rate_limit_info"]["status"].as_str() {
                    emit(Signal::Status(format!(
                        "Claude allowance · {}",
                        label(status)
                    )));
                }
            }
            Some("result") if root => {
                if synthetic.is_some() || api_status(&v).is_some() {
                    ensure!(
                        v["is_error"] == true,
                        "Claude reported an API error without confirming a failed result. Check local changes before continuing."
                    );
                    let mut failure = synthetic.take().unwrap_or_default();
                    failure.observe(&v);
                    if failure.status == Some(401) {
                        bail!(Problem::SignedOut(
                            "Claude sign-in expired. Reconnect your Claude account.".into()
                        ))
                    }
                    bail!(failure);
                }
                if v["subtype"] != "success" || v["is_error"] != false {
                    bail!(
                        "{}",
                        match v["subtype"].as_str() {
                            Some("error_max_turns") =>
                                "Claude reached the turn limit. Check unfinished work.",
                            Some("error_max_budget_usd") => "Claude reached its configured budget.",
                            Some("error_max_structured_output_retries") =>
                                "Claude did not produce the requested format.",
                            _ =>
                                "Claude did not finish. Check the connection and local changes before continuing.",
                        }
                    );
                }
                ensure!(
                    session.is_some(),
                    "Claude did not verify the session and model"
                );
                ensure!(
                    !compact || (compacted && v["local_command"] == "compact"),
                    "Claude did not confirm compaction. Inspect the session before retrying."
                );
                ensure!(
                    pending.pending.is_empty()
                        && v["permission_denials"].as_array().is_none_or(Vec::is_empty),
                    "Claude ended with unresolved or denied tool requests. Inspect the local files"
                );
                if !compact
                    && v["local_command"].is_null()
                    && let Some(s) = v["result"].as_str().filter(|s| !s.trim().is_empty())
                {
                    if !transcript.main_text {
                        transcript.text(&Actor::default(), s, false, emit);
                    }
                    emit(Signal::Answer(s.into()));
                }
                for agent in transcript.streams.keys().cloned().collect::<Vec<_>>() {
                    transcript.finish_text(&agent, emit);
                }
                return Ok(());
            }
            _ => {}
        }
    }
}
