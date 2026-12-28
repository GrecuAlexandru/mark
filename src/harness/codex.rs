use super::*;

mod agents;
mod extensions;
mod goals;
#[cfg(test)]
mod offline;
mod runtime;

use agents::Feed;

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;

fn rpc_ok(value: &Value) -> Result<()> {
    if let Some(error) = value.get("error") {
        return Err(provider_error(error));
    }
    ensure!(value["result"].is_object(), "Missing Codex result");
    Ok(())
}

// Never print transport payloads, headers or upstream error bodies.
fn provider_error(error: &Value) -> anyhow::Error {
    let info = error
        .get("codexErrorInfo")
        .unwrap_or(&error["data"]["codexErrorInfo"]);
    let kind = info
        .as_str()
        .or_else(|| info.as_object()?.keys().next().map(String::as_str));
    let code = kind.and_then(|key| info[key]["httpStatusCode"].as_u64());
    match (kind, code) {
        (Some("unauthorized"), _) | (_, Some(401)) => {
            Problem::SignedOut("Codex sign-in expired. Reconnect your ChatGPT account.".into())
                .into()
        }
        (Some("rateLimitExceeded" | "usageLimitExceeded" | "sessionBudgetExceeded"), _)
        | (_, Some(429)) => anyhow::anyhow!(
            "Codex usage limit reached. Check the reset time in Accounts before continuing."
        ),
        (Some("modelNotFound"), _) => anyhow::anyhow!(
            "This Codex model is unavailable for the current account. Refresh the model list."
        ),
        (Some("contextWindowExceeded"), _) => anyhow::anyhow!(
            "The Codex context is full. Compact this conversation or start a new one."
        ),
        (
            Some(
                "responseStreamDisconnected"
                | "responseStreamConnectionFailed"
                | "httpConnectionFailed"
                | "responseTooManyFailedAttempts",
            ),
            _,
        ) => anyhow::anyhow!(
            "Codex lost its connection. Check the local changes and conversation before resuming."
        ),
        (
            Some(
                "serverOverloaded"
                | "internalServerError"
                | "flexUnavailable"
                | "policyCapacityUnavailable",
            ),
            _,
        )
        | (_, Some(500..=599)) => anyhow::anyhow!(
            "Codex is temporarily unavailable. Check the conversation before retrying."
        ),
        (Some("badRequest"), _) | (_, Some(400)) => anyhow::anyhow!(
            "Codex rejected the request. Check the model, attachments and operation."
        ),
        (
            Some(
                "inferenceHookDenied"
                | "cyberPolicy"
                | "bioPolicy"
                | "misalignmentPolicyViolation"
                | "tooManyDenials",
            ),
            _,
        )
        | (_, Some(403)) => anyhow::anyhow!(
            "Codex blocked the request. Review the instruction and provider restrictions."
        ),
        (
            Some(
                "apiKeySpendLimitExceeded"
                | "projectSpendLimitExceeded"
                | "organizationSpendLimitExceeded",
            ),
            _,
        ) => anyhow::anyhow!(
            "The provider reported a spending limit. Check the selected subscription account."
        ),
        (Some("sandboxError"), _) => anyhow::anyhow!(
            "Codex could not run in its sandbox. Check the checkout and client installation."
        ),
        (Some("activeTurnNotSteerable"), _) => anyhow::anyhow!(
            "Codex cannot steer this operation. Wait for it to finish before sending a follow-up."
        ),
        _ => anyhow::anyhow!(match error["code"].as_i64() {
            Some(-32601) =>
                "This Codex client does not support the requested operation. Check its version.",
            Some(-32602) =>
                "Codex rejected the parameters. Check the conversation and installed client version.",
            Some(-32001) => "Codex is busy. Check the conversation before trying again.",
            _ =>
                "Codex request failed. Check the conversation, sign-in and client version before retrying.",
        }),
    }
}

async fn unsupported(pipe: &mut Pipe, id: &Value) -> Result<()> {
    pipe.send(json!({"id":id,"error":{"code":-32601,"message":"Unsupported by Mark"}}))
        .await
}

pub(super) async fn call(pipe: &mut Pipe, id: u64, method: &str, params: Value) -> Result<Value> {
    let mut request = json!({"id":id, "method":method});
    if !params.is_null() {
        request["params"] = params;
    }
    pipe.send(request).await?;
    loop {
        let mut v = pipe.next().await?;
        if v.get("method").is_some() {
            ensure!(
                v["method"] != "turn/started",
                "Codex started an unexpected turn during setup. Check the conversation before resuming."
            );
            if let Some(id) = v.get("id") {
                unsupported(pipe, id).await?;
            } else if v["method"] == "account/updated" && id > 2 {
                check_account_event(&v["params"])?;
            }
        } else if v["id"] == id {
            rpc_ok(&v)?;
            return Ok(v["result"].take());
        }
    }
}

fn check_account_event(params: &Value) -> Result<()> {
    // Same-owner routing readiness can finish after the account handshake.
    // Other account changes must use a fresh authenticated pipe.
    ensure!(
        params["authMode"] == "chatgpt" && params["reason"] == "workspaceRoutingReady",
        Problem::SignedOut(
            "Codex account changed. Refresh Accounts and check the conversation before resuming."
                .into()
        )
    );
    Ok(())
}

/// Keep the routing id only for the lifetime of a single quota read.
/// The pipe and history only need the owner's opaque fingerprint.
async fn authenticate(pipe: &mut Pipe) -> Result<Option<String>> {
    call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")},
            // Opt in for the nullable canAcceptDirectInput field on loaded
            // threads. Raw model events remain disabled.
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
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
    pipe.account = owner(&account);
    Ok(workspace_id(&account).map(str::to_owned))
}

fn workspace_id(account: &Value) -> Option<&str> {
    account["workspaceRouting"]["chatgptAccountId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

fn owner(account: &Value) -> Option<String> {
    let user = string(&account["userId"]);
    let email = string(&account["account"]["email"]);
    // Neither a shared workspace nor its display name identifies a person.
    if user.trim().is_empty() && email.trim().is_empty() {
        return None;
    }
    if !account["workspaceRouting"].is_null() {
        let workspace = workspace_id(account)?;
        // A rename must not strand a session. Prefer the two stable IDs
        // whenever available, and partition the email fallback separately.
        let (kind, person) = if user.trim().is_empty() {
            ("email", email)
        } else {
            ("user", user)
        };
        return account_id(Provider::Codex, &["workspace", workspace, kind, person]);
    }
    // Preserve older clients' fingerprints, without silently treating a
    // named workspace as equivalent to a verified routing ID.
    account_id(
        Provider::Codex,
        &[user, string(&account["account"]["workspaceName"]), email],
    )
}

pub(super) async fn limits(pipe: &mut Pipe) -> Result<Vec<Limit>> {
    let workspace = authenticate(pipe).await?;
    let reply = call(
        pipe,
        3,
        "account/rateLimits/read",
        json!({"excludeResetCreditDetails":true}),
    )
    .await?;
    // Older servers omit accountId. A contradictory explicit identity
    // means the login changed while the read was in flight.
    if let Some(expected) = workspace
        && !reply["accountId"].is_null()
    {
        ensure!(
            reply["accountId"].as_str() == Some(&expected),
            Problem::SignedOut(
                "Codex usage belongs to a different account. Refresh Accounts.".into()
            )
        );
    }
    Ok(usage::codex_limits(&reply))
}

/// Unloaded goal maintenance needs authentication but no inference model.
pub(super) async fn account_only(pipe: &mut Pipe) -> Result<Catalog> {
    authenticate(pipe).await?;
    Ok(Catalog {
        source: "Codex · ChatGPT".into(),
        account: pipe.account.clone(),
        models: vec![],
    })
}

pub(super) async fn initialize(pipe: &mut Pipe) -> Result<Catalog> {
    let mut list = account_only(pipe).await?;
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
            let Some(name) = entry["model"].as_str().filter(|name| identifier(name)) else {
                continue;
            };
            let efforts = entry["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    e["reasoningEffort"]
                        .as_str()
                        .filter(|s| identifier(s))
                        .map(String::from)
                })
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

// A cwd-only turn update can restore the app-server's default environment.
// Include an explicit selection on both thread creation and turn dispatch.
fn environments(turn: &Turn) -> Value {
    // Omission chooses Codex's default environment. An explicit empty list
    // disables environment tools while still accepting inline image inputs.
    if turn.options.read_only {
        return json!([]);
    }
    let cwd = &turn.cwd;
    json!([{"environmentId":"local", "cwd":cwd, "runtimeWorkspaceRoots":[cwd]}])
}

fn local_scope(value: &Value, cwd: &Path, read_only: bool) -> bool {
    let checkout = |path: &Value| path.as_str().is_some_and(|s| Path::new(s) == cwd);
    let roots = |v: &Value| v.as_array().is_some_and(|paths| paths.iter().all(checkout));
    if (!value["environmentId"].is_null() && (read_only || value["environmentId"] != "local"))
        || (!value["runtimeWorkspaceRoots"].is_null() && !roots(&value["runtimeWorkspaceRoots"]))
    {
        return false;
    }
    // Older servers omit this field. A review additionally requires positive
    // confirmation of disabled environments on the loaded root thread.
    match &value["environments"] {
        Value::Null => true,
        Value::Array(items) if read_only => items.is_empty(),
        Value::Array(items) => matches!(items.as_slice(), [environment]
            if environment["environmentId"] == "local"
                && checkout(&environment["cwd"])
                && roots(&environment["runtimeWorkspaceRoots"])),
        _ => false,
    }
}

fn review_sandbox() -> Value {
    json!({"type":"readOnly", "networkAccess":false})
}

fn model_provider(_turn: &Turn) -> &'static str {
    // The test server lives in a separate network namespace. A release
    // always uses the built-in provider and the official ChatGPT login.
    #[cfg(test)]
    if _turn.options.scripted_codex {
        return "fixture";
    }
    "openai"
}

fn approval_policy(t: &Turn) -> &'static str {
    // On 0.172.0 "never" skips MCP elicitation. It can allow repeated
    // calls with full access or reject all calls under workspace-write.
    // Ask the adapter so Feed::request can enforce one selection per send.
    if t.options.read_only || (t.options.full_access() && t.options.mcp.is_none()) {
        "never"
    } else {
        "on-request"
    }
}

pub(super) async fn start_thread(pipe: &mut Pipe, t: &Turn) -> Result<String> {
    let review = t.options.read_only;
    let mut params = json!({
        "cwd":t.cwd, "runtimeWorkspaceRoots":[t.cwd], "model":t.model, "modelProvider":model_provider(t),
        "approvalPolicy":approval_policy(t), "approvalsReviewer":"user",
        "sandbox":if t.options.full_access() {"danger-full-access"} else {"workspace-write"},
        "config":{"model_reasoning_effort":t.effort, "model_post_turn_compact_threshold_percent":80}
    });
    if review {
        params["sandbox"] = json!("read-only");
        params["ephemeral"] = json!(true);
        params["config"] = json!({
            "model_reasoning_effort": t.effort,
            "project_doc_max_bytes": 0,
            "web_search": "disabled",
            "agents": {"enabled":false},
            "features": {"multi_agent":false,"multi_agent_v2":false,
                "shell_tool":false,"image_generation":false}
        });
    }
    const TEAM_SOURCE: &str = "mark.delegation.v1";
    if t.options.delegate.is_some() {
        params["config"]["agents"] = json!({"enabled":false});
        params["config"]["features"] = json!({"multi_agent":false,"multi_agent_v2":false});
    }
    let method = if let Some(id) = &t.session {
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        if t.options
            .delegation
            .as_ref()
            .is_some_and(|access| access.grant.enabled())
        {
            // Refresh routing guidance saved by older team-enabled clients.
            params["developerInstructions"] = json!(delegation::INSTRUCTIONS);
        }
        "thread/resume"
    } else {
        params["environments"] = environments(t);
        if t.options.delegation.is_some() {
            params["threadSource"] = json!(TEAM_SOURCE);
            params["dynamicTools"] = delegation::tools();
            params["developerInstructions"] = json!(delegation::INSTRUCTIONS);
        }
        "thread/start"
    };
    let reply = call(pipe, 30, method, params).await?;
    if t.options.delegation.as_ref().is_some_and(|access| {
        // Discovery has no dispatch. A normal chat never needs a specialist.
        access.grant.enabled() || t.options.dispatch_id.is_none()
    }) && reply["thread"]["threadSource"] != TEAM_SOURCE
    {
        if t.session.is_some() {
            bail!(
                "This Codex chat predates Mark team tools. Start a new chat with Ctrl+N and send the team request there. Nothing was sent."
            );
        }
        bail!(
            "Codex did not confirm Mark team tools on the new chat. Check the client version. Nothing was sent."
        );
    }
    ensure!(
        reply["modelProvider"] == model_provider(t)
            && reply["model"] == t.model
            && reply["reasoningEffort"] == t.effort,
        "Codex changed the model or reasoning effort"
    );
    let sandbox = &reply["sandbox"];
    ensure!(
        local_scope(&reply, &t.cwd, review) && local_scope(&reply["thread"], &t.cwd, review),
        "Codex did not confirm the requested local environment in this checkout"
    );
    let expected_policy = if review {
        ensure!(
            reply["thread"]["environments"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "Codex did not confirm disabled environment access for visual review. Update the client."
        );
        sandbox == &review_sandbox()
    } else if t.options.full_access() {
        sandbox["type"] == "dangerFullAccess"
    } else {
        sandbox["type"] == "workspaceWrite"
            && sandbox["writableRoots"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && sandbox["networkAccess"] == false
            && sandbox["excludeSlashTmp"] == true
            && sandbox["excludeTmpdirEnvVar"] == true
    };
    ensure!(
        reply["cwd"] == json!(t.cwd)
            && reply["approvalsReviewer"] == "user"
            && reply["approvalPolicy"] == approval_policy(t)
            && expected_policy,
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
        reply["thread"]["parentThreadId"].is_null()
            && reply["thread"]["canAcceptDirectInput"] != false
            && reply["thread"]["cwd"]
                .as_str()
                .is_none_or(|cwd| Path::new(cwd) == t.cwd)
            && reply["thread"]["modelProvider"]
                .as_str()
                .is_none_or(|p| p == model_provider(t)),
        "Codex did not return the requested local root thread"
    );
    ensure!(
        reply["thread"]["status"]["type"] != "active",
        "Codex already has an active turn. Reconcile it before continuing"
    );
    Ok(id.into())
}

struct Prepared {
    thread: String,
    saved: Option<goals::Snapshot>,
}

async fn prepare(pipe: &mut Pipe, t: &Turn, emit: Sink<'_>) -> Result<Option<Prepared>> {
    let native = !matches!(t.options.operation, NativeOperation::Message);
    let mut verify_goal = None;
    if let Some(previous) = t.options.reconcile_dispatch {
        ensure!(
            t.options.dispatch_id.is_some_and(|id| id != previous),
            "This message may already have run. Enter a new instruction."
        );
    }
    // A one-message native goal can be the first dispatch on a new thread.
    // All other goal operations reconcile the saved identity before resuming.
    let creating = matches!(t.options.operation, NativeOperation::Goal { .. })
        && t.options.fresh_goal
        && t.session.is_none()
        && t.options.expected_goal.is_none()
        && t.options.previous_goal.is_none()
        && t.options.expected_version.is_none();
    if (native && !creating) || t.options.reconcile_goal || t.options.reconcile_dispatch.is_some() {
        let id = t
            .session
            .as_deref()
            .filter(|id| identifier(id))
            .context("This action requires an existing Codex conversation")?;
        if t.options.reconcile_goal
            || matches!(
                t.options.operation,
                NativeOperation::Goal { .. }
                    | NativeOperation::ClearGoal
                    | NativeOperation::CompleteGoal
            )
        {
            match goals::reconcile(pipe, id, t, emit).await? {
                goals::Reconciliation::Satisfied => return Ok(None),
                goals::Reconciliation::UpdateUnloaded(saved) => {
                    return Ok(Some(Prepared {
                        thread: id.into(),
                        saved: Some(saved),
                    }));
                }
                goals::Reconciliation::Resume(saved) => verify_goal = Some(saved),
            }
        }
    }
    if let Some((name, path)) = &t.options.skill {
        emit(Signal::Status(format!("Checking skill · {name}")));
        extensions::skill(pipe, &t.cwd, name, path).await?;
    }
    let thread = start_thread(pipe, t).await?;
    if let Some((server, tool)) = &t.options.mcp {
        emit(Signal::Status(format!("Checking MCP · {server} · {tool}")));
        extensions::mcp(pipe, &thread, server, tool).await?;
    }
    if let Some(previous) = t.options.reconcile_dispatch {
        // clientUserMessageId is correlation evidence, not an idempotency
        // token. Only a new instruction or an explicit summary can follow
        // this read. Compaction leaves the original receipt in place.
        let page = call(
            pipe,
            29,
            "thread/turns/list",
            json!({"threadId":thread, "limit":2, "sortDirection":"desc", "itemsView":"full"}),
        )
        .await?;
        let data = page["data"]
            .as_array()
            .context("Codex could not confirm the prior turn")?;
        ensure!(
            data.iter().all(|turn| matches!(
                string(&turn["status"]),
                "completed" | "interrupted" | "failed"
            )),
            "Codex still reports an unsettled turn. Check the conversation before continuing."
        );
        let compact = matches!(t.options.operation, NativeOperation::Compact);
        ensure!(
            !compact || !data.is_empty(),
            "Codex returned no history to compact. Check the conversation before continuing."
        );
        let id = previous.to_string();
        let found = data.iter().find(|turn| {
            array(&turn["items"])
                .iter()
                .any(|item| item["type"] == "userMessage" && item["clientId"] == id)
        });
        let text = if let Some(turn) = found {
            format!(
                "Codex recorded the previous message as {}. It was not resent.",
                string(&turn["status"])
            )
        } else if compact {
            "Codex did not confirm the earlier message. Only the saved context will be compacted."
                .into()
        } else {
            "Codex did not confirm the earlier message. Only your new instruction will be sent."
                .into()
        };
        emit(Signal::Status(text));
    }
    if let Some(saved) = &verify_goal {
        goals::verify_loaded(pipe, &thread, saved.as_ref()).await?;
    }
    Ok(Some(Prepared {
        thread,
        saved: verify_goal.flatten(),
    }))
}

fn dispatch(t: &Turn, thread: &str, images: &[String]) -> Result<Value> {
    let (method, params) = match &t.options.operation {
        NativeOperation::Message => {
            let mut input = vec![json!({"type":"text","text":t.prompt,"text_elements":[]})];
            input.extend(
                images.iter().map(
                    |png| json!({"type":"image","url":format!("data:image/png;base64,{png}")}),
                ),
            );
            if let Some((name, path)) = &t.options.skill {
                ensure!(
                    !name.trim().is_empty()
                        && path.is_absolute()
                        && path.canonicalize().is_ok_and(|p| p == *path)
                        && path.is_file(),
                    "The selected skill changed or is unavailable. Select it again."
                );
                input.push(json!({"type":"skill","name":name,"path":path}));
            }
            let mut params = json!({
                "threadId":thread,"input":input,"cwd":t.cwd,"model":t.model,"effort":t.effort,"summary":"auto",
                "environments":environments(t),
                "approvalPolicy":approval_policy(t),"approvalsReviewer":"user",
                "sandboxPolicy":{"type":"workspaceWrite","writableRoots":[],"networkAccess":false,
                  "excludeSlashTmp":true,"excludeTmpdirEnvVar":true}
            });
            if t.options.read_only {
                params["sandboxPolicy"] = review_sandbox();
            } else if t.options.full_access() {
                params["sandboxPolicy"] = json!({"type":"dangerFullAccess"});
            }
            if let Some(dispatch) = t.options.dispatch_id {
                params["clientUserMessageId"] = json!(dispatch.to_string());
            }
            ("turn/start", params)
        }
        NativeOperation::Compact => ("thread/compact/start", json!({"threadId":thread})),
        NativeOperation::Goal {
            objective,
            token_budget,
            ..
        } => {
            ensure!(
                *token_budget <= i64::MAX as u64
                    && (1..=MAX_GOAL_CHARS).contains(&objective.trim().chars().count()),
                "A Codex goal needs an objective up to 4,000 characters and a supported budget."
            );
            ensure!(
                *token_budget == 0 || t.options.goal_reserve < *token_budget,
                "The saved Codex goal has reached its token budget."
            );
            let mut params = json!({"threadId":thread,"origin":"user","status":"active"});
            // Omission preserves a saved budget. Explicit null clears it
            // atomically with activation on a verified existing objective.
            if t.options.fresh_goal {
                params["objective"] = json!(objective.trim());
                params["tokenBudget"] = json!((*token_budget != 0).then_some(*token_budget));
            } else if *token_budget == 0
                && (t.options.previous_budget.is_some()
                    || t.options
                        .expected_goal
                        .as_ref()
                        .is_some_and(|(_, budget)| *budget != 0))
            {
                params["tokenBudget"] = Value::Null;
            }
            ("thread/goal/set", params)
        }
        NativeOperation::CompleteGoal => (
            "thread/goal/set",
            json!({"threadId":thread,"origin":"user","status":"complete"}),
        ),
        NativeOperation::ClearGoal => (
            "thread/goal/clear",
            json!({"threadId":thread,"origin":"user"}),
        ),
    };
    Ok(json!({"id":31,"method":method,"params":params}))
}

pub(super) async fn run(
    pipe: &mut Pipe,
    t: &Turn,
    images: &[String],
    emit: Sink<'_>,
    controls: &mut Controls,
) -> Result<()> {
    let Some(Prepared { thread, saved }) = (tokio::select! {
        biased;
        _ = super::cancel_before_start(controls, emit) => bail!("Stopped before sending"),
        r = timeout(Duration::from_secs(30), prepare(pipe, t, emit)) => r.context("Codex thread handshake timed out")??,
    }) else {
        return Ok(());
    };
    emit(Signal::Session(thread.clone()));
    let request = dispatch(t, &thread, images)?;
    tokio::select! {
        biased;
        _ = super::cancel_before_start(controls, emit) => bail!("Stopped before sending"),
        r = before_send(t, emit) => r?,
    }
    if matches!(t.options.operation, NativeOperation::Goal { .. })
        && t.options.fresh_goal
        && let Some(previous) = &saved
    {
        tokio::select! {
            biased;
            _ = super::cancel_before_start(controls, emit) => bail!("Stopped before activating the new goal"),
            result = timeout(Duration::from_secs(12), goals::retire_completed(pipe, &thread, previous)) =>
                result.context("Codex did not confirm replacement. Check the saved goal.")??,
        }
    }
    if matches!(t.options.operation, NativeOperation::Goal { .. })
        && t.options.fresh_goal
        && t.options.dispatch_id.is_some()
    {
        tokio::select! {
            biased;
            _ = super::cancel_before_start(controls, emit) => bail!("Stopped before activating the new goal"),
            r = goals::confirm_goal_slot(emit) => r?,
        }
    }
    let approvals = delegation::Permissions::new(t, emit);
    let routed = |s| approvals.root(s);
    let mut runtime = runtime::Runtime::new(&thread, t, &routed, saved, &approvals);
    let result = runtime.drive(pipe, controls, request).await;
    controls.close();
    runtime.finish(pipe, result.is_err()).await;
    result
}

impl Feed<'_> {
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
        let key = item_key(thread, string(&p["turnId"]), id);
        // Deltas have no sequence number. Equal consecutive text can be
        // intentional. Suppress duplicate lifecycle events and late output
        // after a terminal item, preserving the authoritative final text.
        if !id.is_empty() {
            if self.completed.contains(&key) {
                return;
            }
            if complete {
                self.started.remove(&key);
                self.completed.insert(key.clone());
            } else if update && !self.started.insert(key.clone()) {
                return;
            }
        }
        if complete && i["status"] == "declined" {
            self.declined = true;
        }
        let mut row = Activity {
            key,
            status: status(i, complete).into(),
            ..Default::default()
        };
        self.scope(thread, &mut row);
        if !update {
            row.append = true;
            row.text = string(&p["delta"]).into();
        }
        let (category, title) = match kind {
            "userMessage" if thread != self.root && complete && i["clientId"].is_null() => {
                row.text = array(&i["content"])
                    .iter()
                    .filter(|v| v["type"] == "text")
                    .filter_map(|v| v["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if row.text.is_empty() {
                    return;
                }
                ("system", "Agent instruction".into())
            }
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
                        if matches!(string(&i["phase"]), "final_answer" | "finalAnswer")
                            && !id.is_empty()
                            && i["delivery"].is_null()
                            && i["moderation"]["moderated"] != true
                            && !row.text.is_empty()
                        {
                            (self.emit)(Signal::Answer(row.text.clone()));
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
                    let moved = change["kind"]["move_path"]
                        .as_str()
                        .or_else(|| change["kind"]["movePath"].as_str());
                    if complete
                        && i["status"] == "completed"
                        && row.status == "done"
                        && !id.is_empty()
                        && !path.is_empty()
                        && matches!(action, "add" | "update" | "delete")
                        && let Some(diff) = change["diff"].as_str()
                    {
                        (self.emit)(Signal::Proof(crate::checkout::Proof {
                            agent: thread.into(),
                            item: row.key.clone(),
                            path: path.into(),
                            kind: action.into(),
                            moved_to: moved.map(String::from),
                            diff: diff.into(),
                        }));
                    }
                    let display = if let Some(to) = moved {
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
                        actor: row.actor.clone(),
                        parent: row.parent.clone(),
                        agent: row.agent.clone(),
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
                row.text = if let Some(s) = output.as_str() {
                    s.into()
                } else {
                    array(output)
                        .iter()
                        .filter_map(|v| v["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                if row.text.is_empty() && i["error"].is_object() {
                    row.status = "failed".into();
                    row.text =
                        "Tool call failed. Check the selected tool and its availability.".into();
                }
                let title = if kind == "dynamicToolCall"
                    && source.is_empty()
                    && matches!(tool, "mark_delegate" | "mark_message")
                {
                    delegation::describe(tool, &i["arguments"], &mut row.text)
                } else {
                    label(&format!("{source} {tool}"))
                };
                ("tool", title)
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
                            if let Some(mut row) =
                                since.and_then(|since| thought(row.key, &row.agent, since))
                            {
                                self.scope(thread, &mut row);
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
                if complete && !id.is_empty() && row.status == "done" {
                    self.compacted = true;
                    self.usage.compacted(&row.key, self.emit);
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
                if self
                    .children
                    .get(id)
                    .is_some_and(|agent| agent.parent != thread)
                {
                    return;
                }
                match string(&i["kind"]) {
                    "started" => self.register(thread, id, string(&i["agentPath"]), ""),
                    "interacted" => {
                        self.aggregate(id, "running", "");
                    }
                    "completed" => {
                        self.aggregate(id, "done", "");
                    }
                    "interrupted" => {
                        self.aggregate(id, "interrupted", "");
                    }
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
        if self.measure_progress
            && complete
            && matches!(category, "assistant" | "command" | "file" | "tool")
            && (!row.text.is_empty() || category != "assistant")
        {
            let progress = self.progress.get_or_insert_with(blake3::Hasher::new);
            for field in [category, &row.title, &row.text] {
                progress.update(&(field.len() as u64).to_le_bytes());
                progress.update(field.as_bytes());
            }
        }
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
                let message = if matches!(string(&s["status"]), "errored" | "notFound") {
                    "Subagent unavailable or failed. Review its latest activity."
                } else {
                    string(&s["message"])
                };
                let delivered = self
                    .children
                    .get(id)
                    .is_some_and(|agent| agent.parent == thread)
                    && (targets.iter().any(|target| target == id) || operation == "listAgents")
                    && self.aggregate(id, status(s, false), message);
                if !delivered && !message.is_empty() {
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
            if row.status == "done" && !targets.is_empty() && row.text == prompt {
                return;
            }
        }
        let names = targets
            .iter()
            .filter_map(Value::as_str)
            .map(|id| self.children.get(id).map(|a| a.name.as_str()).unwrap_or(id))
            .collect::<Vec<_>>()
            .join(", ");
        // A collaboration call belongs to its sender. Assigning all of its
        // recipients as one display name creates a fictitious child.
        row.kind = if thread == self.root {
            "subagent"
        } else {
            "tool"
        }
        .into();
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
        if !names.is_empty() {
            row.title.push_str(&format!(" · {}", label(&names)));
        }
        (self.emit)(Signal::Activity(row));
    }
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn item_key(thread: &str, turn: &str, id: &str) -> String {
    let key = format!("item/{thread}/{turn}/{id}");
    if key.len() > 300 || id.contains('/') {
        blake3::hash(key.as_bytes()).to_string()
    } else {
        key
    }
}

fn status(item: &Value, complete: bool) -> &'static str {
    match string(&item["status"]) {
        "failed" | "errored" | "notFound" | "declined" => "failed",
        "interrupted" => "interrupted",
        _ if item["success"] == false || item["exitCode"].as_i64().is_some_and(|n| n != 0) => {
            "failed"
        }
        "completed" => "done",
        "shutdown" => "ended",
        _ if complete => "done",
        _ => "running",
    }
}
