//! Offline app-server sessions. A wire peer consumes every client request, including
//! approval replies, and interleaves notifications for independent native threads.
use super::*;
use std::sync::Mutex;

#[test]
fn workspace_name_alone_cannot_identify_a_codex_owner() {
    let mut account = json!({"account":{"type":"chatgpt","workspaceName":"Example"}});
    assert!(owner(&account).is_none());
    account["account"]["email"] = json!(" ");
    account["userId"] = json!("\t");
    assert!(owner(&account).is_none());
    account["userId"] = json!("user-fixture");
    let first = owner(&account).unwrap();
    assert!(!first.contains("user-fixture"));
    account["userId"] = Value::Null;
    account["account"]["email"] = json!("person@example.invalid");
    let second = owner(&account).unwrap();
    assert_ne!(first, second);
    assert!(!second.contains("person"));
    account["account"]["workspaceName"] = json!("Other");
    assert_ne!(owner(&account).unwrap(), second);
}

#[test]
fn stable_workspace_routing_separates_same_name_subscriptions() {
    let mut account = json!({
        "account":{"type":"chatgpt","workspaceName":"Labs"},
        "workspaceRouting":{"chatgptAccountId":"workspace-one"}
    });
    assert!(owner(&account).is_none());
    account["account"]["email"] = json!("person@example.invalid");
    let email = owner(&account).unwrap();
    account["account"]["email"] = json!("PERSON@EXAMPLE.INVALID");
    assert_eq!(owner(&account).unwrap(), email);
    account["userId"] = json!("user");
    let first = owner(&account).unwrap();
    account["userId"] = json!("User");
    assert_ne!(owner(&account).unwrap(), first);
    account["userId"] = json!("user");
    account["workspaceRouting"]["chatgptAccountId"] = json!("Workspace-one");
    assert_ne!(owner(&account).unwrap(), first);
    account["workspaceRouting"]["chatgptAccountId"] = json!("workspace-one");
    assert_ne!(email, first);
    account["account"]["email"] = Value::Null;
    account["account"]["workspaceName"] = json!("Renamed");
    assert_eq!(owner(&account).unwrap(), first);
    account["workspaceRouting"]["chatgptAccountId"] = json!("workspace-two");
    assert_ne!(owner(&account).unwrap(), first);
    account["workspaceRouting"]["chatgptAccountId"] = json!(" ");
    assert!(owner(&account).is_none());
    account["workspaceRouting"] = Value::Null;
    assert_ne!(owner(&account).unwrap(), first);
}

const HELLO: &str = r#"
import json, os
def read(): return json.loads(input())
def send(**msg): print(json.dumps(msg), flush=True)
def reply(method, **params):
    r=read()
    assert r["method"]==method, r
    send(id=r["id"], result=params)
def event(method, thread="main", turn="first", **data):
    if turn: data["turnId"]=turn
    send(method=method, params=dict(threadId=thread, **data))
def item(event_kind, id, type, thread="main", turn="first", **data):
    event("item/"+event_kind, thread, turn, item=dict(id=id, type=type, **data))
def approve(id, thread, turn, **overrides):
    params=dict(threadId=thread, turnId=turn, itemId="cmd", cwd=os.getcwd(), command="pwd")
    params.update(overrides)
    send(method="item/commandExecution/requestApproval", id=id, params=params)
def begin(thread, turn):
    send(method="turn/started", params=dict(threadId=thread,turn=dict(id=turn)))
def finish(thread="main", turn="first"):
    send(method="turn/completed", params=dict(threadId=thread,turn=dict(id=turn,status="completed")))
reply("initialize")
assert read()["method"]=="initialized"
reply("account/read", account=dict(type="chatgpt"))
reply("model/list",data=[dict(model="example",supportedReasoningEfforts=[dict(reasoningEffort="high")])])
reply("thread/start",thread=dict(id="main"), sandbox=dict(type="workspaceWrite",writableRoots=[],
      networkAccess=False,excludeSlashTmp=True,excludeTmpdirEnvVar=True), model="example",
      modelProvider="openai", reasoningEffort="high",cwd=os.getcwd(),approvalPolicy="on-request",approvalsReviewer="user")
reply("turn/start",turn=dict(id="first"))
"#;

// Production intentionally suppresses provider stderr. Keep a traceback for
// the synthetic Python peer in its disposable fixture only, so a syntax error
// or failed protocol assertion names the offending line in the test log.
fn peer(cwd: &Path, script: &str) -> (Command, PathBuf, PathBuf) {
    let receipt = cwd.join(Uuid::new_v4().to_string());
    let diagnostics = receipt.with_extension("log");
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args([
            "-I",
            "-c",
            r#"
import sys, traceback
try:
    exec(compile(sys.argv[2], "offline Codex peer", "exec"))
except Exception:
    with open(sys.argv[3], "w") as log:
        traceback.print_exc(file=log)
    raise
"#,
        ])
        .arg(&receipt)
        .arg(script)
        .arg(&diagnostics)
        .current_dir(cwd);
    (cmd, receipt, diagnostics)
}

async fn play(script: &str) -> Vec<Signal> {
    let dir = tempfile::tempdir().unwrap();
    let turn = Turn {
        options: TurnOptions {
            interactive: true,
            ..Default::default()
        },
        provider: Provider::Codex,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "Test".into(),
        session: None,
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    let (cmd, _, diagnostics) = peer(&turn.cwd, &format!("{HELLO}\n{script}\nfinish()"));
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        if let Signal::Approval(key, text) = &signal
            && !text.contains("withdraw")
        {
            tx.send(Control::Decide(key.clone(), true)).unwrap();
        }
        events.lock().unwrap().push(signal)
    };
    timeout(
        Duration::from_secs(5),
        drive(cmd, Provider::Codex, Some(&turn), &[], &emit, &mut rx),
    )
    .await
    .expect("offline app-server stalled")
    .unwrap_or_else(|e| {
        panic!(
            "{e:#}\n{}",
            fs::read_to_string(diagnostics).unwrap_or_default()
        )
    });
    events.into_inner().unwrap()
}

fn rows(events: &[Signal]) -> Vec<&Activity> {
    events
        .iter()
        .filter_map(|s| {
            if let Signal::Activity(a) = s {
                Some(a)
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn command_deltas_final_output_edits_search_and_public_summary() {
    let events=play(r#"
item("started","cmd","commandExecution",command="cargo check",status="inProgress")
event("item/commandExecution/outputDelta",itemId="cmd",delta="Working")
item("completed","cmd","commandExecution",command="cargo check",status="failed",exitCode=1,durationMs=1264,aggregatedOutput="Working\nError")
event("item/fileChange/patchUpdated",itemId="edit",changes=[dict(path="src/main.rs",kind=dict(type="update"),diff="+ line")])
item("completed","edit","fileChange",status="completed",changes=[dict(path="src/main.rs",kind=dict(type="update"),diff="+ line")])
item("completed","search","webSearch",query="Search docs",results=[dict(title="Doc",url="https://example.test/")])
item("started","tool","mcpToolCall",server="local",tool="check",status="inProgress")
event("item/mcpToolCall/progress",itemId="tool",message="Checking")
item("completed","tool","mcpToolCall",server="local",tool="check",status="completed",result=dict(content=[dict(type="text",text="Verified")]))
event("item/reasoning/textDelta",itemId="raw",delta="HIDDEN")
item("completed","raw","reasoning",summary=["Public summary"],content=["HIDDEN"])
event("turn/plan/updated",plan=[dict(step="Check changes",status="inProgress")])
event("item/agentMessage/delta",delta="Answer",itemId="text")
item("completed","text","agentMessage",text="Answer")
"#).await;
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let list = rows(&events);
    let cmd = list
        .iter()
        .find(|r| r.kind == "command" && r.append)
        .unwrap();
    assert_eq!((&*cmd.title, &*cmd.text), ("cargo check", "Working"));
    assert!(list.iter().any(|r| r.key == cmd.key
        && !r.append
        && r.status == "failed · Exit 1 · 1.3s"
        && r.title == "cargo check"
        && r.text == "Working\nError\nExit code 1"));
    assert!(list.iter().any(|r| r.kind == "file"
        && r.status == "done"
        && r.title.contains("main.rs")
        && r.text.contains("+ line")));
    assert!(list.iter().any(|r| r.kind == "tool"
        && r.title.contains("Search docs")
        && r.text.contains("example.test")));
    assert!(
        list.iter()
            .any(|r| r.kind == "tool" && r.append && r.text.contains("Checking"))
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "tool" && r.status == "done" && r.text.contains("Verified"))
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "reasoning" && r.text == "Public summary")
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "plan" && r.text.contains("Check changes"))
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "assistant" && r.status == "done" && r.text == "Answer")
    );
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Text(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn spawned_threads_cannot_cross_turns_commands_or_approvals() {
    let events=play(r#"
begin("unknown","other")
item("completed","msg","agentMessage","unknown","other",text="HIDDEN")
approve(70,"unknown","other")
assert read()["error"]["code"]==-32601
item("completed","spawn","collabAgentToolCall",senderThreadId="main",receiverThreadIds=["child"],tool="spawnAgent",
     prompt="Review tests",status="completed",agentsStates={"child":{"status":"running"}})
send(method="thread/started",params=dict(thread=dict(id="child",parentThreadId="main",agentNickname="Ada",cwd=os.getcwd())))
begin("child","nested")
event("item/agentMessage/delta","child","nested",itemId="msg",delta="Reviewing")
item("completed","msg","agentMessage","child","nested",text="Reviewing")
item("started","cmd","commandExecution","child","nested",command="pwd")
event("item/commandExecution/outputDelta","child","nested",itemId="cmd",delta="here")
approve(71,"child","wrong")
assert read()["error"]["code"]==-32601
approve(72,"child","nested",cwd="/")
assert read()["result"]["decision"]=="decline"
approve(73,"child","nested")
assert read()==dict(id=73,result=dict(decision="accept"))
approve(74,"child","nested",command="withdraw")
event("serverRequest/resolved","main",None,requestId=74)
finish("child","nested")
approve(75,"child","nested")
assert read()["error"]["code"]==-32601
item("completed","msg","agentMessage",text="Main")
item("completed","wait","collabAgentToolCall",senderThreadId="main",receiverThreadIds=["child"],tool="wait",
     status="completed",agentsStates={"child":{"status":"completed","message":"Tests pass"}})
"#).await;
    assert!(!format!("{events:?}").contains("HIDDEN"));
    assert!(
        events
            .iter()
            .any(|s| matches!(s,Signal::Approval(_,v) if v.contains("Ada")))
    );
    assert!(events.iter().any(|s| matches!(s, Signal::Withdrawn)));
    assert_eq!(
        events
            .iter()
            .filter_map(|s| if let Signal::Text(t) = s {
                Some(t.as_str())
            } else {
                None
            })
            .collect::<Vec<_>>(),
        ["Main"]
    );
    let list = rows(&events);
    assert!(
        list.iter()
            .any(|a| a.kind == "subagent" && a.title.contains("Review tests"))
    );
    assert!(list.iter().any(|a| a.kind == "subagent"
        && a.agent == "Ada"
        && a.status == "done"
        && a.text == "Tests pass"));
    assert!(
        list.iter()
            .any(|a| a.kind == "command" && a.agent == "Ada" && a.text == "here")
    );
    let child = list
        .iter()
        .find(|a| a.kind == "assistant" && a.agent == "Ada")
        .unwrap();
    assert!(
        list.iter()
            .any(|a| a.kind == "assistant" && a.agent.is_empty() && a.key != child.key)
    );
}

#[tokio::test]
async fn native_activity_requires_a_registered_agent_and_an_active_turn() {
    let events=play(r#"
item("completed","spoof","collabAgentToolCall",senderThreadId="other",receiverThreadIds=["rogue"],tool="spawnAgent",status="completed")
begin("rogue","x")
approve(8,"rogue","x")
assert read()["error"]["code"]==-32601
item("completed","create","subAgentActivity",agentPath="/worker",agentThreadId="worker",kind="started")
approve(9,"worker","x")
assert read()["error"]["code"]==-32601
begin("worker","x")
reply("thread/read",thread=dict(id="worker",parentThreadId="main",agentNickname="Worker",cwd=os.getcwd(),canAcceptDirectInput=False))
item("completed","childmsg","agentMessage","worker","x",text="Here")
item("completed","end","subAgentActivity",agentPath="/worker",agentThreadId="worker",kind="completed")
finish("worker","x")
approve(10,"worker","x")
assert read()["error"]["code"]==-32601
"#).await;
    assert!(
        rows(&events)
            .iter()
            .any(|a| a.kind == "assistant" && !a.agent.is_empty() && a.text == "Here")
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Text(_) | Signal::Approval(..)))
    );
}

#[tokio::test]
async fn metadata_checks_parent_draft_and_root_turn_before_accepting_child_events() {
    let events = play(
        r#"
for id,parent,cwd in [("foreign","another",os.getcwd()),("remote","main","/"),("child","main",os.getcwd())]:
    source=dict(subAgent=dict(thread_spawn=dict(parent_thread_id=parent,agent_nickname="Bob",depth=1)))
    send(method="thread/started",params=dict(thread=dict(id=id,source=source,cwd=cwd,modelProvider="openai")))
    send(method="turn/started",params=dict(threadId=id,turn=dict(id="old",rootTurnId="stale" if id=="child" else "first")))
    approve(id,id,"old")
    assert read()["error"]["code"]==-32601
begin("child","task")
item("started","cmd","commandExecution","child","task",command="echo one\necho two")
event("item/commandExecution/outputDelta","child","task",itemId="cmd",delta="one\ntwo")
item("completed","cmd","commandExecution","child","task",command="echo one\necho two",exitCode=0)
approve(103,"child","task",kind="stdin")
assert read()["result"]["decision"]=="decline"
approve(104,"child","task",command="withdraw")
event("serverRequest/resolved","child",None,requestId=104)
event("thread/closed","child",None)
approve(105,"child","task")
assert read()["error"]["code"]==-32601
item("completed","wait","collabAgentToolCall",senderThreadId="main",receiverThreadIds=["prior"],tool="wait",
     status="completed",agentsStates={"prior":{"status":"completed","message":"Previous report"}})
begin("prior","task")
approve(106,"prior","task")
assert read()["error"]["code"]==-32601
"#,
    ).await;
    let list = rows(&events);
    let command = list
        .iter()
        .filter(|a| a.kind == "command")
        .collect::<Vec<_>>();
    assert_eq!(command.len(), 3);
    assert_eq!(command[0].agent, "Bob");
    assert_eq!(command[0].title, "echo one\necho two");
    assert!(command[1].append && command[1].text == "one\ntwo");
    assert!(command[2].status == "done" && command[2].text.is_empty());
    assert!(
        list.iter()
            .any(|a| a.kind == "subagent" && a.text.contains("Previous report"))
    );
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Withdrawn))
            .count(),
        1
    );
}

#[tokio::test]
async fn limits_handshake_only_reads_the_subscription() {
    // Reply only after the exact request sequence. A model, thread, turn or
    // prompt call would fail this fixture. EOF must follow the rate read.
    let script = r#"
import json, sys
def receive(method):
    request = json.loads(input())
    assert request["method"] == method, request
    return request
def reply(req, **data): print(json.dumps(dict(id=req["id"], result=data)), flush=True)
reply(receive("initialize"))
receive("initialized")
account = receive("account/read")
assert account["params"] == {"refreshToken":False}
reply(account, account=dict(type="chatgpt"))
request = receive("account/rateLimits/read")
assert request["params"] == {"excludeResetCreditDetails": True}
default = dict(limitId="codex", primary=dict(usedPercent=25, windowDurationMins=300, resetsAt=1800000000),
               secondary=dict(usedPercent=0, windowDurationMins=10080, resetsAt=None))
other = dict(limitId="fast", limitName="Fast", primary=dict(usedPercent=5, windowDurationMins=300))
reply(request, rateLimits=default, rateLimitsByLimitId=dict(codex=default,fast=other))
assert sys.stdin.read() == ""
"#;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().args(["-I", "-c", script]);
    let mut pipe = Pipe::spawn(&mut cmd).unwrap();
    let windows = timeout(Duration::from_secs(5), limits(&mut pipe))
        .await
        .unwrap()
        .unwrap();
    pipe.close().await;
    assert!(pipe.child.try_wait().unwrap().unwrap().success());
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].window_minutes, Some(300));
    assert_eq!(windows[0].used_percent, Some(25.0));
    assert_eq!(windows[0].resets_at, Some(1800000000));
    assert_eq!(windows[1].window_minutes, Some(10080));
    assert_eq!(windows[1].used_percent, Some(0.0));
    assert_eq!(windows[1].resets_at, None);
    assert_eq!(windows[2].label, "Fast");
}

#[tokio::test]
async fn quota_read_rejects_a_switched_workspace_without_echoing_ids() {
    let script = r#"
import json,sys
def respond(method, **params):
    req=json.loads(input())
    assert req["method"]==method
    print(json.dumps(dict(id=req["id"],result=params)),flush=True)
respond("initialize")
assert json.loads(input())["method"]=="initialized"
respond("account/read", account=dict(type="chatgpt"), userId="fixture-person",
        workspaceRouting=dict(chatgptAccountId="fixture-workspace"))
respond("account/rateLimits/read",accountId=json.loads(sys.argv[1]),
        rateLimits=dict(primary=dict(usedPercent=12,windowDurationMins=300)))
assert sys.stdin.read()==""
"#;
    for (account, matched) in [
        (Value::Null, true),
        (json!("fixture-workspace"), true),
        (json!("fixture-other"), false),
        (json!(123), false),
    ] {
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.env_clear()
            .args(["-I", "-c", script, &account.to_string()]);
        let mut pipe = Pipe::spawn(&mut cmd).unwrap();
        let reply = timeout(Duration::from_secs(5), limits(&mut pipe))
            .await
            .unwrap();
        pipe.close().await;
        assert!(pipe.child.try_wait().unwrap().unwrap().success());
        assert!(!pipe.account.as_deref().unwrap().contains("fixture"));
        if matched {
            assert_eq!(reply.unwrap()[0].used_percent, Some(12.0));
        } else {
            let error = reply.unwrap_err();
            assert!(matches!(
                error.downcast_ref::<Problem>(),
                Some(Problem::SignedOut(_))
            ));
            assert!(!error.to_string().contains("fixture"));
        }
    }
}

#[tokio::test]
async fn cumulative_usage_is_scoped_to_the_active_root_turn() {
    let events = play(r#"
send(method="account/rateLimits/updated",params=dict(rateLimits=dict(primary=dict(usedPercent=27,windowDurationMins=300))))
totals = dict(totalTokens=1400,inputTokens=1200,cachedInputTokens=900,cacheWriteInputTokens=32,
              outputTokens=200,reasoningOutputTokens=100)
u = dict(total=totals,last=dict(totalTokens=350),modelContextWindow=1000)
event("thread/tokenUsage/updated",turn="previous",tokenUsage=dict(total=dict(totalTokens=20000)))
event("thread/tokenUsage/updated",thread="other",tokenUsage=dict(total=dict(totalTokens=20000)))
event("thread/tokenUsage/updated",tokenUsage=u)
event("thread/tokenUsage/updated",tokenUsage=u)
event("item/reasoning/summaryTextDelta",itemId="public",delta="Public")
event("item/reasoning/textDelta",itemId="public",delta="HIDDEN")
item("completed","public","reasoning",summary=["Public summary"],content=["HIDDEN"])
item("started","compact","contextCompaction")
item("completed","compact","contextCompaction")
item("completed","compact","contextCompaction")
"#).await;
    let updates: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Usage(u) => Some(&**u),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 2);
    assert_eq!(
        updates[0],
        &Usage {
            input: Some(1200),
            output: Some(200),
            cached_input: Some(900),
            cache_write: Some(32),
            reasoning_output: Some(100),
            total: Some(1400),
            context_used: Some(350),
            context_limit: Some(1000),
            compactions: Some(0),
            cumulative: true,
            ..Usage::default()
        }
    );
    assert_eq!(updates[1].compactions, Some(1));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Limits(v) if v[0].used_percent==Some(27.)))
    );
    assert!(
        rows(&events)
            .iter()
            .any(|r| r.kind == "reasoning" && r.append && r.text == "Public")
    );
    assert!(!format!("{events:?}").contains("HIDDEN"));
}

#[tokio::test]
async fn summary_deltas_keep_boundaries_and_partial_text_keeps_its_final_tail() {
    let events=play(r#"
event("item/reasoning/summaryPartAdded",itemId="summary",summaryIndex=0)
event("item/reasoning/summaryTextDelta",itemId="summary",summaryIndex=0,delta="First")
event("item/reasoning/summaryPartAdded",itemId="summary",summaryIndex=1)
event("item/reasoning/summaryPartAdded",itemId="summary",summaryIndex=1)
event("item/reasoning/summaryTextDelta",itemId="summary",summaryIndex=1,delta="Second")
event("item/reasoning/textDelta",itemId="summary",delta="HIDDEN")
event("item/reasoning/summaryTextDelta",itemId="summary",summaryIndex=2,delta="Third")
item("completed","summary","reasoning",summary=[],content=["HIDDEN"])
event("item/agentMessage/delta",itemId="answer",delta="Ready")
item("completed","answer","agentMessage",text="Ready now")
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(inputTokens=130,outputTokens=8),last=dict(inputTokens=50,outputTokens=5)))
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=110),last=dict(totalTokens=110)))
"#).await;
    let summary: String = rows(&events)
        .iter()
        .filter(|a| a.kind == "reasoning")
        .map(|a| a.text.as_str())
        .collect();
    assert_eq!(summary, "First\n\nSecond\n\nThird");
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let text: String = events
        .iter()
        .filter_map(|s| match s {
            Signal::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Ready now");
    let usage: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Usage(u) => Some((u.total, u.context_used)),
            _ => None,
        })
        .collect();
    assert_eq!(usage, vec![(Some(138), Some(55))]);
}

// Fixture for operations other than a plain message. Every assertion in the
// peer, including the final EOF check, must pass even when Rust returns an
// expected error. No local client, model or account is touched.
const OPERATIONS: &str = r#"
from pathlib import Path
import sys
def expect(method):
    r=read()
    assert r["method"]==method, r
    return r
def resume():
    r=expect("thread/resume")
    assert r["params"]["threadId"]=="main" and r["params"]["excludeTurns"] is True
    assert r["params"]["cwd"]==os.getcwd()
    send(id=r["id"],result=dict(thread=dict(id="main",cwd=os.getcwd(),modelProvider="openai",status=dict(type="idle")),
        sandbox=dict(type="workspaceWrite",writableRoots=[],networkAccess=False,excludeSlashTmp=True,excludeTmpdirEnvVar=True),
        model="example",modelProvider="openai",reasoningEffort="high",cwd=os.getcwd(),approvalPolicy="on-request",approvalsReviewer="user"))
def goal(status="active",tokens=0,seconds=0,objective="Run the checks"):
    return dict(threadId="main",objective=objective,status=status,tokenBudget=2500,tokensUsed=tokens,timeUsedSeconds=seconds)
def activate(previous=None, fresh=True):
    reply("thread/goal/get",goal=previous)
    if fresh and previous is not None:
        reply("thread/goal/get",goal=previous)
        clear=expect("thread/goal/clear")
        assert clear["params"]==dict(threadId="main",origin="automatic")
        send(id=clear["id"],result=dict(cleared=True))
        event("thread/goal/cleared",turn=None)
        reply("thread/goal/get",goal=None)
    r=expect("thread/goal/set")
    expected=dict(threadId="main",status="active",origin="user")
    if fresh: expected.update(objective="Run the checks",tokenBudget=2500)
    assert r["params"]==expected,r
    send(id=r["id"],result=dict(goal=goal() if fresh else dict(previous,status="active")))
def child(id, turn, parent="main", direct=False, name="Ada"):
    spawn=dict(parent_thread_id=parent,agent_nickname=name,depth=1 if parent=="main" else 2)
    send(method="thread/started",params=dict(thread=dict(id=id,source=dict(subagent=dict(thread_spawn=spawn)),
        cwd=os.getcwd(),modelProvider="openai",canAcceptDirectInput=direct)))
    send(method="turn/started",params=dict(threadId=id,turn=dict(id=turn,rootTurnId="first")))
"#;

fn fixture_turn(dir: &tempfile::TempDir, operation: NativeOperation) -> Turn {
    Turn {
        options: TurnOptions {
            interactive: true,
            fresh_goal: matches!(operation, NativeOperation::Goal { .. }),
            operation,
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
        provider: Provider::Codex,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "New instruction".into(),
        session: Some("main".into()),
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    }
}

async fn wire(
    turn: &Turn,
    body: &str,
    persist: bool,
    control: impl Fn(&Signal, &mpsc::UnboundedSender<Control>) + Send + Sync,
) -> (Result<String>, Vec<Signal>) {
    let end = if matches!(
        turn.options.operation,
        NativeOperation::ClearGoal | NativeOperation::CompleteGoal
    ) {
        "reply(\"model/list\""
    } else {
        "reply(\"thread/start\""
    };
    let prelude = HELLO.split_once(end).unwrap().0;
    exchange(turn, prelude, body, persist, control).await
}

async fn exchange(
    turn: &Turn,
    prelude: &str,
    body: &str,
    persist: bool,
    control: impl Fn(&Signal, &mpsc::UnboundedSender<Control>) + Send + Sync,
) -> (Result<String>, Vec<Signal>) {
    let script = format!(
        "{prelude}\n{OPERATIONS}\n{body}\nassert sys.stdin.read() == ''\nPath(sys.argv[1]).touch()"
    );
    let (cmd, receipt, diagnostics) = peer(&turn.cwd, &script);
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        control(&signal, &tx);
        if let Signal::BeforeSend(ack) | Signal::GoalSlot(ack) = signal {
            if persist {
                let _ = ack.send(());
            }
        } else {
            events.lock().unwrap().push(signal);
        }
    };
    let images = read_images(turn).unwrap();
    let result = timeout(
        Duration::from_secs(5),
        drive(cmd, Provider::Codex, Some(turn), &images, &emit, &mut rx),
    )
    .await
    .expect("offline Codex session stalled");
    assert!(
        receipt.is_file(),
        "Offline fixture failed {result:?}\n{}",
        fs::read_to_string(diagnostics).unwrap_or_default()
    );
    (result, events.into_inner().unwrap())
}

#[tokio::test]
async fn same_name_children_nested_failure_two_approvals_and_exact_edit_receipts() {
    let repo = tempfile::tempdir().unwrap();
    fs::write(repo.path().join("owner.txt"), "unsaved by agent").unwrap();
    let turn = fixture_turn(&repo, NativeOperation::Message);
    let pending = Mutex::new(None::<String>);
    let (result, events) = wire(&turn, r#"
import subprocess
resume()
reply("turn/start",turn=dict(id="first"))
for who in ["left","right"]:
    item("completed","spawn-"+who,"collabAgentToolCall",senderThreadId="main",receiverThreadIds=[who],
        tool="spawnAgent",prompt="Edit "+who,status="completed",agentsStates={who:{"status":"running"}})
    child(who,"step")
child("nested","deep","right")
approve(70,"left","step")
approve(71,"right","step")
assert read()==dict(id=70,result=dict(decision="accept"))
assert read()==dict(id=71,result=dict(decision="decline"))
approve(70,"left","step")
for who in ["left","right"]:
    name=who+".txt"
    assert Path("owner.txt").read_text()=="unsaved by agent"
    subprocess.run([sys.executable,"-I","-c","from pathlib import Path; import sys; Path(sys.argv[1]).write_text('ok')", name],check=True)
    assert Path(name).read_text()=="ok"
    for _ in range(2):
        item("completed","edit","fileChange",who,"step",status="completed",
             changes=[dict(kind=dict(type="add"),path=name,diff="ok")])
        item("completed","answer","agentMessage",who,"step",text=who+" done")
    item("completed","failed","fileChange",who,"step",status="failed",
             changes=[dict(kind=dict(type="delete"),path="owner.txt",diff="unsaved by agent")])
    event("item/agentMessage/delta",who,"step",itemId="answer",delta="LATE")
item("completed","cmd","commandExecution","nested","deep",command="false",exitCode=1,aggregatedOutput="check failed")
send(method="turn/completed",params=dict(threadId="nested",turn=dict(id="deep",status="failed",error=dict(codexErrorInfo="sandboxError",message="HIDDEN"))))
finish("right","step")
finish("left","step")
begin("left","step")
event("item/agentMessage/delta","left","step",itemId="late",delta="LATE")
approve(72,"left","step")
assert read()["error"]["code"]==-32601
item("completed","root","agentMessage",text="Root result")
item("completed","root","agentMessage",text="Root result")
finish()
"#, true, |signal,tx| match signal {
        Signal::Approval(key, question) if question.contains("left") => *pending.lock().unwrap() = Some(key.clone()),
        Signal::Tickets(tickets) if tickets.len()==2 => {
            assert_eq!(tickets[0].0,"left");
            assert_eq!(tickets[1].0,"right");
            tx.send(Control::Decide(pending.lock().unwrap().take().unwrap(),true)).unwrap();
        }
        Signal::Approval(key, _) => tx.send(Control::Decide(key.clone(),false)).unwrap(),
        _ => {}
    }).await;
    result.unwrap();
    let list = rows(&events);
    assert!(!format!("{events:?}").contains("LATE"));
    for actor in ["left", "right"] {
        assert!(list.iter().any(|row| row.actor == actor
            && row.agent == "Ada"
            && row.parent.is_empty()
            && row.title.ends_with(actor)));
        assert_eq!(
            list.iter()
                .filter(|row| row.actor == actor && row.kind == "assistant")
                .count(),
            1
        );
        assert!(events.iter().any(|s| matches!(s, Signal::Proof(proof) if proof.agent == actor && proof.path == format!("{actor}.txt") && proof.diff=="ok" && proof.item==format!("item/{actor}/step/edit"))));
        assert_eq!(
            fs::read_to_string(repo.path().join(format!("{actor}.txt"))).unwrap(),
            "ok"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Proof(_)))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Text(_)))
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("owner.txt")).unwrap(),
        "unsaved by agent"
    );
    assert!(list.iter().any(|r| r.actor == "nested"
        && r.parent == "right"
        && r.text.contains("sandbox")
        && r.status == "failed"));
    assert!(list.iter().any(|r| r.actor == "nested"
        && r.parent == "right"
        && r.kind == "command"
        && r.status == "failed"));
}

#[tokio::test]
async fn delayed_parent_snapshots_never_close_a_later_child_turn_or_take_its_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Message);
    let ticket = Mutex::new(None);
    let (result,events)=wire(&turn,r#"
resume()
reply("turn/start",turn=dict(id="first"))
child("child","t1",direct=True)
finish("child","t1")
begin("child","t2")
approve(72,"child","t2")
def snapshot(tool,status,message):
    item("completed","snapshot-"+tool,"collabAgentToolCall",senderThreadId="main",
         receiverThreadIds=["child"],tool=tool,status="completed",
         agentsStates={"child":{"status":status,"message":message}})
def activity(kind):
    item("completed","report-"+kind,"subAgentActivity",agentPath="/worker",agentThreadId="child",kind=kind)
snapshot("wait","completed","First result")
snapshot("listAgents","interrupted","Old report")
activity("completed")
item("completed","exec","commandExecution","child","t2",command="pwd",status="completed",exitCode=0,aggregatedOutput="Still active")
item("completed","trigger","agentMessage",text="Allow now")
assert read()==dict(id=72,result=dict(decision="accept"))
send(method="turn/completed",params=dict(threadId="child",turn=dict(id="t2",status="completed",durationMs=1200)))
snapshot("closeAgent","errored","HIDDEN")
activity("interrupted")
finish()
"#,true,|s,tx|match s {
        Signal::Approval(key,_) => *ticket.lock().unwrap()=Some(key.clone()),
        Signal::Text(text) if text=="Allow now" => {
            tx.send(Control::Decide(ticket.lock().unwrap().take().unwrap(),true)).unwrap();
        }
        _=>{}
    }).await;
    result.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Denied | Signal::Withdrawn))
    );
    let list = rows(&events);
    for text in ["First result", "Old report"] {
        assert!(
            list.iter()
                .any(|r| r.actor.is_empty() && r.text.contains(text))
        );
        assert!(
            !list
                .iter()
                .any(|r| r.actor == "child" && r.text.contains(text))
        );
    }
    assert!(
        list.iter()
            .any(|r| r.actor == "child" && r.kind == "command" && r.text.contains("Still active"))
    );
    let last = list
        .iter()
        .rev()
        .find(|r| r.actor == "child" && r.kind == "subagent")
        .unwrap();
    assert_eq!(last.status, "done · 1.2s");
    assert!(last.live_turn.is_empty());
}

#[tokio::test]
async fn child_controls_require_matching_active_turn_and_direct_input_capability() {
    let repo = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&repo, NativeOperation::Message);
    let (result, events) = wire(&turn, r#"
resume()
reply("turn/start",turn=dict(id="first"))
child("owned","one")
child("direct","two",direct=True)
item("completed","go","agentMessage",text="Ready")
r=expect("turn/steer")
p=r["params"]
assert p["threadId"]=="direct" and p["expectedTurnId"]=="two" and p["input"][0]["text"]=="Review now"
send(id=r["id"],result=dict(turnId="two"))
r=expect("turn/interrupt")
assert r["params"]==dict(threadId="owned",turnId="one")
send(id=r["id"],result={})
send(method="turn/completed",params=dict(threadId="owned",turn=dict(id="one",status="interrupted")))
finish("direct","two")
finish()
"#, true, |s,tx| {
        if matches!(s, Signal::Text(text) if text=="Ready") {
            for (thread, turn, text) in [("owned","one",Some("forbidden")),("direct","old",None),("direct","two",Some("Review now")),("owned","one",None)] {
                tx.send(Control::Child { thread:thread.into(),turn:turn.into(),text:text.map(String::from) }).unwrap();
            }
        }
    }).await;
    result.unwrap();
    let list = rows(&events);
    assert!(
        list.iter()
            .any(|s| s.actor == "direct" && s.live_turn == "two" && s.direct_input)
    );
    assert!(
        list.iter()
            .any(|s| s.actor == "owned" && s.status == "interrupted" && s.live_turn.is_empty())
    );
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s,Signal::Status(m) if m.contains("instruction was not sent")))
            .count(),
        2
    );
}

#[tokio::test]
async fn orphan_read_recovers_only_a_proven_local_child_and_stop_interrupts_entire_tree() {
    let repo = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&repo, NativeOperation::Message);
    let (result, events) = wire(&turn, r#"
resume()
reply("turn/start",turn=dict(id="first"))
for id,cwd in [("foreign","/"),("child",os.getcwd())]:
    send(method="turn/started",params=dict(threadId=id,turn=dict(id="c",rootTurnId="first")))
    r=expect("thread/read")
    assert r["params"]==dict(threadId=id,includeTurns=False)
    item("completed","out","agentMessage",id,"c",text="Early "+id)
    send(id=r["id"],result=dict(thread=dict(id=id,parentThreadId="main",agentNickname="Local",cwd=cwd)))
child("nested","n","child")
approve("hold","nested","n")
for thread,turn in [("main","first"),("child","c"),("nested","n")]:
    r=expect("turn/interrupt")
    assert r["params"]==dict(threadId=thread,turnId=turn)
"#, true, |s,tx| {
        if matches!(s, Signal::Approval(..)) {tx.send(Control::Stop).unwrap()}
    }).await;
    assert!(result.unwrap_err().to_string().contains("stopped"));
    let list = rows(&events);
    assert!(!list.iter().any(|r| r.text.contains("Early foreign")));
    assert!(
        list.iter()
            .any(|r| r.actor == "child" && r.text == "Early child")
    );
    for id in ["child", "nested"] {
        assert!(
            list.iter()
                .any(|r| r.actor == id && r.status == "interrupted" && r.live_turn.is_empty())
        );
    }
    assert!(events.iter().any(|s| matches!(s, Signal::Withdrawn)));
}

fn bounded_goal(max_turns: u32) -> NativeOperation {
    NativeOperation::Goal {
        objective: "Run the checks".into(),
        token_budget: 2500,
        max_turns,
    }
}

fn linked_goal(dir: &tempfile::TempDir, operation: NativeOperation) -> Turn {
    let mut turn = fixture_turn(dir, operation);
    turn.options.fresh_goal = false;
    turn.options.expected_goal = Some(("Run the checks".into(), 2500));
    turn.options.reconcile_goal = true;
    turn
}

#[tokio::test]
async fn unloaded_maintenance_survives_a_retired_model_but_never_an_account_change() {
    let dir = tempfile::tempdir().unwrap();
    let login = |id: &str| {
        let account = json!({
            "userId":"person", "account":{"type":"chatgpt","workspaceName":"Labs"},
            "workspaceRouting":{"chatgptAccountId":id}
        });
        let prelude = HELLO.split_once("reply(\"account/read\"").unwrap().0;
        (
            owner(&account),
            format!("{prelude}reply('account/read',**{account})"),
        )
    };
    let (owner, same) = login("workspace-A");
    let (_, other) = login("workspace-B");
    for (operation, mutation) in [
        (
            NativeOperation::ClearGoal,
            "reply('thread/goal/clear',cleared=True)",
        ),
        (
            NativeOperation::CompleteGoal,
            "reply('thread/goal/set',goal=goal('complete'))",
        ),
    ] {
        let mut turn = linked_goal(&dir, operation);
        turn.model = "retired".into();
        turn.options.account = owner.clone();
        // A model lookup, resume or turn would fail the peer's exact sequence.
        let body = format!("reply('thread/goal/get',goal=goal('paused'))\n{mutation}");
        let (result, events) = exchange(&turn, &same, &body, true, |_, _| {}).await;
        result.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e,Signal::Account(id) if Some(id)==owner.as_ref()))
        );
        let (result, events) = exchange(&turn, &other, "", true, |_, _| {}).await;
        assert!(result.unwrap_err().to_string().contains("account changed"));
        assert!(events.is_empty());
    }
}

#[tokio::test]
async fn start_and_resume_require_the_current_local_checkout_for_all_runtime_roots() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    for new in [false, true] {
        if new {
            turn.session = None;
        }
        let handshake = if new { "thread/start" } else { "thread/resume" };
        for invalid in [
            "",
            "thread['environments']=[]",
            "thread['environments']=[dict(local,environmentId='other')]",
            "thread['environments']=[dict(local,cwd='/elsewhere')]",
            "thread['environments']=[dict(local,runtimeWorkspaceRoots=[cwd,'/elsewhere'])]",
            "thread['environments']=[local,dict(local,environmentId='other')]",
            "roots.append('/elsewhere')",
        ] {
            let finish = if invalid.is_empty() {
                r#"
start=expect("turn/start")
assert start["params"]["environments"]==[local]
send(id=start["id"],result=dict(turn=dict(id="first")))
finish()
"#
            } else {
                ""
            };
            let body = format!(
                r#"
r=expect("{handshake}")
cwd=os.getcwd()
local=dict(environmentId="local",cwd=cwd,runtimeWorkspaceRoots=[cwd])
assert r["params"]["runtimeWorkspaceRoots"]==[cwd]
if r["method"]=="thread/start": assert r["params"]["environments"]==[local]
else: assert "environments" not in r["params"]
roots=[cwd]
thread=dict(id="main",cwd=cwd,environments=[local])
{invalid}
send(id=r["id"],result=dict(thread=thread,runtimeWorkspaceRoots=roots,
    sandbox=dict(type="workspaceWrite",writableRoots=[],networkAccess=False,excludeSlashTmp=True,excludeTmpdirEnvVar=True),
    model="example",modelProvider="openai",reasoningEffort="high",cwd=cwd,approvalPolicy="on-request",approvalsReviewer="user"))
{finish}
"#
            );
            let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
            if invalid.is_empty() {
                result.unwrap();
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("local environment")
                );
                assert!(!events.iter().any(|e| matches!(e, Signal::Session(_))));
            }
        }
    }
}

#[tokio::test]
async fn visual_review_requires_disabled_environments_and_refuses_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    turn.options.read_only = true;
    turn.session = None;
    let image = dir.path().join("view.png");
    fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
    turn.images.push(image);
    let prelude = HELLO
        .split_once("reply(\"thread/start\"")
        .unwrap()
        .0
        .replace(
            "dict(model=\"example\",",
            "dict(model=\"example\",inputModalities=['image'],",
        );
    let setup = r#"
r = expect("thread/start")
p = r["params"]
assert p["sandbox"]=="read-only" and p["approvalPolicy"]=="never" and p["ephemeral"]
assert p["environments"]==[] and p["cwd"]==os.getcwd() and p["runtimeWorkspaceRoots"]==[os.getcwd()]
assert p["config"]["features"]["multi_agent"] is False
assert p["config"]["web_search"]=="disabled" and p["config"]["project_doc_max_bytes"]==0
sandbox=dict(type="readOnly",networkAccess=False)
thread=dict(id="main",environments=[],cwd=os.getcwd())
policy="never"
"#;
    let response = r#"
send(id=r["id"],result=dict(thread=thread,sandbox=sandbox,model="example",
    modelProvider="openai",reasoningEffort="high",cwd=os.getcwd(),approvalPolicy=policy,approvalsReviewer="user"))
"#;
    for mismatch in [
        "policy='on-request'",
        "sandbox['networkAccess']=True",
        "sandbox['type']='workspaceWrite'",
        "del thread['environments']",
        "thread['environments']=[dict(environmentId='local',cwd=os.getcwd(),runtimeWorkspaceRoots=[os.getcwd()])]",
    ] {
        let body = format!("{setup}\n{mismatch}\n{response}");
        let (result, _) = exchange(&turn, &prelude, &body, true, |signal, _| {
            assert!(!matches!(signal, Signal::BeforeSend(..)));
        })
        .await;
        assert!(result.is_err(), "{mismatch}");
    }
    let session = r#"
r = expect("turn/start")
p = r["params"]
assert p["sandboxPolicy"]==sandbox and p["approvalPolicy"]=="never" and p["environments"]==[]
assert p["input"][1]==dict(type="image",url="data:image/png;base64,iVBORw0KGgo=")
send(id=r["id"],result=dict(turn=dict(id="first")))
send(method="thread/started",params=dict(thread=thread))
approve("tool","main","first")
assert read()==dict(id="tool",result=dict(decision="decline"))
send(id="more",method="item/permissions/requestApproval",params=dict(threadId="main",turnId="first"))
assert read()==dict(id="more",result=dict(permissions={},scope="turn"))
item("completed","answer","agentMessage",text="Screen inspected")
finish()
"#;
    let body = format!("{setup}\n{response}\n{session}");
    let (result, events) = exchange(&turn, &prelude, &body, true, |_, _| {}).await;
    result.unwrap();
    assert!(events.iter().any(|e| matches!(e, Signal::Denied)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Text(s) if s=="Screen inspected"))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Approval(..) | Signal::Steerable))
    );
}

#[tokio::test]
async fn contradictory_child_metadata_revokes_nested_permissions_and_late_activity() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Message);
    let (result, events) = wire(
        &turn,
        r#"
resume()
reply("turn/start",turn=dict(id="first"))
cwd=os.getcwd()
local=dict(environmentId="local",cwd=cwd,runtimeWorkspaceRoots=[cwd])
def childmeta(id,parent,scope):
    send(method="thread/started",params=dict(thread=dict(id=id,cwd=cwd,parentThreadId=parent,
        environments=[scope],modelProvider="openai",canAcceptDirectInput=True)))
for id,parent in [("child","main"), ("nested","child")]:
    childmeta(id,parent,local)
    begin(id,"step")
approve(40,"child","step",environmentId="remote")
assert read()==dict(id=40,result=dict(decision="decline"))
approve(41,"nested","step",runtimeWorkspaceRoots=["/other"])
assert read()==dict(id=41,result=dict(decision="decline"))
approve(44,"main","first",environmentId="local")
assert read()==dict(id=44,result=dict(decision="accept"))
approve(42,"nested","step",command="withdraw")
childmeta("child","main",dict(local,environmentId="remote"))
childmeta("child","main",local)
for id in ["child","nested"]:
    item("completed","cmd","commandExecution",id,"step",command="HIDDEN")
for id,turn in [("main","first"),("child","step"),("nested","step")]:
    assert expect("turn/interrupt")["params"]==dict(threadId=id,turnId=turn)
"#,
        true,
        |s, tx| {
            if let Signal::Approval(key, message) = s
                && !message.contains("withdraw")
            {
                tx.send(Control::Decide(key.clone(), true)).unwrap();
            }
        },
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("conflicting subagent")
    );
    assert!(!format!("{events:?}").contains("HIDDEN"));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::Approval(..)))
            .count(),
        2
    );
    assert!(events.iter().any(|e| matches!(e, Signal::Withdrawn)));
}

#[tokio::test]
async fn delayed_contradictory_thread_read_pauses_native_goal_and_interrupts_admitted_branch() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(3));
    for ticket in [false, true] {
        let ask = if ticket {
            r#"approve(72,"child","step")"#
        } else {
            ""
        };
        let script = format!(
            r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
# An unrelated, never-admitted thread is ignored.
send(method="turn/started",params=dict(threadId="foreign",turn=dict(id="unknown",rootTurnId="first")))
reply("thread/read",thread=dict(id="foreign",parentThreadId="main",cwd="/other"))
# Child starts before its parent's spawn result. The metadata read is
# still outstanding when the completed spawn admits a live child.
send(method="turn/started",params=dict(threadId="child",turn=dict(id="step",rootTurnId="first")))
r=expect("thread/read")
assert r["params"]==dict(threadId="child",includeTurns=False)
item("completed","spawn","collabAgentToolCall",senderThreadId="main",receiverThreadIds=["child"],
    tool="spawnAgent",prompt="Review tests",status="completed")
child("nested","task","child")
{ask}
send(id=r["id"],result=dict(thread=dict(id="child",parentThreadId="main",cwd="/other")))
assert expect("thread/goal/set")["params"]==dict(threadId="main",origin="automatic",status="paused")
for id,step in [("main","first"),("child","step"),("nested","task")]:
    assert expect("turn/interrupt")["params"]==dict(threadId=id,turnId=step)
"#
        );
        let (result, events) = wire(&turn, &script, true, |_, _| {}).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("conflicting subagent")
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Signal::GoalTurn))
                .count(),
            1
        );
        assert_eq!(
            events.iter().any(|e| matches!(e, Signal::Approval(..))),
            ticket
        );
        assert_eq!(
            events.iter().any(|e| matches!(e, Signal::Withdrawn)),
            ticket
        );
        let list = rows(&events);
        assert!(!list.iter().any(|row| row.actor == "foreign"));
        for id in ["child", "nested"] {
            assert!(list.iter().any(|row| row.actor == id
                && row.status == "interrupted"
                && row.live_turn.is_empty()));
        }
    }
}

#[tokio::test]
async fn every_native_operation_verifies_the_binding_before_touching_an_unloaded_goal() {
    let dir = tempfile::tempdir().unwrap();
    for operation in [
        bounded_goal(2),
        NativeOperation::ClearGoal,
        NativeOperation::CompleteGoal,
        NativeOperation::Message,
        NativeOperation::Compact,
    ] {
        let mut turn = linked_goal(&dir, operation);
        for saved in [
            "goal(objective='FOREIGN')",
            "dict(goal(),tokenBudget=3500)",
            "dict(goal(),threadId='other')",
        ] {
            // wire() requires EOF with no more requests after this read.
            let (result, events) = wire(
                &turn,
                &format!("reply('thread/goal/get',goal={saved})"),
                true,
                |_, _| {},
            )
            .await;
            let error = result.unwrap_err();
            assert!(error.to_string().contains("goal"));
            assert!(!format!("{error:#}{events:?}").contains("FOREIGN"));
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, Signal::Goal { .. } | Signal::Session(_)))
            );
        }
        turn.options.expected_goal = None;
        let (result, _) = wire(
            &turn,
            "reply('thread/goal/get',goal=goal())",
            true,
            |_, _| {},
        )
        .await;
        assert!(result.is_err());
    }

    // Even a completed goal may only be replaced if we can identify it.
    let mut fresh = fixture_turn(&dir, bounded_goal(2));
    let script = "reply('thread/goal/get',goal=goal('complete'))";
    assert!(wire(&fresh, script, true, |_, _| {}).await.0.is_err());
    fresh.options.expected_goal = Some(("Run the checks".into(), 5000));
    assert!(wire(&fresh, script, true, |_, _| {}).await.0.is_err());
    fresh.options.expected_goal = Some(("Run the checks".into(), 2500));
    assert!(
        wire(
            &fresh,
            "reply('thread/goal/get',goal=goal())",
            true,
            |_, _| {}
        )
        .await
        .0
        .is_err()
    );
}

#[tokio::test]
async fn interrupted_goal_changes_reconcile_without_replaying_or_replacing_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = linked_goal(&dir, NativeOperation::ClearGoal);
    let no_goal = "reply('thread/goal/get',goal=None)";
    // No dispatch receipt is necessary for an already-applied mutation.
    let (result, events) = wire(&turn, no_goal, false, |_, _| {}).await;
    result.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Session(_) | Signal::PreviousGoal))
    );
    turn.options.previous_goal = Some(("Earlier".into(), 2500));
    let old = "reply('thread/goal/get',goal=goal('complete',500,3,'Earlier'))";
    let (result, events) = wire(&turn, old, false, |_, _| {}).await;
    result.unwrap();
    assert!(events.iter().any(|e| matches!(e, Signal::PreviousGoal)));
    turn.options.previous_goal = Some(("Earlier".into(), 2501));
    assert!(wire(&turn, old, false, |_, _| {}).await.0.is_err());
    // The following tests concern the new goal after the old slot retired.
    turn.options.previous_goal = None;

    for operation in [NativeOperation::CompleteGoal, bounded_goal(2)] {
        let turn = linked_goal(&dir, operation);
        assert!(wire(&turn, no_goal, true, |_, _| {}).await.0.is_err());
        let (result, events) = wire(
            &turn,
            "reply('thread/goal/get',goal=goal('complete',700,6))",
            false,
            |_, _| {},
        )
        .await;
        result.unwrap();
        assert!(events.iter().any(
            |e| matches!(e, Signal::Goal {status,tokens:700,seconds:6} if status=="complete")
        ));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Session(_) | Signal::GoalTurn))
        );
    }

    let (result, _) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("paused"))
reply("thread/goal/clear",cleared=False)
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("confirm clearing"));
    turn.options.operation = NativeOperation::CompleteGoal;
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal())
reply("thread/goal/set",goal=goal("complete",objective="other"))
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.is_err());
    assert!(!events.iter().any(|e| matches!(e, Signal::Goal { .. })));
}

#[tokio::test]
async fn saved_goal_versions_prevent_mutating_a_replaced_or_regressed_goal_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    for operation in [NativeOperation::ClearGoal, NativeOperation::CompleteGoal] {
        let mut turn = linked_goal(&dir, operation);
        turn.options.expected_version = Some(GoalVersion {
            created: Some(50),
            updated: Some(70),
            tokens: 650,
            seconds: 10,
        });
        for change in [
            "createdAt=55",
            "createdAt=None",
            "updatedAt=69",
            "updatedAt=None",
            "tokensUsed=649",
            "timeUsedSeconds=9",
        ] {
            // Same objective and budget in every reply. Only the generation
            // and monotonic usage markers distinguish this saved snapshot.
            let script = format!(
                r#"
saved=dict(goal("active",650,10),createdAt=50,updatedAt=70)
reply("thread/goal/get",goal=dict(saved,{change}))
"#
            );
            // The peer demands EOF after get. Even a pause would fail.
            let (result, events) = wire(&turn, &script, true, |_, _| {}).await;
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("saved Codex goal changed")
            );
            assert!(!events.iter().any(|e| matches!(
                e,
                Signal::Session(_) | Signal::Goal { .. } | Signal::GoalVersion(..)
            )));
        }
    }
}

#[tokio::test]
async fn ordinary_resume_pauses_only_the_saved_goal_and_dispatches_one_new_message() {
    let dir = tempfile::tempdir().unwrap();
    let turn = linked_goal(&dir, NativeOperation::Message);
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal(tokens=500))
pause=expect("thread/goal/set")
assert pause["params"]==dict(threadId="main",origin="automatic",status="paused")
send(id=pause["id"],result=dict(goal=goal("paused",500,2)))
resume()
reply("thread/goal/get",goal=goal("paused",500,2))
r=expect("turn/start")
assert r["params"]["input"][0]["text"]=="New instruction"
send(id=r["id"],result=dict(turn=dict(id="first")))
finish()
"#,
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Goal {status,tokens:500,seconds:2} if status=="paused"))
    );
    assert!(!events.iter().any(|e| matches!(e, Signal::GoalTurn)));

    for script in [
        "reply('thread/goal/get',goal=goal())\nreply('thread/goal/set',goal=dict(goal('paused'),tokenBudget=2600))",
        "reply('thread/goal/get',goal=goal('paused'))\nresume()\nreply('thread/goal/get',goal=goal())",
        "reply('thread/goal/get',goal=goal('paused'))\nresume()\nreply('thread/goal/get',goal=None)",
    ] {
        assert!(wire(&turn, script, true, |_, _| {}).await.0.is_err());
    }
}

#[tokio::test]
async fn failed_or_changed_activation_never_sends_a_blind_cleanup_pause() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(3));
    for script in [
        "reply('thread/goal/get',goal=goal('complete'))",
        "reply('thread/goal/get',goal=None)\nr=expect('thread/goal/set')\nsend(id=r['id'],error=dict(code=-32602))",
        "reply('thread/goal/get',goal=None)\nreply('thread/goal/set',goal=dict(goal(),tokenBudget=None))",
        "activate()\nevent('thread/goal/updated',turn=None,goal=goal(objective='other'))",
        "activate()\nevent('thread/goal/cleared',turn=None)",
        "activate()\nsend(method='account/updated',params=dict(authMode=None))",
    ] {
        let body = format!("reply('thread/goal/get',goal=None)\nresume()\n{script}");
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        assert!(result.is_err());
        assert!(!events.iter().any(|e| matches!(e, Signal::GoalTurn)));
    }
    let (result, _) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
reply("thread/goal/get",goal=None)
"#,
        false,
        |_, _| {},
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Stopped before sending")
    );
}

#[tokio::test]
async fn native_goal_steering_binds_each_click_and_receipt_to_one_turn() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(2));
    let sent_in_gap = std::sync::atomic::AtomicBool::new(false);
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
activate()
def steer(turn):
    r=expect("turn/steer")
    p=r["params"]
    assert p["threadId"]=="main" and p["expectedTurnId"]==turn, r
    assert p["input"]==[dict(type="text",text="Inspect "+turn,text_elements=[])], r
    assert p["clientUserMessageId"], r
    return r
begin("main","first")
begin("main","first")
first=steer("first")
finish()
finish()
begin("main","second")
reply("thread/goal/set",goal=goal("paused",1,1))
second=steer("second")
assert first["params"]["clientUserMessageId"]!=second["params"]["clientUserMessageId"]
# An old response is legitimate for its own request. A mismatched turn
# on the current request is not, and duplicate receipts cannot repair it.
send(id=first["id"],result=dict(turnId="first"))
send(id=second["id"],result=dict(turnId="first"))
send(id=second["id"],result=dict(turnId="second"))
finish(turn="second")
"#,
        true,
        |s, tx| {
            let stale = || Control::SteerGoal {
                turn: "first".into(),
                text: "Stale click".into(),
            };
            match s {
                Signal::GoalSteerable(id) => {
                    if id == "second" {
                        tx.send(stale()).unwrap();
                    }
                    tx.send(Control::SteerGoal {
                        turn: id.clone(),
                        text: format!("Inspect {id}"),
                    })
                    .unwrap();
                }
                Signal::SteeringClosed
                    if !sent_in_gap.swap(true, std::sync::atomic::Ordering::Relaxed) =>
                {
                    tx.send(stale()).unwrap();
                }
                _ => {}
            }
        },
    )
    .await;
    result.unwrap();
    let receipts: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::GoalSteerable(id) => Some(id.as_str()),
            Signal::SteeringClosed => Some("closed"),
            Signal::Steerable => panic!("a goal cannot use turn-agnostic steering"),
            Signal::Status(text) if text.contains("Steering") || text.contains("not sent") => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        receipts,
        [
            "first",
            "closed",
            "No matching goal turn. The instruction was not sent.",
            "second",
            "No matching goal turn. The instruction was not sent.",
            "Steering delivered",
            "Steering declined or stale. Send a new follow-up.",
            "closed",
        ]
    );
}

#[tokio::test]
async fn native_goal_steering_closes_and_reports_missing_receipts_on_stop() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(0));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
assert expect("turn/steer")["params"]["expectedTurnId"]=="first"
assert expect("thread/goal/set")["params"]["status"]=="paused"
assert expect("turn/interrupt")["params"]==dict(threadId="main",turnId="first")
"#,
        true,
        |s, tx| {
            if let Signal::GoalSteerable(id) = s {
                tx.send(Control::SteerGoal {
                    turn: id.clone(),
                    text: "Inspect this turn".into(),
                })
                .unwrap();
                tx.send(Control::Stop).unwrap();
            }
        },
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("Codex stopped"));
    assert!(events.iter().any(|e| matches!(e, Signal::SteeringClosed)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Status(s) if s=="Steering delivery not confirmed"))
    );
}

#[tokio::test]
async fn stale_native_goal_is_paused_before_resume_and_never_uses_turn_start() {
    let dir = tempfile::tempdir().unwrap();
    let turn = linked_goal(&dir, bounded_goal(2));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal())
r=expect("thread/goal/set")
assert r["params"]==dict(threadId="main",origin="automatic",status="paused")
send(id=r["id"],result=dict(goal=goal("paused")))
resume()
activate(goal("paused"),fresh=False)
event("thread/goal/updated",turn=None,goal=goal())
begin("main","first")
begin("main","first")
item("completed","output","agentMessage",text="Started checks")
event("thread/goal/updated",goal=goal(tokens=500,seconds=4))
event("thread/goal/updated",goal=goal(tokens=500,seconds=4))
event("thread/goal/updated",goal=goal(tokens=100,seconds=2))
finish()
finish()
begin("main","second")
r=expect("thread/goal/set")
assert r["params"]==dict(threadId="main",origin="automatic",status="paused")
send(id=r["id"],result=dict(goal=goal("paused",tokens=520,seconds=5)))
item("completed","output","agentMessage",turn="first",text="STALE")
item("completed","output","agentMessage",turn="second",text="Checks finished")
finish(turn="second")
"#,
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::GoalTurn))
            .count(),
        2
    );
    let status: Vec<_> = events
        .iter()
        .filter_map(|s| {
            if let Signal::Goal {
                status,
                tokens,
                seconds,
            } = s
            {
                Some((status.as_str(), *tokens, *seconds))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        status,
        [
            ("paused", 0, 0),
            ("active", 0, 0),
            ("active", 500, 4),
            ("paused", 520, 5)
        ]
    );
    let text: Vec<_> = events
        .iter()
        .filter_map(|s| {
            if let Signal::Text(text) = s {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(text, ["Started checks", "Checks finished"]);
}

#[tokio::test]
async fn replacement_requires_a_receipt_and_a_confirmed_empty_slot_after_clearing() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, bounded_goal(2));
    turn.options.expected_goal = Some(("Older outcome".into(), 2500));
    let setup = r#"
prior=goal("complete",2200,19,"Older outcome")
reply("thread/goal/get",goal=prior)
resume()
reply("thread/goal/get",goal=prior)
"#;
    let (result, _) = wire(&turn, setup, false, |_, _| {}).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Stopped before sending")
    );
    for after_checkpoint in [
        "reply('thread/goal/get',goal=goal('complete',500))",
        "reply('thread/goal/get',goal=prior)\nreply('thread/goal/clear',cleared=False)",
        "reply('thread/goal/get',goal=prior)\nreply('thread/goal/clear',cleared=True)\nreply('thread/goal/get',goal=goal())",
    ] {
        let body = format!("{setup}\n{after_checkpoint}");
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        assert!(result.is_err());
        assert!(!events.iter().any(|e| matches!(e, Signal::GoalTurn)));
    }
}

#[tokio::test]
async fn provider_completion_stops_native_goal_and_previous_completion_allows_a_new_objective() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, bounded_goal(3));
    turn.options.expected_goal = Some(("Older outcome".into(), 2500));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("complete",2200,19,"Older outcome"))
resume()
activate(goal("complete",2200,19,"Older outcome"))
begin("main","first")
event("thread/goal/updated",thread="foreign",goal=goal("complete",tokens=2000))
event("thread/goal/updated",turn="earlier",goal=goal("complete",tokens=2000))
item("completed","msg","agentMessage",text="Checks passed")
event("thread/goal/updated",goal=goal("complete",tokens=500,seconds=7))
finish()
"#,
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::GoalTurn))
            .count(),
        1
    );
    assert!(
        events.iter().any(
            |s| matches!(s, Signal::Goal { status,tokens:500,seconds:7 } if status=="complete")
        )
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Goal { tokens: 2000, .. }))
    );
}

#[tokio::test]
async fn repeated_native_goal_result_stops_without_another_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(5));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
activate()
for n in ["one","two"]:
    begin("main",n)
    item("completed","output","agentMessage",turn=n,text="Still trying")
    finish(turn=n)
r=expect("thread/goal/set")
assert r["params"]["status"]=="paused"
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("repeated"));
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::GoalTurn))
            .count(),
        2
    );
}

#[tokio::test]
async fn goal_denial_stops_work_and_user_can_explicitly_complete_or_clear() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, bounded_goal(5));
    let (result, _) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
approve("approval","main","first")
assert read()==dict(id="approval",result=dict(decision="decline"))
assert expect("thread/goal/set")["params"]["status"]=="paused"
assert expect("turn/interrupt")["params"]==dict(threadId="main",turnId="first")
"#,
        true,
        |signal, tx| {
            if let Signal::Approval(key, _) = signal {
                tx.send(Control::Decide(key.clone(), false)).unwrap()
            }
        },
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("denied"));
    turn.options.operation = NativeOperation::CompleteGoal;
    turn.options.fresh_goal = false;
    turn.options.expected_goal = Some(("Run the checks".into(), 2500));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("paused"))
r=expect("thread/goal/set")
assert r["params"]==dict(threadId="main",status="complete",origin="user")
send(id=r["id"],result=dict(goal=goal("complete",123,5)))
"#,
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    assert!(
        events
            .iter()
            .any(|s| matches!(s,Signal::Goal {status,tokens:123,seconds:5} if status=="complete"))
    );
    turn.options.operation = NativeOperation::ClearGoal;
    wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("complete",123,5))
r=expect("thread/goal/clear")
assert r["params"]==dict(threadId="main",origin="user")
send(id=r["id"],result=dict(cleared=True))
"#,
        true,
        |_, _| {},
    )
    .await
    .0
    .unwrap();
}

#[tokio::test]
async fn compaction_is_a_distinct_provider_operation_and_ignores_resume_replay() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Compact);
    let (result, events) = wire(&turn,r#"
resume()
r=expect("thread/compact/start")
assert r["params"]==dict(threadId="main")
event("thread/tokenUsage/updated",turn="old",tokenUsage=dict(total=dict(totalTokens=800000)))
send(id=r["id"],result={})
begin("main","first")
item("started","compact","contextCompaction")
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=800100),last=dict(totalTokens=2000),modelContextWindow=128000))
item("completed","compact","contextCompaction")
item("completed","compact","contextCompaction")
event("thread/compacted")
finish()
"#, true, |_,_|{}).await;
    result.unwrap();
    let measurements: Vec<_> = events
        .iter()
        .filter_map(|s| {
            if let Signal::Usage(u) = s {
                Some((u.total, u.compactions, u.context_used))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        measurements,
        [
            (Some(800100), Some(0), Some(2000)),
            // A post-compaction request has not yet established a fresh gauge.
            (Some(800100), Some(1), None)
        ]
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Steerable | Signal::Text(_)))
    );
}

#[tokio::test]
async fn unacknowledged_checkpoint_never_dispatches_and_reconciliation_never_replays_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    let (result, _) = wire(&turn, "resume()", false, |_, _| {}).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Stopped before sending")
    );
    let previous = Uuid::new_v4();
    let next = turn.options.dispatch_id.unwrap();
    turn.options.reconcile_dispatch = Some(previous);
    let (result, events) = wire(
        &turn,
        &format!(
            r#"
resume()
r=expect("thread/turns/list")
assert r["params"]["itemsView"]=="full" and r["params"]["threadId"]=="main"
send(id=r["id"],result=dict(data=[dict(id="old",status="interrupted",items=[
    dict(type="userMessage",clientId="{previous}",content=[dict(type="text",text="DO NOT REPLAY")]),
    dict(type="commandExecution",command="DO NOT RUN")])]))
r=expect("turn/start")
assert r["params"]["clientUserMessageId"]=="{next}"
assert r["params"]["input"]==[dict(type="text",text="New instruction",text_elements=[])]
send(id=r["id"],result=dict(turn=dict(id="first")))
finish()
"#
        ),
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    assert!(
        events
            .iter()
            .any(|s| matches!(s,Signal::Status(s) if s.contains("interrupted")))
    );
    assert!(!format!("{events:?}").contains("DO NOT"));
    let (result, _) = wire(
        &turn,
        r#"
resume()
reply("thread/turns/list", data=[dict(id="old",status="inProgress",items=[])])
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("unsettled"));
    turn.options.dispatch_id = Some(previous);
    let (result, _) = wire(&turn, "", true, |_, _| {}).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("may already have run")
    );
}

#[tokio::test]
async fn trusted_external_skill_exact_provider_identity_and_single_use_mcp_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    let skill = tempfile::tempdir().unwrap();
    let path = skill.path().join("SKILL.md");
    fs::write(
        &path,
        "---\nname: inspect\ndescription: Check a fixture\n---\nCheck it.",
    )
    .unwrap();
    turn.options.skill = Some(("inspect".into(), path.clone()));
    turn.options.mcp = Some(("local".into(), "check".into()));
    let (result,events)=wire(&turn,r#"
r=expect("skills/extraRoots/set")
roots=r["params"]["extraRoots"]
assert len(roots)==1
path=Path(roots[0])/"SKILL.md"
assert path.is_file()
send(id=r["id"],result={})
r=expect("skills/list")
assert r["params"]["cwds"]==[os.getcwd()]
send(id=r["id"],result=dict(data=[dict(cwd=os.getcwd(),skills=[dict(name="inspect",path=str(path),enabled=True,scope="user")],errors=[])]))
resume()
r=expect("mcpServerStatus/list")
assert r["params"]==dict(threadId="main", serverName="local", detail="toolsAndAuthOnly")
send(id=r["id"],result=dict(data=[dict(name="local",runtimeStatus="connected",tools=dict(check=dict(name="check")))]))
r=expect("turn/start")
assert r["params"]["input"][1]==dict(type="skill",name="inspect",path=str(path))
send(id=r["id"],result=dict(turn=dict(id="first")))
def prompt(id,tool="check",mode="form",properties=None,server="local"):
    params=dict(threadId="main",turnId="first",serverName=server,mode=mode,message="HIDDEN",
        requestedSchema=dict(type="object",properties=properties or {}),
        _meta=dict(codex_approval_kind="mcp_tool_call",tool_name=tool,persist="always",tool_params=dict(secret="HIDDEN")))
    send(id=id,method="mcpServer/elicitation/request",params=params)
    return read()["result"]
for response in [prompt(1,tool="other"),prompt(2,mode="url"),prompt(3,properties=dict(secret=dict(type="string"))),prompt(4,server="untrusted")]:
    assert response==dict(action="decline",content=None,_meta=None)
assert prompt(5)==dict(action="accept",content={},_meta=None)
assert prompt(6)==dict(action="decline",content=None,_meta=None)
item("started","call","mcpToolCall",server="local",tool="check",status="inProgress")
event("item/mcpToolCall/progress",itemId="call",message="Checking")
item("completed","call","mcpToolCall",server="local",tool="check",status="failed",error=dict(message="HIDDEN"))
finish()
"#, true, |signal,tx| {
        if let Signal::Approval(key, text) = signal {
            assert!(text.contains("local") && text.contains("check"));
            tx.send(Control::Decide(key.clone(),true)).unwrap()
        }
    }).await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Approval(..)))
            .count(),
        1
    );
    assert!(!format!("{events:?}").contains("HIDDEN"));
    assert!(
        rows(&events).iter().any(|r| r.kind == "tool"
            && r.status == "failed"
            && r.text.contains("Tool call failed"))
    );
    turn.options.mcp = None;
    for (response, cause) in [
        (
            "skills=[dict(skill,path='/different/SKILL.md')]",
            "identity",
        ),
        ("skills=[dict(skill,scope='repo')]", "identity"),
        ("skills=[dict(skill,pluginId='other')]", "identity"),
        ("skills=[dict(skill,enabled=False)]", "disabled"),
        ("skills=[skill,dict(skill,name='other')]", "isolate"),
        (
            "skills=[],errors=[dict(path=os.getcwd(),message='HIDDEN')]",
            "configuration",
        ),
        (
            "skills=[],errors=[dict(path=path,message='HIDDEN')]",
            "SKILL.md",
        ),
    ] {
        let body = format!(
            r#"
r=expect("skills/extraRoots/set")
path=str(Path(r["params"]["extraRoots"][0])/"SKILL.md")
send(id=r["id"],result={{}})
skill=dict(name="inspect",path=path,enabled=True,scope="user")
reply("skills/list",data=[dict(cwd=os.getcwd(),{response})])
"#
        );
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        let error = result.unwrap_err();
        assert!(error.to_string().contains(cause), "{error}");
        assert!(!format!("{error:#}{events:?}").contains("HIDDEN"));
    }
}

#[tokio::test]
async fn unavailable_mcp_server_or_tool_stops_before_prompt_and_approval_can_be_denied() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    turn.options.mcp = Some(("local".into(), "check".into()));
    for server in [
        "dict(name='local',runtimeStatus='failed',toolsError='HIDDEN')",
        "dict(name='local',runtimeStatus='connected',tools=dict(other=dict(name='other')))",
        "dict(name='other',runtimeStatus='connected',tools=dict(check=dict(name='check')))",
        "dict(name='local',runtimeStatus='connected',tools=dict(check=dict(name='check'),unexpected=dict(name='unexpected')))",
        "dict(name='local',runtimeStatus='connected',httpOrigin='https://invalid',tools=dict(check=dict(name='check')))",
    ] {
        let (result, events) = wire(
            &turn,
            &format!("resume()\nreply('mcpServerStatus/list',data=[{server}])"),
            true,
            |_, _| {},
        )
        .await;
        assert!(result.unwrap_err().to_string().contains("unavailable"));
        assert!(!format!("{events:?}").contains("HIDDEN"));
    }
    let (result,events)=wire(&turn,r#"
resume()
reply("mcpServerStatus/list",data=[dict(name="local",runtimeStatus="connected",tools=dict(check=dict(name="check")))])
reply("turn/start",turn=dict(id="first"))
send(id="check",method="mcpServer/elicitation/request",params=dict(threadId="main",turnId="first",serverName="local",
    mode="form",requestedSchema=dict(type="object",properties={}),_meta=dict(codex_approval_kind="mcp_tool_call",tool_name="check")))
assert read()==dict(id="check",result=dict(action="decline",content=None,_meta=None))
finish()
"#,true,|signal,tx| {
        if let Signal::Approval(key, _) = signal {tx.send(Control::Decide(key.clone(),false)).unwrap()}
    }).await;
    result.unwrap();
    assert!(events.iter().any(|e| matches!(e, Signal::Denied)));
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Approval(..)))
            .count(),
        1
    );
}

#[tokio::test]
async fn stopping_mcp_preflight_or_an_open_approval_never_accepts_or_replays_a_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    turn.options.mcp = Some(("local".into(), "check".into()));

    // Wait until the peer has actually read the status request. It will
    // never answer. Stop must release the pipe without a dispatch receipt.
    let (progress, mut started) = mpsc::unbounded_channel();
    let stalled = wire(
        &turn,
        r#"
resume()
expect("mcpServerStatus/list")
Path("waiting").touch()
"#,
        true,
        |s, tx| {
            assert!(!matches!(s, Signal::BeforeSend(..)));
            if matches!(s,Signal::Status(label) if label.starts_with("Checking MCP")) {
                progress.send(tx.clone()).unwrap();
            }
        },
    );
    let stop = async {
        let control = started.recv().await.unwrap();
        while !dir.path().join("waiting").is_file() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        control.send(Control::Stop).unwrap();
    };
    let ((result, events), stopped) = tokio::join!(stalled, timeout(Duration::from_secs(5), stop));
    stopped.expect("MCP peer never reached status discovery");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Stopped before sending")
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Approval(..) | Signal::Session(_)))
    );

    let (result,events) = wire(&turn,r#"
resume()
reply("mcpServerStatus/list",data=[dict(name="local",runtimeStatus="connected",tools=dict(check=dict(name="check")))])
reply("turn/start",turn=dict(id="first"))
send(id="check",method="mcpServer/elicitation/request",params=dict(threadId="main",turnId="first",serverName="local",
    mode="form",requestedSchema=dict(type="object",properties={}),_meta=dict(codex_approval_kind="mcp_tool_call",tool_name="check")))
r=expect("turn/interrupt")
assert r["params"]==dict(threadId="main",turnId="first")
"#,true,|s,tx| {
        if let Signal::Approval(key,_) = s {
            tx.send(Control::Stop).unwrap();
            tx.send(Control::Decide(key.clone(),true)).unwrap();
        }
    }).await;
    assert!(result.unwrap_err().to_string().contains("stopped"));
    assert!(events.iter().any(|s| matches!(s, Signal::Withdrawn)));
    assert!(
        matches!(events.iter().rev().find(|s|matches!(s,Signal::Tickets(_))),
        Some(Signal::Tickets(items)) if items.is_empty())
    );
}

#[tokio::test]
async fn refusals_and_withdrawals_disarm_automatic_work_even_when_the_turn_succeeds() {
    let events = play(
        r#"
approve(50,"main","first",cwd="/")
assert read()["result"]["decision"]=="decline"
approve(51,"main","first",command="withdraw")
event("serverRequest/resolved",requestId=51)
item("completed","cmd","commandExecution",status="declined")
item("completed","cmd","commandExecution",status="declined")
item("completed","other","commandExecution",turn="earlier",status="declined")
item("completed","answer","agentMessage",phase="final_answer",text="MARK_EVIDENCE: unexpected")
"#,
    )
    .await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::Denied))
            .count(),
        3
    );

    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(2));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
item("completed","cmd","commandExecution",status="declined")
assert expect("thread/goal/set")["params"]["status"]=="paused"
assert expect("turn/interrupt")["params"]["turnId"]=="first"
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("declined"));
    assert!(events.iter().any(|e| matches!(e, Signal::Denied)));
}

#[tokio::test]
async fn provider_retry_is_observed_and_terminal_throttling_never_restarts_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Message);
    let (result, events) = wire(
        &turn,
        r#"
resume()
reply("turn/start",turn=dict(id="first"))
item("completed","cmd","commandExecution",command="write once",exitCode=0,status="completed")
error=dict(codexErrorInfo="rateLimitExceeded",message="HIDDEN")
event("error",error=error,willRetry=True)
event("error",error=error,willRetry=False)
assert expect("turn/interrupt")["params"]==dict(threadId="main",turnId="first")
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("usage limit"));
    assert!(
        events
            .iter()
            .any(|s| matches!(s, Signal::Status(text) if text.contains("Retrying")))
    );
    assert_eq!(
        rows(&events).iter().filter(|s| s.kind == "command").count(),
        1
    );
    assert!(!format!("{events:?}").contains("HIDDEN"));
}

#[tokio::test]
async fn changed_account_and_malformed_stream_fail_without_automatic_resend() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Message);
    for failure in [
        r#"json.dumps(dict(method="account/updated",params=dict(authMode="chatgpt",reason="unknown")))"#,
        r#"json.dumps(dict(method="account/updated",params=dict(authMode=None)))"#,
        r#""malformed""#,
    ] {
        let (result, events) = wire(
            &turn,
            &format!(
                r#"
resume()
reply("turn/start",turn=dict(id="first"))
send(method="account/updated",params=dict(authMode="chatgpt",reason="workspaceRoutingReady"))
item("completed","cmd","commandExecution",command="write once",status="completed")
# The reader closes its pipe on malformed JSON. Put both frames in one
# atomic write so testing late output never races that close.
late=dict(method="item/completed",params=dict(threadId="main",turnId="first",
          item=dict(type="agentMessage",id="answer",text="HIDDEN")))
frames=({failure}+"\n"+json.dumps(late)+"\n").encode()
assert os.write(sys.stdout.fileno(),frames)==len(frames)
assert expect("turn/interrupt")["params"]==dict(threadId="main",turnId="first")
"#
            ),
            true,
            |_, _| {},
        )
        .await;
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("account changed") || error.to_string().contains("JSON")
        );
        assert!(!format!("{events:?}").contains("HIDDEN"));
    }
}

#[tokio::test]
async fn only_completed_root_final_answers_replace_streaming_checklist_reports() {
    let events = play(r#"
item("completed","intro","agentMessage",phase="commentary",text="Running")
item("completed","partial","agentMessage",phase="partial_answer",text="Part way")
item("completed","create","subAgentActivity",agentPath="/worker",agentThreadId="worker",kind="started")
begin("worker","child")
item("completed","out","agentMessage","worker","child",phase="final_answer",text="Child result")
finish("worker","child")
event("item/agentMessage/delta",delta="MARK_EVIDENCE: premature streaming answer",itemId="final")
item("completed","final","agentMessage",phase="final_answer",text="MARK_BLOCKED: denied")
item("completed","final","agentMessage",phase="final_answer",text="Duplicate")
"#).await;
    let answers = events
        .iter()
        .filter_map(|s| match s {
            Signal::Answer(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, ["MARK_BLOCKED: denied"]);
}

#[tokio::test]
async fn final_turn_reserve_deduplicates_requests_and_yields_to_native_accounting() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = linked_goal(&dir, bounded_goal(1));
    turn.options.goal_reserve = 400;
    let (result, events) = wire(
        &turn,
        r#"
previous=goal("paused",1000,2)
reply("thread/goal/get",goal=previous)
resume()
activate(previous,fresh=False)
begin("main","first")
pause=expect("thread/goal/set")
def usage(total, **last):
    event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=total),last=last))
usage(12000,inputTokens=1000,cachedInputTokens=500,outputTokens=200)
usage(12000,inputTokens=1000,cachedInputTokens=500,outputTokens=200)
usage(12000,inputTokens=1000,cachedInputTokens=600,outputTokens=200)
event("thread/goal/updated",goal=goal(tokens=1150,seconds=3))
event("thread/goal/updated",goal=goal(tokens=1150,seconds=3))
send(id=pause["id"],result=dict(goal=goal("paused",1250,4)))
usage(12200,inputTokens=100,cachedInputTokens=50,outputTokens=100)
usage(12000,inputTokens=1000,cachedInputTokens=600,outputTokens=200)
usage(12300,inputTokens=80,outputTokens=20)
usage(12400,inputTokens=80,cachedInputTokens=81,outputTokens=20)
usage(12500,inputTokens=180,cachedInputTokens=80,outputTokens=20)
event("thread/goal/updated",goal=goal("paused",1800,4))
finish()
"#,
        true,
        |_, _| {},
    )
    .await;
    result.unwrap();
    let reserve: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::GoalReserve(total) => Some(*total),
            _ => None,
        })
        .collect();
    assert_eq!(reserve, [1100, 1000, 850, 750, 900, 400]);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Goal {status,tokens:1800, ..} if status=="paused"))
    );
}

#[tokio::test]
async fn native_budget_includes_saved_reserve_before_activation_and_during_each_turn() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = linked_goal(&dir, bounded_goal(2));
    turn.options.goal_reserve = 400;
    let (result, _) = wire(
        &turn,
        "reply('thread/goal/get',goal=goal('paused',2100))",
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("token budget"));
    let (result, _) = wire(
        &turn,
        r#"
previous=goal("paused",500)
reply("thread/goal/get",goal=previous)
resume()
activate(previous,fresh=False)
begin("main","first")
event("thread/goal/updated",goal=goal(tokens=2100))
assert expect("thread/goal/set")["params"]["status"]=="paused"
assert expect("turn/interrupt")["params"]["turnId"]=="first"
"#,
        true,
        |_, _| {},
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("token budget"));

    turn.options.operation = bounded_goal(1);
    let (result, events) = wire(&turn, r#"
previous=goal("paused",1000,2)
reply("thread/goal/get",goal=previous)
resume()
activate(previous,fresh=False)
begin("main","first")
reply("thread/goal/set",goal=goal("paused",1100,3))
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=4000),last=dict(inputTokens=2000,cachedInputTokens=1000,outputTokens=100)))
assert expect("turn/interrupt")["params"]["turnId"]=="first"
"#,true,|_,_|{}).await;
    assert!(result.unwrap_err().to_string().contains("token budget"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::GoalReserve(1400)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Signal::Goal {status,tokens:1100, ..} if status=="paused"))
    );
}

#[tokio::test]
async fn a_resumed_native_goal_must_keep_its_creation_time_and_charged_usage() {
    let dir = tempfile::tempdir().unwrap();
    let turn = linked_goal(&dir, bounded_goal(1));
    for changed in [
        "dict(previous,status='active',createdAt=9)",
        "dict(previous,status='active',tokensUsed=0)",
    ] {
        let body = format!(
            r#"
previous=dict(goal("paused",500),createdAt=5)
reply("thread/goal/get",goal=previous)
resume()
reply("thread/goal/get",goal=previous)
reply("thread/goal/set",goal={changed})
"#
        );
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        assert!(result.unwrap_err().to_string().contains("reset its usage"));
        assert!(!events.iter().any(|e| matches!(e, Signal::GoalTurn)));
    }
}

#[tokio::test]
async fn last_goal_turn_disarms_continuation_without_fabricating_usage_or_premature_pause() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(1));
    let (result,events) = wire(&turn, r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
r=expect("thread/goal/set")
send(id=r["id"],result=dict(goal=goal("paused",0,1)))
u=dict(total=dict(totalTokens=45000),last=dict(inputTokens=4200,cachedInputTokens=3000,outputTokens=500))
event("thread/tokenUsage/updated",tokenUsage=u)
event("thread/tokenUsage/updated",tokenUsage=u)
event("thread/tokenUsage/updated",turn="old",tokenUsage=dict(total=dict(totalTokens=55000),last=dict(inputTokens=2000,cachedInputTokens=0,outputTokens=10)))
item("completed","output","agentMessage",text="Completed last authorized turn")
finish()
"#, true, |_,_|{}).await;
    result.unwrap();
    let paused = events
        .iter()
        .position(|s| matches!(s, Signal::Goal{status, tokens:0,seconds:1} if status=="paused"))
        .unwrap();
    assert!(
        events[..paused]
            .iter()
            .any(|s| matches!(s, Signal::Text(text) if text=="Completed last authorized turn"))
    );
    let (result,_) = wire(&turn,r#"
reply("thread/goal/get",goal=None)
resume()
activate()
begin("main","first")
reply("thread/goal/set",goal=goal("paused",0,1))
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=45000),last=dict(inputTokens=4000,cachedInputTokens=2000,outputTokens=600)))
assert expect("turn/interrupt")["params"]==dict(threadId="main",turnId="first")
"#,true,|_,_|{}).await;
    assert!(result.unwrap_err().to_string().contains("token budget"));
}

#[tokio::test]
async fn nested_child_finishing_before_its_parent_arrives_retains_only_confirmed_results() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, NativeOperation::Message);
    let (result,events)=wire(&turn,r#"
resume()
reply("turn/start",turn=dict(id="first"))
child("nested","step","parent",True)
approve(99,"nested","step")
assert read()["error"]["code"]==-32601
item("completed","output","agentMessage","nested","step",text="Earlier result")
send(method="turn/completed",params=dict(threadId="nested",turn=dict(id="step",status="failed",durationMs=1200,error=dict(message="HIDDEN"))))
item("completed","later","agentMessage","nested","step",text="HIDDEN")
child("parent","active")
item("completed","close","collabAgentToolCall","parent","active",senderThreadId="parent",
    receiverThreadIds=["nested"],tool="closeAgent",status="completed",agentsStates={"nested":{"status":"shutdown"}})
finish("parent","active")
finish()
"#,true,|_,_|{}).await;
    result.unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let list = rows(&events);
    assert!(
        list.iter()
            .any(|r| r.actor == "nested" && r.parent == "parent" && r.text == "Earlier result")
    );
    let end = list
        .iter()
        .rev()
        .find(|r| r.actor == "nested" && r.kind == "subagent")
        .unwrap();
    assert_eq!(end.status, "failed · 1.2s");
    assert!(end.live_turn.is_empty());
    assert!(!events.iter().any(|s| matches!(s, Signal::Approval(..))));
}

#[test]
fn unknown_provider_failures_never_echo_transport_bodies() {
    for error in [
        json!({"code":-32602, "message":"HIDDEN"}),
        json!({"codexErrorInfo":{"unknown":"HIDDEN"}, "message":"HIDDEN"}),
        json!({"message":"HIDDEN","data":{"additionalDetails":"HIDDEN"}}),
    ] {
        let error = provider_error(&error);
        assert!(!format!("{error:#}").contains("HIDDEN"));
    }
}

#[tokio::test]
async fn removing_a_saved_budget_verifies_identity_and_recovers_either_side_of_a_lost_reply() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = linked_goal(
        &dir,
        NativeOperation::Goal {
            objective: "Run the checks".into(),
            token_budget: 0,
            max_turns: 0,
        },
    );
    turn.options.goal_reserve = 3000;
    for (uncertain, saved) in [(false, "2500"), (true, "2500"), (true, "None")] {
        if uncertain {
            turn.options.previous_budget = Some(2500);
            turn.options.expected_goal = Some(("Run the checks".into(), 0));
        }
        let body = format!(
            r#"
previous=dict(goal("budgetLimited" if {saved} else "paused",3000),createdAt=5,tokenBudget={saved})
reply("thread/goal/get",goal=previous)
resume()
reply("thread/goal/get",goal=previous)
r=expect("thread/goal/set")
assert r["params"]==dict(threadId="main",origin="user",status="active",tokenBudget=None),r
active=dict(previous,status="active",tokenBudget=None)
send(id=r["id"],result=dict(goal=active))
begin("main","first")
event("thread/goal/updated",goal=dict(active,status="complete",tokensUsed=600000))
finish()
"#
        );
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        result.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Signal::Goal{status,tokens:600000,..} if status=="complete"))
        );
    }
    for saved in [
        "dict(goal('paused'),tokenBudget=1)",
        "goal('paused', objective='Foreign')",
        "dict(goal('paused'),tokenBudget=0)",
        "{k:v for k,v in goal('paused').items() if k != 'tokenBudget'}",
    ] {
        let body = format!("reply('thread/goal/get',goal={saved})\n");
        let (result, events) = wire(&turn, &body, true, |_, _| {}).await;
        assert!(result.unwrap_err().to_string().contains("budget"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::GoalTurn | Signal::BeforeSend(_)))
        );
    }
}

#[tokio::test]
async fn live_steering_publishes_files_and_images_for_the_root_and_direct_child() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = tempfile::tempdir()?;
    let scope = crate::uploads::Scope::in_root(state.path(), "project", "slug", "conversation")?;
    let picture = dir.path().join("logo.jpg");
    image::RgbImage::new(4, 4).save(&picture)?;
    let notes = dir.path().join("brief.txt");
    fs::write(&notes, "owner brief")?;
    let refs = scope.stage(&[picture, notes])?;
    let mut turn = fixture_turn(&dir, NativeOperation::Message);
    turn.options.uploads = Some(std::sync::Arc::new(scope.clone()));
    let prelude = HELLO
        .split_once("reply(\"thread/start\"")
        .unwrap()
        .0
        .replace(
            "dict(model=\"example\",",
            "dict(model=\"example\",inputModalities=['image'],",
        );
    let (result, _) = exchange(
        &turn,
        &prelude,
        r#"
resume()
reply("turn/start",turn=dict(id="first"))
child("direct","two",direct=True)
item("completed","go","agentMessage",text="Ready")
for who,tid in [("main","first"),("direct","two")]:
    r=expect("turn/steer")
    p=r["params"]
    assert p["threadId"]==who and p["expectedTurnId"]==tid
    text,image=p["input"]
    assert "brief.txt" in text["text"] and "logo.jpg" in text["text"]
    assert image["url"].startswith("data:image/png;base64,iVBORw")
    send(id=r["id"],result=dict(turnId=tid))
finish("direct","two")
finish()
"#,
        true,
        |s, tx| {
            if matches!(s, Signal::Text(text) if text=="Ready") {
                tx.send(Control::Steer(refs.clone())).unwrap();
                tx.send(Control::Child {
                    thread: "direct".into(),
                    turn: "two".into(),
                    text: Some(refs.clone()),
                })
                .unwrap();
            }
        },
    )
    .await;
    result?;
    assert_eq!(scope.published(&refs)?.len(), 2);
    Ok(())
}
