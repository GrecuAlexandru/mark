use super::*;

#[cfg(test)]
#[path = "claude_tests.rs"]
mod tests;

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
        "Read,Edit,Write,Glob,Grep,Bash,Agent",
    ]);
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
        ensure!(
            version.starts_with("2.1."),
            "Unsupported Claude control protocol ({version}). Verify this version first"
        );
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
    // Unknown slash commands can fall through to inference. SlashCommand.builtin
    // explicitly identifies an unshadowed command owned by this CLI instance.
    // See https://code.claude.com/docs/en/agent-sdk/typescript#slashcommand
    let mut choices = body["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|command| {
            command["name"] == "usage"
                || command["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.iter().any(|a| a == "usage"))
        });
    ensure!(
        choices
            .next()
            .is_some_and(|c| c["name"] == "usage" && c["builtin"] == true)
            && choices.next().is_none(),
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
    agent: &str,
    emit: Sink<'_>,
) -> Result<()> {
    let id = v["request_id"]
        .as_str()
        .context("Missing Claude approval ID")?;
    let request = &v["request"];
    if request["subtype"] != "can_use_tool" {
        return pipe
            .send(json!({"type":"control_response","response":{
            "subtype":"error","request_id":id,"error":"Unsupported request in Mark"}}))
            .await;
    }
    let permission = Permission {
        id: id.into(),
        input: request["input"].clone(),
        tool_id: request["tool_use_id"].clone(),
    };
    let name = request["tool_name"].as_str().unwrap_or_default();
    let input = &permission.input;
    let description = match name {
        "Bash" if input["dangerouslyDisableSandbox"] != true => input["command"].as_str(),
        "Edit" | "Read" | "Write" => input["file_path"].as_str(),
        "Glob" | "Grep" => input["pattern"].as_str(),
        // A foreground Agent inherits the same restricted client and local checkout.
        // Never grant a request to change its execution or permission boundary.
        "Agent" | "Task"
            if input["isolation"].is_null()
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
    let Some(detail) = description.filter(|d| !d.is_empty() && d.len() <= 1500) else {
        emit(Signal::Status(
            "Declined an unsupported Claude tool request".into(),
        ));
        return permission.answer(pipe, false).await;
    };
    let mut description = match name {
        "Bash" => format!("Run once with network access in this local project?\n{detail}"),
        "Agent" | "Task" => format!(
            "Allow one foreground {} subagent in this local project?\n{detail}",
            label(input["subagent_type"].as_str().unwrap_or("general-purpose"))
        ),
        _ => format!("Allow {name} once in this local project?\n{detail}"),
    };
    if !agent.is_empty() {
        description = format!("Subagent {agent}\n{description}");
    }
    pending.ask(id.to_owned(), description, permission, emit)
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

fn tool(id: &str, name: &str, input: &Value, mut agent: String) -> Activity {
    let text = String::new();
    let (kind, title) = match name {
        "Bash" => {
            let command = field(input, "command").unwrap_or(name);
            ("command", command.to_owned())
        }
        "Read" | "Edit" | "Write" => (
            "file",
            label(&format!(
                "{name} {}",
                field(input, "file_path").unwrap_or_default()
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
            agent = format!("{} · {short}", label(alias));
            let description = field(input, "description").unwrap_or("Subagent");
            ("subagent", label(&format!("{role} · {description}")))
        }
        _ => ("tool", label(name)),
    };
    Activity {
        key: format!("tool:{id}"),
        kind: kind.into(),
        title,
        agent,
        text,
        status: "running".into(),
        ..Default::default()
    }
}

#[derive(Default)]
struct Transcript {
    thoughts: HashMap<String, std::time::Instant>,
    tools: HashMap<String, Activity>,
    tasks: HashMap<String, String>,
    streams: HashMap<String, (Activity, usize)>,
    next_text: usize,
    main_text: bool,
}

impl Transcript {
    fn agent(&self, v: &Value) -> String {
        let parent = field(v, "parent_tool_use_id");
        let child = field(v, "agent_id");
        parent
            .or_else(|| child.and_then(|id| self.tasks.get(id).map(String::as_str)))
            .and_then(|id| self.tools.get(id))
            .filter(|item| item.kind == "subagent")
            .map(|item| item.agent.clone())
            .unwrap_or_else(|| label(child.or(parent).unwrap_or_default()))
    }

    // The complete assistant frame acknowledges a *block*, not the whole turn.
    // A child's frame can arrive between any two main-session deltas.
    fn text(&mut self, agent: &str, s: &str, delta: bool, emit: Sink<'_>) {
        if s.is_empty() {
            return;
        }
        let (mut row, streamed) = self.streams.remove(agent).unwrap_or_else(|| {
            self.next_text += 1;
            (
                Activity {
                    key: format!("text:{}", self.next_text),
                    kind: "assistant".into(),
                    title: "Claude".into(),
                    agent: agent.into(),
                    status: "running".into(),
                    ..Activity::default()
                },
                0,
            )
        });
        if agent.is_empty() {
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
                .insert(agent.into(), (row, streamed.saturating_add(s.len())));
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
    fn thinking(&mut self, agent: &str, event: &Value, emit: Sink<'_>) {
        match event["type"].as_str() {
            Some("content_block_start") if event["content_block"]["type"] == "thinking" => {
                self.thoughts
                    .insert(agent.into(), std::time::Instant::now());
            }
            Some("content_block_stop") => {
                if let Some(since) = self.thoughts.remove(agent) {
                    self.next_text += 1;
                    let key = format!("thought:{}", self.next_text);
                    if let Some(row) = thought(key, agent, since) {
                        emit(Signal::Activity(row));
                    }
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, v: &Value, agent: &str, emit: Sink<'_>) {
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
                    if let Some(id) = field(part, "id") {
                        let row = tool(id, name, &part["input"], agent.into());
                        emit(Signal::Activity(row.clone()));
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
            let Some(item) = self.tools.get_mut(id) else {
                continue;
            };
            if item.kind != "subagent" && !agent.is_empty() && item.agent != agent {
                continue;
            }
            let failed = part["is_error"] == true || data["interrupted"] == true;
            let background = match data["status"].as_str() {
                Some("async_launched") => field(data, "agentId"),
                Some("remote_launched") => field(data, "taskId"),
                _ => field(data, "backgroundTaskId"),
            };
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
        if v["subtype"] == "task_started" {
            self.tasks.insert(task.into(), id.clone());
            self.tasks.insert(run.into(), id.clone());
        }
        if !self.tools.contains_key(&id) {
            let name = match v["task_type"].as_str() {
                Some("local_agent" | "remote_agent") => "Agent",
                Some("local_bash") => "Bash",
                _ if field(v, "subagent_type").is_some() => "Agent",
                _ => return,
            };
            let mut row = tool(&id, name, v, String::new());
            if name == "Bash" {
                row.title = label(field(v, "description").unwrap_or(name));
            }
            self.tools.insert(id.clone(), row);
        }
        let item = self.tools.get_mut(&id).unwrap();
        let patch = &v["patch"];
        match field(v, "status").or_else(|| field(patch, "status")) {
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

pub(super) async fn run(
    pipe: &mut Pipe,
    t: &Turn,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    let mut blocks = vec![json!({"type":"text","text":t.prompt})];
    blocks.extend(images.iter().map(|png| {
        json!({"type":"image","source":{
            "type":"base64","media_type":"image/png","data":png
        }})
    }));
    pipe.send(
        json!({"type":"user","message":{"role":"user","content":blocks},
        "parent_tool_use_id":null}),
    )
    .await?;
    let mut session: Option<String> = None;
    let mut pending = Approvals::<Permission>::new();
    let mut transcript = Transcript::default();
    let mut usage = usage::Claude::default();
    let mut initialized = false;
    let start_limit = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let v = tokio::select! {
            _ = tokio::time::sleep_until(start_limit), if !initialized => bail!("Claude did not confirm session start. Check its state before retrying"),
            control=controls.recv() => {
                match control {
                    Some(Control::Decide(key, allow)) => {
                        if let Some(request)=pending.resolve(&key,emit) {request.answer(pipe,allow).await?}
                        else {emit(Signal::Status("Approval expired".into()));}
                    }
                    Some(Control::Steer(_)) => emit(Signal::Status("Claude has no verified live steering. Send a follow-up when it finishes.".into())),
                    Some(Control::Stop) | None => {
                        pipe.send(json!({"type":"control_request","request_id":Uuid::new_v4().to_string(),
                             "request":{"subtype":"interrupt"}})).await?;
                        bail!("Claude stopped. Check the local files before resuming");
                    }
                }
                continue;
            }
            msg=pipe.next()=> msg?,
        };
        if let Some(id) = v["session_id"].as_str().filter(|s| !s.is_empty()) {
            ensure!(
                identifier(id)
                    && t.session.as_deref().is_none_or(|old| old == id)
                    && session.as_deref().is_none_or(|old| old == id),
                "Claude reported an unexpected session"
            );
            if session.is_none() {
                session = Some(id.into());
                emit(Signal::Session(id.into()));
            }
        }
        if v["isReplay"] == true {
            continue;
        }
        if initialized && v["parent_tool_use_id"].is_null() && v["agent_id"].is_null() {
            usage.observe(&v, &t.model, emit);
        }
        match v["type"].as_str() {
            Some("system") if v["subtype"] == "init" => {
                ensure!(v["model"] == t.model, "Claude changed the requested model");
                ensure!(
                    v["cwd"]
                        .as_str()
                        .is_none_or(|path| Path::new(path) == t.cwd),
                    "Claude changed working directory"
                );
                ensure!(
                    v["permissionMode"]
                        .as_str()
                        .is_none_or(|mode| matches!(mode, "default" | "manual")),
                    "Claude changed its permission mode"
                );
                initialized = true;
                emit(Signal::Status(format!(
                    "Claude · {} · {} requested",
                    t.model, t.effort
                )));
                if v["tools"].as_array().is_some_and(|tools| {
                    !tools.iter().any(|name| name == "Task" || name == "Agent")
                }) {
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
                transcript.task(&v, emit)
            }
            Some("system") if v["subtype"] == "status" => {
                ensure!(
                    v["permissionMode"]
                        .as_str()
                        .is_none_or(|mode| matches!(mode, "default" | "manual")),
                    "Claude changed its permission mode"
                );
            }
            Some("control_request") => {
                let agent = transcript.agent(&v["request"]);
                approval(pipe, &v, &mut pending, &agent, emit).await?;
            }
            Some("control_cancel_request") => pending.cancel(|p| v["request_id"] == p.id, emit),
            Some("stream_event") => {
                let event = &v["event"];
                let agent = transcript.agent(&v);
                if event["type"] == "message_start" || event["type"] == "content_block_start" {
                    transcript.finish_text(&agent, emit);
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
                if agent.is_empty()
                    && let Some(limits) = usage::claude_report(&v["usage_report"])
                {
                    emit(Signal::Limits(limits));
                }
                ensure!(
                    !agent.is_empty()
                        || v["message"]["model"]
                            .as_str()
                            .is_none_or(|name| name == t.model),
                    "Claude returned a different model"
                );
                transcript.assistant(&v, &agent, emit);
            }
            Some("user") => transcript.results(&v, emit),
            Some("tool_progress") => {
                if let Some(item) = field(&v, "tool_use_id").and_then(|id| transcript.tools.get(id))
                    && item.status == "running"
                    && let Some(seconds) = v["elapsed_time_seconds"].as_f64()
                {
                    emit(Signal::Activity(Activity {
                        status: format!("running · {seconds:.0}s"),
                        text: String::new(),
                        ..item.clone()
                    }));
                }
            }
            Some("rate_limit_event") => {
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
            Some("result") => {
                ensure!(
                    v["subtype"] == "success" && v["is_error"] == false,
                    "Claude {}: {}",
                    v["subtype"].as_str().unwrap_or("failed"),
                    label(
                        v["result"]
                            .as_str()
                            .or_else(|| v["errors"][0].as_str())
                            .unwrap_or("check Claude Code status")
                    )
                );
                ensure!(
                    initialized && session.is_some(),
                    "Claude did not verify the session and model"
                );
                ensure!(
                    pending.pending.is_empty()
                        && v["permission_denials"].as_array().is_none_or(Vec::is_empty),
                    "Claude ended with unresolved or denied tool requests. Inspect the local files"
                );
                if !transcript.main_text
                    && let Some(s) = v["result"].as_str()
                {
                    transcript.text("", s, false, emit);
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
