//! OpenCode 2 over the Agent Client Protocol: JSON-RPC on private pipes.
//! See https://opencode.ai/docs/cli/acp/ for the messages it extends.
use super::*;
use std::time::Instant;

#[cfg(test)]
#[path = "opencode_tests.rs"]
mod tests;

/// The effort of a model that offers none, and the client's own choice.
pub(super) const DEFAULT: &str = "default";
const PROMPT: u64 = 20;

/// Models covered by the Go plan, and the ones that cost nothing. The same
/// account also lists models billed by use. Those are never offered.
fn included(id: &str) -> bool {
    id.starts_with("opencode-go/") || (id.starts_with("opencode/") && id.ends_with("-free"))
}

/// The rules every session starts with. Tools are listed by name, so a tool
/// added by a later release stays off until Mark can describe its requests.
fn config(cwd: &Path) -> Value {
    let rule = |action: &str, effect| json!({"action":action,"resource":"*","effect":effect});
    let mut permissions = vec![rule("*", "deny")];
    permissions.extend(["read", "glob", "grep"].map(|tool| rule(tool, "allow")));
    permissions.extend(
        [
            "edit",
            "shell",
            "subagent",
            "webfetch",
            "websearch",
            "external_directory",
        ]
        .map(|tool| rule(tool, "ask")),
    );
    // Project settings are off, so its instructions are named here.
    let instructions: Vec<_> = [cwd.join("AGENTS.md")]
        .into_iter()
        .filter(|file| file.symlink_metadata().is_ok_and(|m| m.is_file()))
        .collect();
    json!({
        "share":"disabled",
        "instructions":instructions,
        "permissions":permissions,
        "policies":[
            rule("provider.use", "deny"),
            {"action":"provider.use","resource":"opencode","effect":"allow"},
            {"action":"provider.use","resource":"opencode-go","effect":"allow"},
            rule("plugin.use", "deny"),
            rule("mcp.use", "deny"),
        ],
    })
}

/// The client keeps its own sign-in and sessions. Its settings are replaced
/// for this process, so neither a repository nor a global file can widen them.
pub(super) fn prepare(cmd: &mut Command, home: &Path, cwd: &Path, state: &Path) -> Result<()> {
    let own = |path: &str| -> Result<PathBuf> {
        let dir = home.join(path);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        Ok(dir)
    };
    for path in [
        ".local/share/opencode",
        ".local/state/opencode",
        ".cache/opencode",
    ] {
        let dir = own(path)?;
        cmd.arg("--bind").arg(&dir).arg(&dir);
    }
    let settings = state.join("settings");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&settings)?;
    fs::write(settings.join("opencode.json"), config(cwd).to_string())?;
    cmd.arg("--ro-bind")
        .arg(settings)
        .arg(own(".config/opencode")?)
        .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1");
    Ok(())
}

pub(super) fn arguments(cmd: &mut Command) {
    cmd.args(["--", "opencode", "acp"]);
}

async fn refuse(pipe: &mut Pipe, id: &Value) -> Result<()> {
    pipe.send(json!({"jsonrpc":"2.0","id":id,
        "error":{"code":-32601,"message":"Unsupported by Mark"}}))
        .await
}

// Error strings may include the full request, credential headers or URLs.
// Retain only actionable meanings of known JSON-RPC and HTTP status codes.
fn code(error: &Value) -> Option<i64> {
    error["data"]["statusCode"]
        .as_i64()
        .or_else(|| error["statusCode"].as_i64())
        .or_else(|| error["code"].as_i64())
}

fn failure(error: &Value) -> &'static str {
    match code(error) {
        Some(-32000 | 401) => "Sign in to OpenCode again",
        Some(403) => "Check the selected OpenCode account and model",
        Some(429) => "OpenCode rate limit reached. Check the reset time under Accounts",
        Some(500..=599) => "OpenCode is temporarily unavailable",
        Some(-32601) => "Update OpenCode to support this operation",
        Some(-32602) => "OpenCode rejected the request. Check the selected model and session",
        _ => "OpenCode could not complete the request. Check the connection and local changes",
    }
}

fn outcome(mut reply: Value) -> Result<Value> {
    if let Some(error) = reply.get("error") {
        // The protocol reserves this code for a missing sign-in.
        if matches!(code(error), Some(-32000 | 401)) {
            bail!(Problem::SignedOut(failure(error).into()));
        }
        bail!("{}", failure(error));
    }
    ensure!(reply.get("result").is_some(), "Missing OpenCode result");
    Ok(reply["result"].take())
}

async fn call(pipe: &mut Pipe, id: u64, method: &str, params: Value) -> Result<Value> {
    pipe.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
        .await?;
    loop {
        let v = pipe.next().await?;
        if v.get("method").is_some() {
            if let Some(id) = v.get("id") {
                refuse(pipe, id).await?;
            }
        } else if v["id"] == id {
            return outcome(v);
        }
    }
}

/// The policies above need 2.3. Version 1 answers to the same command.
fn supported(version: &str) -> bool {
    let mut parts = version.split('.').map(|n| n.parse::<u32>().ok());
    matches!((parts.next().flatten(), parts.next().flatten()), (Some(2), Some(minor)) if minor >= 3)
}

async fn greet(pipe: &mut Pipe) -> Result<String> {
    let hello = call(
        pipe,
        1,
        "initialize",
        json!({
            "protocolVersion":1,
            "clientCapabilities":{"session":{"compaction":{}}},
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")}
        }),
    )
    .await?;
    let version = hello["agentInfo"]["version"].as_str().unwrap_or_default();
    ensure!(
        hello["protocolVersion"] == 1
            && hello["agentInfo"]["name"] == "OpenCode"
            && supported(version),
        "Mark needs OpenCode 2.3 or newer. This is {}",
        if version.is_empty() {
            "an unknown version".into()
        } else {
            label(version)
        }
    );
    Ok(version.into())
}

fn option<'a>(reply: &'a Value, id: &str) -> Option<&'a Value> {
    reply["configOptions"]
        .as_array()?
        .iter()
        .find(|o| o["id"] == id)
}
fn values(option: Option<&Value>) -> impl Iterator<Item = &Value> {
    option
        .and_then(|o| o["options"].as_array())
        .into_iter()
        .flatten()
}
fn efforts(reply: &Value) -> Vec<String> {
    let mut list: Vec<String> = values(option(reply, "effort"))
        .filter_map(|v| v["value"].as_str())
        .filter(|v| identifier(v) && *v != DEFAULT)
        .map(Into::into)
        .collect();
    list.insert(0, DEFAULT.into());
    list
}

async fn set(pipe: &mut Pipe, id: u64, session: &str, key: &str, value: &str) -> Result<Value> {
    let reply = call(
        pipe,
        id,
        "session/set_config_option",
        json!({"sessionId":session,"configId":key,"value":value}),
    )
    .await?;
    ensure!(
        option(&reply, key).is_some_and(|o| o["currentValue"] == value),
        "OpenCode did not accept {key} {value}"
    );
    Ok(reply)
}

/// Ask an unused session what it offers, then remove it. No prompt is sent.
pub(super) async fn catalog(pipe: &mut Pipe, cwd: &Path) -> Result<Catalog> {
    let version = greet(pipe).await?;
    let opened = call(pipe, 2, "session/new", json!({"cwd":cwd,"mcpServers":[]})).await?;
    let session = opened["sessionId"]
        .as_str()
        .filter(|id| identifier(id))
        .context("Missing OpenCode session")?
        .to_owned();
    let result = async {
        let mut listed = values(option(&opened, "model"))
            .filter_map(|v| Some((v["value"].as_str()?, v["name"].as_str().unwrap_or_default())))
            .filter(|(id, _)| included(id) && model_id(Provider::OpenCode, id))
            .collect::<Vec<_>>();
        ensure!(
            listed.iter().any(|(id, _)| id.starts_with("opencode-go/")),
            Problem::SignedOut("Sign in with an OpenCode account that has a Go plan".into())
        );
        listed.sort_by_key(|(id, _)| !id.starts_with("opencode-go/"));
        let mut models = Vec::new();
        for (n, (id, name)) in listed.into_iter().take(120).enumerate() {
            let reply = set(pipe, 100 + n as u64, &session, "model", id).await?;
            models.push(Model {
                id: id.into(),
                name: label(name.split_once(" / ").map_or(name, |(_, name)| name)),
                note: if id.starts_with("opencode-go/") {
                    String::new()
                } else {
                    "Free. The provider may keep what you send.".into()
                },
                efforts: efforts(&reply),
                // The client accepts images for every model. Whether a model
                // reads them is not reported here.
                images: false,
            });
        }
        Ok(Catalog {
            // ACP model discovery has no verified account identifier.
            account: None,
            source: format!("OpenCode {version} · Go"),
            models,
        })
    }
    .await;
    for (id, method) in [(3, "session/close"), (4, "session/delete")] {
        let _ = call(pipe, id, method, json!({"sessionId":session})).await;
    }
    result
}

/// Open or resume the session and confirm its model before anything is sent.
pub(super) async fn open(pipe: &mut Pipe, t: &Turn) -> Result<String> {
    ensure!(
        included(&t.model),
        "{} is billed by use. Choose a Go or free model",
        t.model
    );
    greet(pipe).await?;
    let mut params = json!({"cwd":t.cwd,"mcpServers":[]});
    let method = if let Some(id) = &t.session {
        params["sessionId"] = json!(id);
        "session/resume"
    } else {
        "session/new"
    };
    let opened = call(pipe, 2, method, params).await?;
    let id = opened["sessionId"]
        .as_str()
        .or(t.session.as_deref())
        .filter(|id| identifier(id) && t.session.as_deref().is_none_or(|old| old == *id))
        .context("OpenCode opened a different session")?
        .to_owned();
    ensure!(
        values(option(&opened, "model")).any(|v| v["value"] == t.model.as_str()),
        "Model {} is not in this account's catalog",
        t.model
    );
    let mut reply = set(pipe, 3, &id, "model", &t.model).await?;
    ensure!(
        efforts(&reply).contains(&t.effort),
        "{} did not advertise effort {}",
        t.model,
        t.effort
    );
    if option(&reply, "effort").is_some() {
        reply = set(pipe, 4, &id, "effort", &t.effort).await?;
    }
    ensure!(
        option(&reply, "model").is_some_and(|o| o["currentValue"] == t.model.as_str())
            && option(&reply, "mode").is_some_and(|o| o["currentValue"] == "build"),
        "OpenCode changed the model or agent"
    );
    Ok(id)
}

struct Permission {
    id: Value,
    tool: String,
    allow: String,
    reject: String,
}
impl Permission {
    async fn answer(self, pipe: &mut Pipe, allow: bool) -> Result<()> {
        let option = if allow { self.allow } else { self.reject };
        pipe.send(json!({"jsonrpc":"2.0","id":self.id,
            "result":{"outcome":{"outcome":"selected","optionId":option}}}))
            .await
    }
}

pub(super) async fn run(
    pipe: &mut Pipe,
    t: &Turn,
    session: &str,
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    ensure!(
        matches!(t.options.operation, NativeOperation::Message),
        "OpenCode does not support this operation. Nothing was sent."
    );
    emit(Signal::Session(session.into()));
    tokio::select! {
        biased;
        _ = cancel_before_start(controls, emit) => bail!("Stopped before sending"),
        result = before_send(t, emit) => result?,
    }
    pipe.send(
        json!({"jsonrpc":"2.0","id":PROMPT,"method":"session/prompt","params":{
        "sessionId":session,"prompt":[{"type":"text","text":t.prompt}]}}),
    )
    .await?;
    let ready = format!("OpenCode · {} · {}", t.model, t.effort);
    emit(Signal::Status(ready.clone()));
    let mut feed = Feed::new(&t.cwd, session, emit);
    let mut pending = Approvals::<Permission>::new();
    loop {
        let msg = tokio::select! {
            control = controls.recv() => {
                match control {
                    Some(Control::Decide(key, allow)) => match pending.resolve(&key, emit) {
                        Some(request) => {
                            feed.decided(&request.tool, allow);
                            request.answer(pipe, allow).await?;
                        }
                        None => emit(Signal::Status("Approval expired".into())),
                    },
                    Some(Control::Steer(_)) => emit(Signal::Status(
                        "OpenCode has no verified live steering. Send a follow-up when it finishes.".into(),
                    )),
                    Some(Control::Child { .. }) => emit(Signal::Status(
                        "OpenCode does not expose direct control of this subagent.".into(),
                    )),
                    Some(Control::Stop) | None => {
                        pipe.send(json!({"jsonrpc":"2.0","method":"session/cancel",
                            "params":{"sessionId":session}})).await?;
                        bail!("OpenCode stopped. Check the local files before resuming");
                    }
                }
                continue;
            }
            v = pipe.read_event(!pending.pending.is_empty()) => v?,
        };
        let Some(method) = msg["method"].as_str() else {
            if msg["id"] != PROMPT {
                continue;
            }
            let reply = outcome(msg)?;
            ensure!(
                pending.pending.is_empty(),
                "OpenCode ended with unresolved permissions. Check the local files."
            );
            let completed = reply["stopReason"] == "end_turn" && feed.declined.is_empty();
            feed.finish(&reply["usage"], completed);
            ensure!(
                feed.declined.is_empty(),
                "OpenCode stopped after a tool was declined. Review the local changes before continuing."
            );
            return match reply["stopReason"].as_str() {
                Some("end_turn") => Ok(()),
                Some("cancelled") => bail!("OpenCode stopped before it finished"),
                Some("max_tokens") => bail!("The reply reached the model's length limit"),
                Some("refusal") => bail!("The model declined to answer"),
                _ => bail!("OpenCode ended without a clear result. Check the local files"),
            };
        };
        let p = &msg["params"];
        match (method, msg.get("id")) {
            ("session/update", None) if p["sessionId"] == session => {
                if let Some(retry) = p["update"]["_meta"].get("opencode/retry") {
                    emit(Signal::Status(if retry.is_null() {
                        ready.clone()
                    } else {
                        format!("OpenCode is retrying · {}", failure(&retry["error"]))
                    }));
                }
                feed.update(&p["update"]);
            }
            ("session/request_permission", Some(id)) if p["sessionId"] == session => {
                feed.request(pipe, p, id, &mut pending).await?;
            }
            (_, Some(id)) => refuse(pipe, id).await?,
            _ => {}
        }
    }
}

#[derive(Default)]
struct Tool {
    name: String,
    kind: String,
    title: String,
    input: Value,
    actor: String,
    since: Option<Instant>,
}

/// Turns session updates into the activity rows the other clients produce.
struct Feed<'a> {
    cwd: &'a Path,
    root: &'a str,
    emit: Sink<'a>,
    tools: HashMap<String, Tool>,
    // Key by native ID. The empty ID is the main agent.
    writing: HashMap<String, String>,
    // ACP has no separate result text. Only the last root message still
    // open at a verified end_turn may become a complete answer.
    final_message: Option<String>,
    thinking: HashMap<String, (String, Instant)>,
    children: HashMap<String, ChildSession>,
    declined: HashSet<String>,
    compactions: HashSet<String>,
}

struct ChildSession {
    name: String,
    parent: String,
}

impl<'a> Feed<'a> {
    fn new(cwd: &'a Path, root: &'a str, emit: Sink<'a>) -> Self {
        Self {
            cwd,
            root,
            emit,
            tools: HashMap::new(),
            writing: HashMap::new(),
            final_message: None,
            thinking: HashMap::new(),
            children: HashMap::new(),
            declined: HashSet::new(),
            compactions: HashSet::new(),
        }
    }

    fn row(&self, mut row: Activity) {
        if let Some(child) = self.children.get(&row.actor) {
            row.agent.clone_from(&child.name);
            row.parent.clone_from(&child.parent);
        }
        (self.emit)(Signal::Activity(row));
    }

    /// A malformed child envelope must never become main-session activity.
    /// The provider's title is a label, not a way to join two agents' data.
    fn actor(&mut self, holder: &Value) -> Option<String> {
        let Some(child) = holder["_meta"].get("opencode/child-session") else {
            return Some(String::new());
        };
        let id = child["id"]
            .as_str()
            .filter(|id| *id != self.root && identifier(id))?;
        let parent = child["parentID"]
            .as_str()
            .filter(|p| *p != id && identifier(p))?;
        let parent = if parent == self.root { "" } else { parent };
        if let Some(known) = self.children.get(id) {
            return (known.parent == parent).then(|| id.into());
        }
        // A nested agent can speak before its parent. Retain its parent ID
        // but never introduce a cycle if the parent arrives later.
        let mut ancestor = parent;
        while let Some(known) = self.children.get(ancestor) {
            if known.parent == id {
                return None;
            }
            ancestor = &known.parent;
        }
        let name = label(
            child["title"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or(id),
        );
        self.children.insert(
            id.into(),
            ChildSession {
                name: name.clone(),
                parent: parent.into(),
            },
        );
        self.row(Activity {
            key: format!("agent/{id}"),
            kind: "subagent".into(),
            title: format!("Subagent · {name}"),
            actor: id.into(),
            status: "running".into(),
            ..Default::default()
        });
        Some(id.into())
    }

    /// Close what this agent was writing or thinking.
    fn settle(&mut self, agent: &str) {
        if agent.is_empty() {
            self.final_message = None;
        }
        if let Some(key) = self.writing.remove(agent) {
            self.row(Activity {
                key,
                actor: agent.into(),
                status: "done".into(),
                ..Default::default()
            });
        }
        if let Some((key, since)) = self.thinking.remove(agent)
            && let Some(row) = thought(key, agent, since)
        {
            self.row(Activity {
                actor: agent.into(),
                ..row
            });
        }
    }

    fn update(&mut self, u: &Value) {
        let Some(agent) = self.actor(u) else { return };
        let id = string(&u["messageId"]);
        match string(&u["sessionUpdate"]) {
            "agent_message_chunk" if u["content"]["type"] == "text" => {
                let text = string(&u["content"]["text"]);
                let key = format!("message/{agent}/{id}");
                if text.is_empty() {
                    return;
                }
                if self.writing.get(&agent) != Some(&key) {
                    self.settle(&agent);
                    if agent.is_empty() && !id.is_empty() {
                        self.final_message = Some(String::new());
                    }
                    self.writing.insert(agent.clone(), key.clone());
                }
                if agent.is_empty() {
                    if let Some(message) = &mut self.final_message {
                        if message.len().saturating_add(text.len()) <= 1_000_000 {
                            message.push_str(text);
                        } else {
                            // Never promote a clipped prefix to a goal result.
                            self.final_message = None;
                        }
                    }
                    (self.emit)(Signal::Text(text.into()));
                }
                self.row(Activity {
                    key,
                    kind: "assistant".into(),
                    title: "OpenCode".into(),
                    text: text.into(),
                    actor: agent,
                    status: "streaming".into(),
                    append: true,
                    ..Default::default()
                });
            }
            // These chunks are the model's own reasoning, not a summary made
            // for a reader. Only their duration is kept.
            "agent_thought_chunk" => {
                let key = format!("thought/{agent}/{id}");
                if self.thinking.get(&agent).is_none_or(|(k, _)| *k != key) {
                    self.settle(&agent);
                    self.thinking.insert(agent, (key, Instant::now()));
                }
            }
            "tool_call" | "tool_call_update" => {
                self.settle(&agent);
                self.tool(u, agent);
            }
            "usage_update" if agent.is_empty() => {
                let used = u["used"].as_u64();
                (self.emit)(Signal::Usage(Box::new(Usage {
                    context_used: used,
                    context_limit: u["size"].as_u64().filter(|n| *n > 0),
                    ..Default::default()
                })));
            }
            "compaction_update" if agent.is_empty() && u["status"] == "completed" => {
                let id = string(&u["compactionId"]);
                if id.is_empty() || !self.compactions.insert(id.into()) {
                    return;
                }
                (self.emit)(Signal::Usage(Box::new(Usage {
                    compactions: Some(self.compactions.len() as u64),
                    ..Default::default()
                })));
            }
            _ => {}
        }
    }

    /// Later updates only carry what changed.
    fn learn(&mut self, u: &Value, agent: String) -> String {
        let raw_id = string(&u["toolCallId"]);
        if raw_id.is_empty() || raw_id.len() > 512 {
            return String::new();
        }
        let id = format!("{agent}/{raw_id}");
        let tool = self.tools.entry(id.clone()).or_default();
        for (field, key) in [
            (&mut tool.name, "name"),
            (&mut tool.kind, "kind"),
            (&mut tool.title, "title"),
        ] {
            if let Some(value) = u[key].as_str().filter(|s| !s.is_empty()) {
                *field = value.into();
            }
        }
        if u["rawInput"].as_object().is_some_and(|o| !o.is_empty()) {
            tool.input = u["rawInput"].clone();
        }
        tool.actor = agent;
        id
    }

    fn decided(&mut self, tool: &str, allow: bool) {
        if allow {
            // Waiting for an answer is not part of the command.
            if let Some(tool) = self.tools.get_mut(tool) {
                tool.since = Some(Instant::now());
            }
        } else {
            self.declined.insert(tool.into());
        }
    }

    fn near(&self, path: &str) -> String {
        let path = Path::new(path);
        path.strip_prefix(self.cwd)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    fn tool(&mut self, u: &Value, agent: String) {
        let id = self.learn(u, agent);
        let state = string(&u["status"]);
        // A pending call has no input yet, so there is nothing to name.
        if id.is_empty() || !matches!(state, "in_progress" | "completed" | "failed") {
            return;
        }
        let tool = self.tools.get_mut(&id).unwrap();
        let since = *tool.since.get_or_insert_with(Instant::now);
        let tool = &self.tools[&id];
        let input = &tool.input;
        let texts: Vec<_> = array(&u["content"])
            .iter()
            .filter(|c| c["type"] == "content")
            .filter_map(|c| c["content"]["text"].as_str())
            .collect();
        let mut row = Activity {
            key: format!("tool/{id}"),
            actor: tool.actor.clone(),
            status: match state {
                "in_progress" => "running",
                "completed" => "done",
                _ if self.declined.contains(&id) => "denied",
                _ => "failed",
            }
            .into(),
            ..Default::default()
        };
        let paths = array(&u["locations"])
            .iter()
            .filter_map(|l| l["path"].as_str())
            .map(|path| self.near(path))
            .collect::<Vec<_>>()
            .join(", ");
        let (kind, title) = match (tool.name.as_str(), tool.kind.as_str()) {
            // A parent tool result is separate from the child's session.
            // ACP does not guarantee a one-to-one mapping by description.
            ("subagent", _) => {
                row.text = claude::display_text(&texts.join("\n"));
                (
                    "tool",
                    format!("Delegate · {}", label(string(&input["description"]))),
                )
            }
            ("shell", _) | (_, "execute") => {
                row.cwd = string(&input["cwd"]).into();
                let exit = u["rawOutput"]["metadata"]["exit"].as_i64();
                let output = match (texts.as_slice(), exit) {
                    ([output @ .., last], Some(_)) if last.starts_with("Exit code") => output,
                    (all, _) => all,
                };
                row.text = claude::display_text(&output.join("\n"));
                if state != "in_progress" {
                    if let Some(code) = exit {
                        if code != 0 {
                            row.status = "failed".into();
                            row.text.push_str(&format!("\nExit code {code}"));
                        }
                        row.status.push_str(&format!(" · Exit {code}"));
                    }
                    if row.status != "denied" {
                        row.status
                            .push_str(&format!(" · {:.1}s", since.elapsed().as_secs_f64()));
                    }
                }
                ("command", string(&input["command"]).to_owned())
            }
            (_, "edit" | "delete" | "move") => {
                let patches: Vec<_> = array(&u["rawOutput"]["metadata"]["files"])
                    .iter()
                    .filter_map(|f| f["patch"].as_str())
                    .collect();
                row.text = claude::display_text(&if patches.is_empty() {
                    texts.join("\n")
                } else {
                    patches.join("\n")
                });
                (
                    "file",
                    if paths.is_empty() {
                        "File edit".into()
                    } else {
                        paths
                    },
                )
            }
            (name, _) => {
                row.text = claude::display_text(&texts.join("\n"));
                let pattern = string(&input["pattern"]);
                let title = match name {
                    "read" if !paths.is_empty() => format!("Read {paths}"),
                    "glob" => format!("Glob {pattern}"),
                    "grep" => format!("Grep {pattern}"),
                    "websearch" => format!("Search · {}", string(&input["query"])),
                    "webfetch" => format!("Fetch {}", string(&input["url"])),
                    _ => tool.title.clone(),
                };
                ("tool", label(&title))
            }
        };
        row.kind = kind.into();
        row.title = title;
        self.row(row);
    }

    /// Every request is answered once. Requests Mark cannot describe exactly
    /// are declined, and nothing is ever allowed for good.
    async fn request(
        &mut self,
        pipe: &mut Pipe,
        p: &Value,
        id: &Value,
        pending: &mut Approvals<Permission>,
    ) -> Result<()> {
        let call = &p["toolCall"];
        let Some(agent) = self.actor(call) else {
            return refuse(pipe, id).await;
        };
        let tool = self.learn(call, agent.clone());
        if tool.is_empty() {
            return refuse(pipe, id).await;
        }
        let choice = |kind: &str| {
            array(&p["options"])
                .iter()
                .find(|o| o["kind"] == kind)
                .and_then(|o| o["optionId"].as_str())
                .map(str::to_owned)
        };
        let Some(reject) = choice("reject_once") else {
            return refuse(pipe, id).await;
        };
        let known = &self.tools[&tool];
        let input = &known.input;
        let paths: Vec<_> = array(&call["locations"])
            .iter()
            .filter_map(|l| l["path"].as_str())
            .collect();
        let inside = !paths.is_empty()
            && paths
                .iter()
                .all(|p| Path::new(p).starts_with(self.cwd) && !p.contains("/../"));
        let near = || {
            paths
                .iter()
                .map(|p| self.near(p))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let question = match known.name.as_str() {
            "shell" => Some((
                "Run once with network access in this local project?",
                string(&input["command"]).to_owned(),
            )),
            "edit" | "write" | "patch" if inside => {
                Some(("Allow this edit once in this local project?", near()))
            }
            "read" | "glob" | "grep" => Some(("Allow reading this once?", near())),
            "webfetch" => Some(("Allow this web request once?", string(&input["url"]).into())),
            "websearch" => Some((
                "Allow this web search once?",
                string(&input["query"]).into(),
            )),
            "subagent" => Some((
                "Allow one subagent in this local project?",
                string(&input["description"]).into(),
            )),
            _ => None,
        }
        .filter(|(_, detail)| !detail.trim().is_empty() && detail.len() <= 1500);
        let (Some((question, detail)), Some(allow)) = (question, choice("allow_once")) else {
            let name = label(&known.name);
            self.declined.insert(tool.clone());
            (self.emit)(Signal::Status(format!(
                "Declined an unsupported request · {name}"
            )));
            return Permission {
                id: id.clone(),
                tool,
                allow: String::new(),
                reject,
            }
            .answer(pipe, false)
            .await;
        };
        let who = self
            .children
            .get(&agent)
            .map(|child| format!("Subagent {} · {agent}\n", child.name))
            .unwrap_or_default();
        pending.ask_for(
            agent,
            id.to_string(),
            format!("{who}{question}\n{detail}"),
            Permission {
                id: id.clone(),
                tool,
                allow,
                reject,
            },
            self.emit,
        )
    }

    /// ACP only guarantees that child notifications stop when this prompt
    /// returns. A successful parent response cannot certify a child outcome.
    fn finish(&mut self, usage: &Value, completed: bool) {
        if completed {
            let answer = self.final_message.take();
            for agent in self
                .writing
                .keys()
                .chain(self.thinking.keys())
                .cloned()
                .collect::<Vec<_>>()
            {
                self.settle(&agent);
            }
            for id in self.children.keys() {
                self.row(Activity {
                    key: format!("agent/{id}"),
                    kind: "subagent".into(),
                    actor: id.clone(),
                    status: "ended".into(),
                    ..Default::default()
                });
            }
            if let Some(text) = answer.filter(|s| !s.trim().is_empty()) {
                (self.emit)(Signal::Answer(text));
            }
        }
        // Input arrives without its cached part, and output without thinking.
        let count = |key: &str| usage[key].as_u64();
        let sum = |parts: [Option<u64>; 3]| {
            parts[0]?
                .checked_add(parts[1].unwrap_or(0))?
                .checked_add(parts[2].unwrap_or(0))
        };
        if count("totalTokens").is_some() {
            (self.emit)(Signal::Usage(Box::new(Usage {
                input: sum([
                    count("inputTokens"),
                    count("cachedReadTokens"),
                    count("cachedWriteTokens"),
                ]),
                output: sum([count("outputTokens"), count("thoughtTokens"), None]),
                cached_input: count("cachedReadTokens"),
                cache_write: count("cachedWriteTokens"),
                reasoning_output: count("thoughtTokens"),
                total: count("totalTokens"),
                compactions: Some(self.compactions.len() as u64),
                ..Default::default()
            })));
        }
    }
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The Go allowance, when this account has one. The client marks this report
/// as experimental, so anything unexpected reads as no report.
pub(super) async fn limits(mut cmd: Command) -> Result<Vec<Limit>> {
    cmd.args([
        "--",
        "opencode",
        "--standalone",
        "api",
        "get",
        "/api/experimental/usage/limits",
    ])
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stderr(Stdio::null());
    let output = timeout(Duration::from_secs(20), cmd.output())
        .await
        .context("OpenCode usage request timed out")??;
    ensure!(
        output.status.success() && output.stdout.len() < 256 * 1024,
        "OpenCode did not report its usage"
    );
    Ok(allowance(&serde_json::from_slice(&output.stdout)?))
}

fn allowance(report: &Value) -> Vec<Limit> {
    let go = &report["data"]["go"];
    [("rolling", 300), ("weekly", 10_080), ("monthly", 43_200)]
        .into_iter()
        .filter_map(|(key, minutes)| {
            let used = go[key]["percent"]
                .as_f64()
                .filter(|n| (0.0..=100.0).contains(n))?;
            Some(Limit {
                provider: Provider::OpenCode,
                account: None,
                window_minutes: Some(minutes),
                label: "OpenCode".into(),
                used_percent: Some(used),
                resets_at: go[key]["resetsAt"].as_i64().map(|ms| ms / 1000),
                status: if go[key]["limited"] == true {
                    "rejected".into()
                } else {
                    String::new()
                },
            })
        })
        .collect()
}
