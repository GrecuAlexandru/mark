//! Offline stream-json peers for Claude Code. No provider, account or network.
use super::*;
use std::sync::Mutex;

const HELLO: &str = r#"
import json, sys, os
def read(): return json.loads(input())
def send(**msg): print(json.dumps(msg), flush=True)
def reply(*parts, parent=None, model="example", **extra):
    send(type="assistant",parent_tool_use_id=parent,message=dict(model=model,content=parts),**extra)
def call(id,tool,**data): return dict(type="tool_use",id=id,name=tool,input=data)
def output(id,text,**data): return dict(type="tool_result",tool_use_id=id,content=text,**data)
def user(*parts, **data): send(type="user",message=dict(content=parts),**data)
def delta(s): send(type="stream_event",event=dict(type="content_block_delta",delta=dict(type="text_delta",text=s)))
def text(s): return dict(type="text",text=s)
def task(subtype,**data): send(type="system",subtype="task_"+subtype,**data)
def answer(id,kind,data,tool_id,**extra):
    send(type="control_request",request_id=id,request=dict(subtype="can_use_tool",
         tool_name=kind,input=data,tool_use_id=tool_id,**extra))
    result=read()["response"]
    assert result["request_id"]==id and result["response"]["toolUseID"]==tool_id
    return result["response"]
assert "--include-partial-messages" in sys.argv and "--forward-subagent-text" in sys.argv
assert sys.argv[sys.argv.index("--permission-mode")+1]=="manual"
assert sys.argv[sys.argv.index("--permission-prompt-tool")+1]=="stdio"
assert "Agent" in sys.argv[sys.argv.index("--tools")+1].split(",")
assert "--allowedTools" not in sys.argv and "--dangerously-skip-permissions" not in sys.argv
r=read()
assert r["request"]["subtype"]=="initialize"
hello=dict(claude_code_version="2.1.358",current_permission_mode="manual",
           account=dict(subscriptionType="Claude Pro",apiProvider="firstParty"),
           models=[dict(resolvedModel="example",supportedEffortLevels=["high"])])
send(type="control_response",response=dict(request_id=r["request_id"],subtype="success",response=hello))
prompt=read()
assert prompt["message"]["content"][0]["text"]=="Review" and prompt["client_composed"] is True
send(type="system",subtype="init",session_id="main",model="example",permissionMode="manual",
     cwd=os.getcwd(),tools=["Read","Grep","Edit","Bash","Task"])
"#;

async fn play(script: &str) -> (Result<String>, Vec<Signal>) {
    let dir = tempfile::tempdir().unwrap();
    let turn = Turn {
        options: Default::default(),
        provider: Provider::Claude,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "Review".into(),
        session: None,
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    let end = r#"send(type="result",subtype="success",is_error=False,result="Final",permission_denials=[])"#;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args(["-I", "-c", &format!("{HELLO}\n{script}\n{end}")])
        .current_dir(&turn.cwd);
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        if let Signal::Approval(key, _) = &signal {
            tx.send(Control::Decide(key.clone(), true)).unwrap();
        }
        events.lock().unwrap().push(signal)
    };
    let status = timeout(
        Duration::from_secs(5),
        drive(cmd, Provider::Claude, Some(&turn), &[], &emit, &mut rx),
    )
    .await
    .expect("offline Claude peer stalled");
    (status, events.into_inner().unwrap())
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
async fn interleaved_agents_stream_main_text_once_and_keep_child_tools_attached() {
    let (result,events)=play(r#"
reply(call("worker-A","Agent",name="Reviewer",description="Test layout",subagent_type="Explore"))
task("started",task_id="agent-a",tool_use_id="worker-A",task_type="local_agent",description="Test layout",run_id="run-a")
reply(call("worker-B","Task",description="Verify keyboard",subagent_type="Plan"))
task("started",task_id="agent-b",tool_use_id="worker-B",task_type="local_agent",description="Verify keyboard")
delta("Fi")
reply(text("Reviewing layout"),parent="worker-A",agent_id="agent-a",model="other")
reply(call("child-command","Bash",command="pwd"),parent="worker-A",model="other")
reply(text("Keyboard needs focus"),parent="worker-B",model="other")
task("progress",task_id="agent-a",run_id="run-a",summary="Checking layout")
user(output("child-command","HIDDEN"),parent_tool_use_id="worker-A",tool_use_result=dict(stdout="/draft",stderr=""))
delta("nal")
reply(text("Final"))
task("notification",task_id="agent-b",status="failed",summary="No keyboard target")
user(output("worker-A","HIDDEN"),tool_use_result=dict(status="completed",agentId="agent-a",
       content=[text("Layout verified")],prompt="HIDDEN"))
"#).await;
    result.unwrap();
    let list = rows(&events);
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let main: String = events
        .iter()
        .filter_map(|s| {
            if let Signal::Text(t) = s {
                Some(t.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(main, "Final");
    let mainrow = list
        .iter()
        .find(|r| r.kind == "assistant" && r.agent.is_empty() && r.status == "done")
        .unwrap();
    assert_eq!(mainrow.text, "Final");
    assert_eq!(
        list.iter()
            .filter(|r| r.key == mainrow.key && r.append)
            .count(),
        2
    );
    let review = list
        .iter()
        .find(|r| r.kind == "subagent" && r.text == "Layout verified" && r.status == "done")
        .unwrap();
    assert!(review.agent.contains("Reviewer"));
    assert_eq!(review.actor, "agent-a");
    assert!(
        list.iter()
            .any(|r| r.key == review.key && r.text == "Checking layout")
    );
    assert!(
        list.iter().any(|r| r.agent == review.agent
            && r.kind == "assistant"
            && r.text == "Reviewing layout")
    );
    assert!(list.iter().any(|r| r.agent == review.agent
        && r.kind == "command"
        && r.title == "pwd"
        && r.text == "/draft"));
    let other = list
        .iter()
        .find(|r| r.kind == "subagent" && r.status == "failed" && r.text == "No keyboard target")
        .unwrap();
    assert_ne!(other.agent, review.agent);
    assert!(
        list.iter()
            .any(|r| r.agent == other.agent && r.text == "Keyboard needs focus")
    );
}

#[tokio::test]
async fn a_delegation_has_one_identity_before_during_and_after_task_discovery() {
    let (result,events)=play(r#"
reply(call("worker-A","Agent",name="Reviewer",description="Test layout"))
reply(text("early result"),parent="worker-A",model="other")
task("started",task_id="task-a",tool_use_id="worker-A",task_type="local_agent",description="Test layout")
reply(text("identified"),parent="worker-A",agent_id="agent-a",model="other")
reply(call("sub","Agent",description="Check contrast"),parent="worker-A",agent_id="agent-a")
task("started",task_id="task-b",tool_use_id="sub",parent_task_id="task-a",task_type="local_agent")
reply(text("nested"),parent="sub",agent_id="agent-b",model="other")
task("notification",task_id="task-b",status="completed")
user(output("worker-A","answer"),tool_use_result=dict(status="completed",agentId="agent-a",content=[text("done")]))
reply(text("draft"))
send(type="result",subtype="success",is_error=False,result="corrected final",permission_denials=[])
"#).await;
    result.unwrap();
    let list = rows(&events);
    let owner = list
        .iter()
        .find(|r| r.text == "early result")
        .unwrap()
        .actor
        .as_str();
    assert!(!owner.is_empty());
    assert!(
        list.iter()
            .filter(|r| r.key == "tool:worker-A" || r.text == "identified")
            .all(|r| r.actor == owner)
    );
    let child = list.iter().find(|r| r.text == "nested").unwrap();
    assert_ne!(child.actor, owner);
    assert_eq!(child.parent, owner);
    assert!(
        list.iter()
            .filter(|r| r.key == "tool:sub")
            .all(|r| r.actor == child.actor && r.parent == owner)
    );
    let participants = list
        .iter()
        .filter(|row| !row.actor.is_empty())
        .map(|r| r.actor.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(participants.len(), 2);
    let answers = events
        .iter()
        .filter_map(|s| match s {
            Signal::Answer(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, ["corrected final"]);
}

#[tokio::test]
async fn nested_agent_ids_survive_interleaved_replays_and_permissions() {
    let (result, events) = play(
        r#"
reply(call("out","Agent",name="Reviewer",description="Test layout"))
task("started",task_id="outer",tool_use_id="out",task_type="local_agent",description="Test layout")
reply(call("in","Agent",name="Reviewer",description="Test layout"),parent="out",agent_id="outer")
task("started",task_id="inner",parent_task_id="outer",tool_use_id="in",task_type="local_agent")
reply(text("child"),parent="in",agent_id="inner",uuid="child-text")
reply(text("child"),parent="in",agent_id="inner",uuid="child-text")
reply(call("command","Bash",command="pwd"),parent="in",agent_id="inner")
assert answer("permit","Bash",dict(command="pwd"),"command")["behavior"]=="allow"
send(type="result",agent_id="inner",result="HIDDEN",usage=dict(input_tokens=999,output_tokens=999))
send(type="rate_limit_event",agent_id="inner",rate_limit_info=dict(status="HIDDEN"))
reply(text("HIDDEN"),session_id="old",isReplay=True)
reply(text("Final"),uuid="response")
reply(text("Final"),uuid="response")
"#,
    )
    .await;
    result.unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let child = rows(&events)
        .into_iter()
        .filter(|row| row.text == "child")
        .collect::<Vec<_>>();
    assert_eq!(child.len(), 1);
    assert_eq!((&*child[0].actor, &*child[0].parent), ("inner", "outer"));
    assert!(events.iter().any(|e| matches!(e, Signal::Tickets(tickets)
        if tickets.iter().any(|(id, question)| id == "inner" && question.contains("pwd")))));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Usage(_) | Signal::Limits(_)))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::Text(_)))
            .count(),
        1
    );
}

#[test]
fn identity_requires_a_user_and_does_not_store_account_details() {
    assert_eq!(identity(&json!({"organization":"team"})), None);
    assert_eq!(identity(&json!({"email":"   "})), None);
    let first =
        identity(&json!({"email":"Tester@example.invalid", "organization":"team"})).unwrap();
    let same = identity(&json!({"email":"tester@example.invalid", "organization":"TEAM", "subscriptionType":"Claude Pro"})).unwrap();
    let other =
        identity(&json!({"email":"tester@example.invalid", "organization":"different"})).unwrap();
    assert_eq!(first, same);
    assert_ne!(first, other);
    assert!(!first.contains("example.invalid") && !first.contains("team"));
}

#[tokio::test]
async fn rate_limit_and_session_write_failures_stop_without_replay() {
    for (frame, hint) in [
        (
            r#"send(type="result",api_error_status=429,subtype="error",is_error=True)"#,
            "reset time",
        ),
        (
            r#"send(type="system",subtype="session_writes_lost")"#,
            "disk space",
        ),
    ] {
        let (result, events) = play(frame).await;
        assert!(result.unwrap_err().to_string().contains(hint));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Text(_) | Signal::Answer(_)))
        );
    }
}

#[tokio::test]
async fn tools_use_real_outputs_without_binary_or_private_blocks() {
    let (result,events)=play(r#"
reply(dict(type="thinking",thinking="HIDDEN",signature="HIDDEN"))
send(type="stream_event",event=dict(type="content_block_delta",delta=dict(type="thinking_delta",thinking="HIDDEN")))
reply(call("cmd","Bash",command="cargo test"),call("file","Edit",file_path="src/main.rs"))
send(type="tool_progress",tool_use_id="cmd",elapsed_time_seconds=30)
user(output("cmd","short",is_error=True),tool_use_result=dict(stdout="tests",stderr="failed"))
user(output("file","edited"),tool_use_result=dict(structuredPatch=[dict(lines=["-before","+after"])],originalFile="HIDDEN"))
reply(call("read","Read",file_path="image.png"),call("find","Grep",pattern="mark"))
user(output("read",[dict(type="image",source=dict(data="HIDDEN"))]),output("find",[text("found")]))
reply(text("HIDDEN"),isReplay=True)
"#).await;
    result.unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let list = rows(&events);
    let cmd = list
        .iter()
        .find(|r| r.kind == "command" && r.status == "failed")
        .unwrap();
    assert_eq!((&*cmd.title, &*cmd.text), ("cargo test", "tests\nfailed"));
    assert!(
        list.iter()
            .any(|r| r.key == cmd.key && r.title == "cargo test" && r.status.contains("30s"))
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "tool" && r.title == "Grep mark" && r.text == "found")
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "file" && r.title.contains("main.rs") && r.text.contains("+after"))
    );
    assert!(
        list.iter()
            .any(|r| r.kind == "assistant" && r.status == "done" && r.text == "Final")
    );
    assert!(
        events
            .iter()
            .any(|s| matches!(s,Signal::Text(t) if t=="Final"))
    );
}

#[tokio::test]
async fn manual_permissions_apply_to_local_agents_and_child_commands() {
    let (result,events)=play(r#"
agent=dict(description="Check layout",prompt="Review the supplied files",subagent_type="Explore")
for i,extra in enumerate([dict(mode="bypassPermissions"),dict(isolation="remote"),dict(run_in_background=True)]):
    assert answer(str(i),"Agent",dict(agent,**extra),"no")["behavior"]=="deny"
r=answer("foreground","Agent",agent,"review")
assert r["behavior"]=="allow" and r["updatedInput"]==agent
r=answer("child","Bash",dict(command="pwd"),"command",agent_id="agent-a")
assert r["behavior"]=="allow" and r["updatedInput"]==dict(command="pwd")
"#).await;
    result.unwrap();
    let approvals: Vec<_> = events
        .iter()
        .filter_map(|s| {
            if let Signal::Approval(_, v) = s {
                Some(v)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(approvals.len(), 2);
    assert!(approvals[0].contains("Explore") && approvals[0].contains("Check layout"));
    assert!(approvals[1].contains("agent-a") && approvals[1].contains("pwd"));
}

#[tokio::test]
async fn resumed_children_keep_late_runs_and_shell_tasks_separate() {
    let (result,events)=play(r#"
task("started",task_id="ambient",task_type="local_agent",description="HIDDEN",ambient=True)
for run in ["old","new"]:
    reply(call(run,"Agent",description="Review "+run))
    task("started",task_id="agent-a",tool_use_id=run,task_type="local_agent",run_id=run+"-run")
task("updated",task_id="agent-a",run_id="old-run",patch=dict(status="failed",error="First check failed"))
task("progress",task_id="agent-a",run_id="old-run",summary="HIDDEN")
task("progress",task_id="agent-a",usage=dict(tool_uses=3),last_tool_name="Grep")
task("notification",task_id="agent-a",status="completed",summary="Second check passed")
reply(call("cmd","Bash",command="cargo check"))
user(output("cmd","Started"),tool_use_result=dict(backgroundTaskId="shell"))
task("notification",task_id="shell",status="completed",summary="Build succeeded")
"#).await;
    result.unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let rows = rows(&events);
    assert!(rows.iter().any(|r| r.title.contains("Review old")
        && r.status == "failed"
        && r.text == "First check failed"));
    assert!(rows.iter().any(|r| r.title.contains("Review new")
        && r.status == "running"
        && r.text.contains("3 tool calls")));
    assert!(rows.iter().any(|r| r.title.contains("Review new")
        && r.status == "done"
        && r.text == "Second check passed"));
    assert!(
        rows.iter()
            .any(|r| r.kind == "command" && r.status == "done" && r.text == "Build succeeded")
    );
}

#[test]
fn clipping_large_command_output_keeps_first_and_last_diagnostics() {
    let output = display_text(&format!("First {} Last", "✓".repeat(50_000)));
    assert!(output.starts_with("First ") && output.ends_with(" Last"));
    assert!(output.len() <= 64 * 1024);
}

#[tokio::test]
async fn parent_model_and_permission_checks_stay_active() {
    for frame in [
        r#"reply(text("HIDDEN"),model="other")"#,
        r#"send(type="system",subtype="status",permissionMode="auto")"#,
    ] {
        let (result, events) = play(frame).await;
        assert!(result.unwrap_err().to_string().contains("Claude"));
        assert!(!format!("{events:?}").contains("HIDDEN"));
    }
}

#[tokio::test]
async fn root_usage_reconciles_partial_blocks_and_result_without_counting_children() {
    let (result, events)=play(r#"
send(type="rate_limit_event",rate_limit_info=dict(rateLimitType="five_hour",status="allowed",utilization=0.25,resetsAt=1800000000))
send(type="rate_limit_event",rate_limit_info=dict(status="allowed_warning"))
first=dict(id="a",model="example",content=[text("One")],usage=dict(input_tokens=8,cache_read_input_tokens=20,cache_creation_input_tokens=2,output_tokens=1))
send(type="stream_event",event=dict(type="message_start",message=first))
send(type="assistant",message=first)
send(type="assistant",message=first)
second=dict(id="b",model="example",content=[text("Two")],usage=dict(input_tokens=5,cache_read_input_tokens=25,cache_creation_input_tokens=3,output_tokens=1))
send(type="assistant",message=second,isReplay=True)
send(type="assistant",message=second,parent_tool_use_id="subtask")
send(type="assistant",message=second,agent_id="child")
send(type="system",subtype="compact_boundary",uuid="compact",compact_metadata=dict(pre_tokens=30))
send(type="system",subtype="compact_boundary",uuid="compact",compact_metadata=dict(pre_tokens=30))
send(type="assistant",message=second)
send(type="result",subtype="success",is_error=False,result="Final",permission_denials=[],
     usage=dict(input_tokens=14,cache_read_input_tokens=45,cache_creation_input_tokens=5,output_tokens=13),
     modelUsage=dict(example=dict(inputTokens=7654321,outputTokens=7654321,contextWindow=200000),other=dict(contextWindow=1200)))
"#).await;
    result.unwrap();
    let updates: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Usage(u) => Some(&**u),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 4);
    assert_eq!(updates[0].input, Some(30));
    assert_eq!(updates[0].output, None);
    assert_eq!(updates[1].compactions, Some(1));
    assert_eq!(updates[2].input, Some(63));
    assert_eq!(
        updates[3],
        &Usage {
            input: Some(64),
            output: Some(13),
            cached_input: Some(45),
            cache_write: Some(5),
            reasoning_output: None,
            total: Some(77),
            context_used: Some(33),
            context_limit: Some(200000),
            compactions: Some(1),
            cumulative: false,
        }
    );
    let windows: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Limits(w) => Some(&w[0]),
            _ => None,
        })
        .collect();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].provider, Provider::Claude);
    assert_eq!(windows[0].window_minutes, Some(300));
    assert_eq!(windows[0].used_percent, Some(25.));
    assert_eq!(windows[0].resets_at, Some(1800000000));
    assert_eq!(windows[1].window_minutes, None);
    assert_eq!(windows[1].used_percent, None);
    assert_eq!(windows[1].status, "allowed_warning");
}

async fn limits_fixture(commands: &str, expected: bool) -> Result<Vec<Limit>> {
    let script = r#"
import json,sys
def send(**msg): print(json.dumps(msg), flush=True)
assert "--no-session-persistence" in sys.argv
assert sys.argv[sys.argv.index("--tools")+1]==""
assert "--resume" not in sys.argv
req=json.loads(input())
assert req["request"]["subtype"]=="initialize"
hello=dict(claude_code_version="2.1.358",current_permission_mode="manual",
           account=dict(subscriptionType="Claude Pro",apiProvider="firstParty"),
           commands=json.loads(sys.argv[1]))
send(type="control_response",response=dict(request_id=req["request_id"],subtype="success",response=hello))
if sys.argv[2]=="true":
    assert json.loads(input())==dict(type="user",message=dict(role="user",content="/usage"),parent_tool_use_id=None)
    send(type="system",subtype="init")
    rows=[dict(kind="session",percent=0.25,resets_at="2027-01-01T00:00:00Z",severity="normal"),
          dict(kind="weekly_all",percent=39.9,resets_at=None,severity="normal"),
          dict(kind="weekly_scoped",scope=dict(model=dict(display_name="Opus")),percent=90,severity="warning")]
    send(type="assistant",usage_report=dict(rate_limits=dict(limits=rows)),message=dict(content=[]))
assert sys.stdin.read()==""
"#;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().args([
        "-I",
        "-c",
        script,
        commands,
        if expected { "true" } else { "false" },
    ]);
    limit_arguments(&mut cmd);
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(5), limits(&mut pipe))
        .await
        .unwrap();
    pipe.close().await;
    assert!(pipe.child.try_wait().unwrap().unwrap().success());
    result
}

#[tokio::test]
async fn usage_requires_an_unambiguous_builtin_with_no_fallback() {
    for commands in [
        "[]",
        r#"[{"name":"usage"}]"#,
        r#"[{"name":"usage","builtin":false}]"#,
        r#"[{"name":"usage","builtin":true},{"name":"other","aliases":["usage"]}]"#,
    ] {
        let err = limits_fixture(commands, false).await.unwrap_err();
        assert!(err.to_string().contains("built-in /usage"));
    }
    let windows = limits_fixture(r#"[{"name":"usage","builtin":true}]"#, true)
        .await
        .unwrap();
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].window_minutes, Some(300));
    assert_eq!(windows[0].resets_at, Some(1798761600));
    assert_eq!(windows[0].used_percent, Some(0.25));
    assert_eq!(windows[1].window_minutes, Some(10080));
    assert_eq!(windows[1].resets_at, None);
    assert_eq!(windows[2].label, "Claude Opus");
    assert_eq!(windows[2].status, "warning");
}

async fn compact_fixture(commands: &str, send: bool, receipt: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let turn = Turn {
        options: TurnOptions {
            operation: NativeOperation::Compact,
            ..Default::default()
        },
        provider: Provider::Claude,
        cwd: dir.path().to_owned(),
        prompt: String::new(),
        session: Some("main".into()),
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    let script = r#"
import sys, json
def out(**data): print(json.dumps(data), flush=True)
initialize=json.loads(input())
assert sys.argv[sys.argv.index("--resume")+1]=="main"
hello=dict(claude_code_version="2.1.358",current_permission_mode="manual",
    account=dict(subscriptionType="Claude Pro",apiProvider="firstParty",email="tester@example.invalid"),
    models=[dict(resolvedModel="example",supportedEffortLevels=["high"])],
    commands=json.loads(sys.argv[1]))
out(type="control_response",response=dict(request_id=initialize["request_id"],subtype="success",response=hello))
if sys.argv[2]=="true":
    assert json.loads(input())==dict(type="user",message=dict(role="user",content="/compact"),parent_tool_use_id=None)
    out(type="system",subtype="init",session_id="main",model="example",permissionMode="manual")
    out(type="system",subtype="compact_boundary",uuid="boundary",compact_metadata=dict(pre_tokens=1000))
    out(type="result",subtype="success",is_error=False,local_command="compact" if sys.argv[3]=="true" else None)
assert sys.stdin.read()==""
"#;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().current_dir(&turn.cwd).args([
        "-I",
        "-c",
        script,
        commands,
        if send { "true" } else { "false" },
        if receipt { "true" } else { "false" },
    ]);
    arguments(&mut cmd, Some(&turn));
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let (_tx, mut controls) = mpsc::unbounded_channel();
    let result = timeout(Duration::from_secs(5), async {
        let catalog = initialize(&mut pipe).await?;
        assert!(catalog.account.is_some());
        assert_eq!(catalog.account, pipe.account);
        run(&mut pipe, &turn, &[], &|_| {}, &mut controls).await
    })
    .await
    .unwrap();
    pipe.close().await;
    assert!(pipe.child.try_wait().unwrap().unwrap().success());
    result
}

#[tokio::test]
async fn older_clients_cannot_expand_user_text_into_commands_or_file_reads() {
    let hello = HELLO.split_once("prompt=read()").unwrap().0;
    let script = format!(
        "{}\nassert sys.stdin.read()==\"\"\n",
        hello.replace("2.1.358", "2.1.247")
    );
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().args(["-I", "-c", &script]);
    arguments(&mut cmd, None);
    let mut pipe = Pipe::spawn(&mut cmd).unwrap();
    timeout(Duration::from_secs(5), initialize(&mut pipe))
        .await
        .unwrap()
        .unwrap();
    assert!(!pipe.claude_literal);
    let (_tx, mut controls) = mpsc::unbounded_channel();
    for prompt in ["/custom", "Review @secrets"] {
        let turn = Turn {
            options: Default::default(),
            provider: Provider::Claude,
            cwd: PathBuf::new(),
            prompt: prompt.into(),
            session: None,
            model: "example".into(),
            effort: "high".into(),
            images: vec![],
        };
        let error = run(&mut pipe, &turn, &[], &|_| {}, &mut controls)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("2.1.248"));
    }
    pipe.close().await;
    assert!(pipe.child.try_wait().unwrap().unwrap().success());
}

#[tokio::test]
async fn explicit_compact_requires_builtin_and_confirmation_without_fallback() {
    for commands in [
        "[]",
        r#"[{"name":"compact","builtin":false}]"#,
        r#"[{"name":"compact","builtin":true},{"name":"other","aliases":["compact"]}]"#,
    ] {
        let err = compact_fixture(commands, false, false).await.unwrap_err();
        assert!(err.to_string().contains("built-in /compact"));
    }
    let builtin = r#"[{"name":"compact","builtin":true}]"#;
    compact_fixture(builtin, true, true).await.unwrap();
    let missing = compact_fixture(builtin, true, false).await.unwrap_err();
    assert!(missing.to_string().contains("did not confirm compaction"));
}

#[tokio::test]
async fn message_deltas_are_cumulative_per_request_and_reconciled_per_turn() {
    let (result,events)=play(r#"
def stream(kind, **kwargs):
    send(type="stream_event",event=dict(type=kind,**kwargs))
one=dict(id="one", usage=dict(input_tokens=8, cache_read_input_tokens=20, cache_creation_input_tokens=2, output_tokens=1))
stream("message_start",message=one)
stream("message_delta",usage=dict(output_tokens=9))
stream("message_delta",usage=dict(output_tokens=9))
stream("message_delta",usage=dict(output_tokens=7))
send(type="stream_event",parent_tool_use_id="subtask",event=dict(type="message_delta",usage=dict(output_tokens=99999)))
send(type="assistant",message=one)
stream("message_delta",usage=dict(output_tokens=12,cache_read_input_tokens=None))
stream("message_stop")
stream("message_delta",usage=dict(output_tokens=88888))
stream("message_start",message=dict(id="two",usage=dict(input_tokens=7,cache_read_input_tokens=5)))
stream("message_start",message=one)
stream("message_start",message=dict())
stream("message_delta",usage=dict(output_tokens=6,cache_creation_input_tokens=3))
stream("message_stop")
send(type="result",subtype="success",is_error=False,result="Done",permission_denials=[],
     usage=dict(input_tokens=15,output_tokens=17))
"#).await;
    result.unwrap();
    let snapshots: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Usage(u) => Some((u.input, u.output, u.total)),
            _ => None,
        })
        .collect();
    assert_eq!(
        snapshots,
        vec![
            (Some(30), None, None),
            (Some(30), Some(9), Some(39)),
            (Some(30), Some(12), Some(42)),
            (Some(42), Some(12), Some(54)),
            (Some(45), Some(18), Some(63)),
            (Some(45), Some(17), Some(62)),
        ]
    );
}

#[tokio::test]
async fn structured_context_does_not_inflate_the_token_ledger() {
    let (result, events)=play(r#"
send(type="assistant",message=dict(content=[]),context_usage=dict(total_tokens=3500,raw_max_tokens=10000))
"#).await;
    result.unwrap();
    assert!(events.iter().any(|e| matches!(e, Signal::Usage(u)
        if u.context_used==Some(3500) && u.context_limit==Some(10000) && u.total.is_none()
    )));
}
