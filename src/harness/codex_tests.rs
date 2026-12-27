//! Offline app-server sessions. A wire peer consumes every client request, including
//! approval replies, and interleaves notifications for independent native threads.
use super::*;
use std::sync::Mutex;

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
def item(phase, id, type, thread="main", turn="first", **data):
    event("item/"+phase, thread, turn, item=dict(id=id, type=type, **data))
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

async fn play(script: &str) -> Vec<Signal> {
    let dir = tempfile::tempdir().unwrap();
    let turn = Turn {
        provider: Provider::Codex,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "Test".into(),
        session: None,
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args(["-I", "-c", &format!("{HELLO}\n{script}\nfinish()")])
        .current_dir(&turn.cwd);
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
    .unwrap();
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
item("completed","childmsg","agentMessage","worker","x",text="Here")
item("completed","end","subAgentActivity",agentPath="/worker",agentThreadId="worker",kind="completed")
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
assert set(request) == {"id","method"}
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
            cumulative: true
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
