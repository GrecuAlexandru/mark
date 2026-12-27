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

async fn play(script: &str) -> Vec<Signal> {
    let dir = tempfile::tempdir().unwrap();
    let turn = Turn {
        options: Default::default(),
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
def activate():
    r=expect("thread/goal/set")
    assert r["params"]==dict(threadId="main",objective="Run the checks",status="active",origin="user",tokenBudget=2500)
    send(id=r["id"],result=dict(goal=goal()))
def child(id, turn, parent="main", direct=False, name="Ada"):
    spawn=dict(parent_thread_id=parent,agent_nickname=name,depth=1 if parent=="main" else 2)
    send(method="thread/started",params=dict(thread=dict(id=id,source=dict(subagent=dict(thread_spawn=spawn)),
        cwd=os.getcwd(),modelProvider="openai",canAcceptDirectInput=direct)))
    send(method="turn/started",params=dict(threadId=id,turn=dict(id=turn,rootTurnId="first")))
"#;

fn fixture_turn(dir: &tempfile::TempDir, operation: NativeOperation) -> Turn {
    Turn {
        options: TurnOptions {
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
    let prelude = HELLO.split_once("reply(\"thread/start\"").unwrap().0;
    let script = format!(
        "{prelude}\n{OPERATIONS}\n{body}\nassert sys.stdin.read() == ''\nPath(sys.argv[1]).touch()"
    );
    let receipt = turn.cwd.join(Uuid::new_v4().to_string());
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args(["-I", "-c", &script])
        .arg(&receipt)
        .current_dir(&turn.cwd);
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        if let Signal::BeforeSend(ack) = signal {
            if persist {
                let _ = ack.send(());
            }
        } else {
            control(&signal, &tx);
            events.lock().unwrap().push(signal);
        }
    };
    let result = timeout(
        Duration::from_secs(5),
        drive(cmd, Provider::Codex, Some(turn), &[], &emit, &mut rx),
    )
    .await
    .expect("offline Codex session stalled");
    assert!(
        receipt.is_file(),
        "fixture assertions failed: {result:?}, {:?}",
        events.lock().unwrap()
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

#[tokio::test]
async fn stale_native_goal_is_paused_before_resume_and_never_uses_turn_start() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(2));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal())
r=expect("thread/goal/set")
assert r["params"]==dict(threadId="main",origin="automatic",status="paused")
send(id=r["id"],result=dict(goal=goal("paused")))
resume()
activate()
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
async fn provider_completion_stops_native_goal_and_previous_completion_allows_a_new_objective() {
    let dir = tempfile::tempdir().unwrap();
    let turn = fixture_turn(&dir, bounded_goal(3));
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("complete",2200,19,"Older outcome"))
resume()
activate()
begin("main","first")
event("thread/goal/updated",thread="foreign",goal=goal("complete",tokens=2000))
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
    let (result, events) = wire(
        &turn,
        r#"
reply("thread/goal/get",goal=goal("paused"))
resume()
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
resume()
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
    let (result, _) = wire(&turn, "resume()", true, |_, _| {}).await;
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
send(id=r["id"],result=dict(data=[dict(cwd=os.getcwd(),skills=[dict(name="inspect",path=str(path),enabled=True)])]))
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
    let (result,_) = wire(&turn,r#"
reply("skills/extraRoots/set")
reply("skills/list",data=[dict(cwd=os.getcwd(),skills=[dict(name="inspect",path="/different/SKILL.md",enabled=True)])])
"#, true, |_,_|{}).await;
    assert!(result.unwrap_err().to_string().contains("skill"));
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
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Approval(..)))
            .count(),
        1
    );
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
        r#"send(method="account/updated",params=dict(authMode="chatgpt",reason="unknown"))"#,
        r#"send(method="account/updated",params=dict(authMode=None))"#,
        r#"print("malformed",flush=True)"#,
    ] {
        let (result, events) = wire(
            &turn,
            &format!(
                r#"
resume()
reply("turn/start",turn=dict(id="first"))
send(method="account/updated",params=dict(authMode="chatgpt",reason="workspaceRoutingReady"))
item("completed","cmd","commandExecution",command="write once",status="completed")
{failure}
item("completed","answer","agentMessage",text="HIDDEN")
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
event("item/agentMessage/delta",delta="Incorrect draft",itemId="final")
item("completed","final","agentMessage",phase="final_answer",text="Verified result")
item("completed","final","agentMessage",phase="final_answer",text="Duplicate")
"#).await;
    let answers = events
        .iter()
        .filter_map(|s| match s {
            Signal::Answer(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, ["Verified result"]);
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
