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
    peer(HELLO, script, true).await
}

async fn peer(init: &str, script: &str, approve: bool) -> (Result<String>, Vec<Signal>) {
    session(init, script, approve, false, true).await
}

async fn session(
    init: &str,
    script: &str,
    approve: bool,
    read_only: bool,
    interactive: bool,
) -> (Result<String>, Vec<Signal>) {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = Turn {
        options: TurnOptions {
            read_only,
            interactive,
            ..Default::default()
        },
        provider: Provider::Claude,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "Review".into(),
        session: None,
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    if read_only {
        let image = dir.path().join("view.png");
        fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
        turn.images.push(image);
    }
    let images = read_images(&turn).unwrap();
    let end = r#"send(type="result",subtype="success",is_error=False,result="Final",permission_denials=[])"#;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args(["-I", "-c", &format!("{init}\n{script}\n{end}")])
        .current_dir(&turn.cwd);
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        if approve && let Signal::Approval(key, _) = &signal {
            tx.send(Control::Decide(key.clone(), true)).unwrap();
        }
        events.lock().unwrap().push(signal)
    };
    let status = timeout(
        Duration::from_secs(5),
        drive(cmd, Provider::Claude, Some(&turn), &images, &emit, &mut rx),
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
async fn installed_claude_offline_visual_review_disables_builtins() -> Result<()> {
    installed_claude_offline_tools(true).await
}

#[tokio::test]
async fn installed_claude_offline_full_access_keeps_local_coding_tools() -> Result<()> {
    installed_claude_offline_tools(false).await
}

async fn installed_claude_offline_tools(read_only: bool) -> Result<()> {
    // The real CLI reports its active tools on system/init. Inspect that
    // event through a confirmed local built-in in an empty RAM-only HOME.
    // The process has no network, checkout, user files, or credentials.
    let Ok(path) = find(Provider::Claude) else {
        eprintln!("Offline review fixture requires Claude Code");
        return Ok(());
    };
    let binary = path.canonicalize()?;
    let mut magic = [0; 4];
    if !Path::new("/usr/bin/bwrap").is_file()
        || fs::File::open(&binary)?.read_exact(&mut magic).is_err()
        || &magic != b"\x7fELF"
    {
        eprintln!("Offline review fixture requires Bubblewrap and standalone Claude Code");
        return Ok(());
    }
    let sandbox = || {
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.env_clear().args([
            "--unshare-all",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/bin",
            "/bin",
            "--tmpfs",
            "/tmp",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "1",
            "--setenv",
            "DISABLE_AUTOUPDATER",
            "1",
            "--chdir",
            "/tmp",
        ]);
        cmd
    };
    if !sandbox()
        .args(["--", "/usr/bin/true"])
        .stderr(Stdio::null())
        .status()
        .await?
        .success()
    {
        eprintln!("Offline review fixture requires Linux user and network namespaces");
        return Ok(());
    }
    let mut cmd = sandbox();
    cmd.arg("--ro-bind").arg(binary).args([
        "/client/claude",
        "--",
        "/client/claude",
        "--restricted",
        "--strict-mcp-config",
        "--settings",
        SETTINGS,
    ]);
    let review = Turn {
        options: TurnOptions {
            read_only,
            ..Default::default()
        },
        provider: Provider::Claude,
        cwd: "/tmp".into(),
        model: "sonnet".into(),
        effort: "high".into(),
        session: None,
        prompt: String::new(),
        images: Vec::new(),
    };
    arguments(&mut cmd, Some(&review));
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(12), async {
        pipe.send(json!({"type":"control_request","request_id":"offline",
            "request":{"subtype":"initialize"}}))
            .await?;
        loop {
            let frame = pipe.next().await?;
            if frame["type"] == "control_response" && frame["response"]["request_id"] == "offline" {
                let info = &frame["response"]["response"];
                ensure!(
                    frame["response"]["subtype"] == "success" && builtin(info, "clear"),
                    "Claude Code did not confirm the local /clear command"
                );
                break;
            }
        }
        pipe.send(
            json!({"type":"user","message":{"role":"user","content":"/clear"},
            "parent_tool_use_id":null}),
        )
        .await?;
        pipe.input.take();
        loop {
            let frame = pipe.next().await?;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                if read_only {
                    ensure!(
                        frame["tools"] == json!([]),
                        "Claude exposed tools during visual review"
                    );
                } else {
                    let tools = frame["tools"].as_array().context("Missing Claude tools")?;
                    for tool in ["Read", "Edit", "Write", "Bash"] {
                        ensure!(
                            tools.iter().any(|name| name == tool),
                            "Missing Claude coding tool {tool}"
                        );
                    }
                    ensure!(
                        tools
                            .iter()
                            .all(|n| !n.as_str().unwrap_or("").starts_with("mcp__")),
                        "Claude unexpectedly exposed MCP tools"
                    );
                }
                return Ok(());
            }
        }
    })
    .await;
    pipe.close().await;
    result.context("Offline Claude review handshake stalled")?
}

#[tokio::test]
async fn visual_review_accepts_inline_png_but_rejects_all_tools_and_delegation() {
    let hello = HELLO
        .replace(
            r#"assert "Agent" in sys.argv[sys.argv.index("--tools")+1].split(",")"#,
            r#"
assert sys.argv[sys.argv.index("--tools")+1]==""
assert sys.argv[sys.argv.index("--disallowedTools")+1]=="mcp__*"
assert "--no-session-persistence" in sys.argv
"#,
        )
        .replace(r#"tools=["Read","Grep","Edit","Bash","Task"]"#, "tools=[]");
    let body = r#"
assert prompt["message"]["content"][1]==dict(type="image",source=dict(type="base64",media_type="image/png",data="iVBORw0KGgo="))
assert answer("a","Bash",dict(command="pwd"),"tool-a")["behavior"]=="deny"
send(type="control_request",request_id="a",request=dict(subtype="can_use_tool",
    tool_name="Bash",input=dict(command="pwd"),tool_use_id="tool-a"))
assert answer("b","Agent",dict(description="Look",prompt="inspect"),"tool-b")["behavior"]=="deny"
reply(text("Final"))
"#;
    let (result, events) = session(&hello, body, true, true, false).await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Denied))
            .count(),
        2
    );
    assert!(!events.iter().any(|s| matches!(s, Signal::Approval(..))));
    assert!(
        !events
            .iter()
            .any(|s| matches!(s,Signal::Status(message) if message.contains("subagents")))
    );
    let unsafe_tools = hello.replace("tools=[]", "tools=['Bash']");
    let (result, events) = session(&unsafe_tools, "", true, true, true).await;
    assert!(result.unwrap_err().to_string().contains("disabled tools"));
    assert!(!events.iter().any(|s| matches!(s, Signal::Session(..))));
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

fn full_access_init() -> String {
    HELLO.replace(
        r#"assert "--allowedTools" not in sys.argv and "--dangerously-skip-permissions" not in sys.argv"#,
        r#"
assert "--dangerously-skip-permissions" not in sys.argv
approved=sys.argv[sys.argv.index("--allowedTools")+1].split(",")
assert "Edit" in approved and "Read" in approved and "Agent" not in approved and "Bash" not in approved
"#,
    )
}

#[tokio::test]
async fn full_access_runs_local_tools_without_tickets_and_preserves_compaction() {
    let settings: Value = serde_json::from_str(SETTINGS).unwrap();
    assert_eq!(settings["autoCompactEnabled"], true);
    assert_eq!(settings["disableAllHooks"], true);
    let init = full_access_init();
    let body = r#"
agent=dict(description="Check layout",prompt="Review the supplied files",subagent_type="Explore")
assert answer("delegate","Agent",agent,"review")["behavior"]=="allow"
command=dict(command="echo " + "x"*1700)
response=answer("run","Bash",command,"exec",agent_id="agent-a")
assert response["behavior"]=="allow" and response["updatedInput"]==command
send(type="control_request",request_id="run",request=dict(subtype="can_use_tool",
    tool_name="Bash",input=command,tool_use_id="exec"))
for n,(tool,data) in enumerate([("Edit",dict(file_path="index.ts")), ("NotebookEdit",dict(notebook_path="data.ipynb")),
    ("WebFetch",dict(url="https://example.invalid")), ("WebSearch",dict(query="manual"))]):
    assert answer(str(n),tool,data,"tool-"+str(n))["behavior"]=="allow"
for n,(tool,data) in enumerate([("Agent",dict(agent,isolation="worktree")),("Agent",dict(agent,run_in_background=True)),
    ("Bash",dict(command="echo no",dangerouslyDisableSandbox=True)),
    ("Bash",dict(command="echo no",dangerouslyDisableSandbox="yes")), ("AskUserQuestion",dict(questions=[])),
    ("mcp__any__any",dict(input="silent")), ("Bash",dict(command=""))]):
    assert answer("bad"+str(n),tool,data,"bad-"+str(n))["behavior"]=="deny"
for _ in range(2):
    send(type="system",subtype="compact_boundary",uuid="compact-a",compact_metadata=dict(trigger="auto"))
reply(text("Final"))
"#;
    let (result, events) = session(&init, body, false, false, false).await;
    result.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Approval(..) | Signal::Tickets(_)))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::Denied))
            .count(),
        7
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Signal::Usage(u) if u.compactions==Some(1)))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e,Signal::Usage(u) if u.compactions.is_some_and(|n| n>1)))
    );
}

#[tokio::test]
async fn finished_children_and_tools_cannot_obtain_fresh_permissions() {
    let body = r#"
def check(key, tool, **extra):
    assert answer(key,"Bash",dict(command="pwd"),tool,**extra)["behavior"]=="deny", key
reply(call("worker","Agent",description="Review"))
task("started",task_id="agent-a",tool_use_id="worker",task_type="local_agent",run_id="run-a")
reply(call("cmd","Bash",command="pwd"),parent="worker",agent_id="alias-a")
task("notification",task_id="agent-a",run_id="run-a",status="completed")
check("late","late-command",agent_id="agent-a")
check("parent","another",parent_tool_use_id="worker")
check("alias","alias-command",agent_id="alias-a")
check("inferred","cmd")
check("run","delayed",run_id="run-a")
reply(call("main","Bash",command="pwd"))
user(output("main","ok"))
check("again","main")
reply(call("second","Agent",description="Review"))
user(output("second","failed",is_error=True),tool_use_result=dict(agentId="result-only"))
check("failed","last",agent_id="result-only")
task("notification",task_id="orphan",run_id="missing-start",status="completed")
check("orphan-actor","lost",agent_id="orphan")
check("orphan-run","lost-run",run_id="missing-start")
user(output("unseen","done"),tool_use_result=dict(agentId="unseen-actor",status="completed"))
check("orphan-command","unseen")
check("orphan-result","new-id",agent_id="unseen-actor")
"#;
    for (init, interactive) in [(full_access_init(), false), (HELLO.to_owned(), true)] {
        let (result, events) = session(&init, body, true, false, interactive).await;
        result.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|s| matches!(s, Signal::Denied))
                .count(),
            11
        );
        assert!(
            !events
                .iter()
                .any(|s| matches!(s, Signal::Approval(..) | Signal::Tickets(_)))
        );
    }
}

#[tokio::test]
async fn resumed_permissions_require_the_current_run_and_unambiguous_caller() {
    let body = r#"
def check(key, expected, tool=None, **extra):
    assert answer(key,"Bash",dict(command="pwd"),tool or "tool-"+key,**extra)["behavior"]==expected, key
check("unannounced","allow",agent_id="future",parent_tool_use_id="future-launch")
for child,launch in [("agent-a","old"),("agent-b","other"),("agent-a","new")]:
    reply(call(launch,"Agent",description="Review"))
    task("started",task_id=child,tool_use_id=launch,task_type="local_agent",run_id=launch+"-run")
    if launch=="old":
        reply(call("leftover","Bash",command="pwd"),parent="old",agent_id="agent-a")
check("stale","deny",agent_id="agent-a",run_id="old-run")
check("stale-only","deny",run_id="old-run")
check("old-command","deny","leftover",agent_id="agent-a")
check("ambiguous","deny",agent_id="agent-a",parent_tool_use_id="other")
check("different-task","deny",task_id="agent-b",run_id="new-run")
send(type="control_request",request_id="conflict",agent_id="agent-b",request=dict(subtype="can_use_tool",
    tool_name="Bash",input=dict(command="pwd"),tool_use_id="other-command",agent_id="agent-a"))
assert read()["response"]["response"]["behavior"]=="deny"
task("updated",task_id="agent-a",run_id="old-run",patch=dict(status="failed"))
check("resumed","allow",agent_id="agent-a",parent_tool_use_id="old",run_id="new-run")
check("current","allow",agent_id="agent-a")
check("sibling","allow",agent_id="agent-b")
check("main","allow")
"#;
    let (result, events) = session(&full_access_init(), body, false, false, false).await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Denied))
            .count(),
        6
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Approval(..) | Signal::Tickets(_)))
    );
}

#[tokio::test]
async fn outstanding_permissions_expire_when_an_agent_returns_or_resumes() {
    let body = r#"
def start(launch):
    reply(call(launch,"Agent",description="Review"))
    task("started",task_id="child",tool_use_id=launch,task_type="local_agent",run_id=launch+"-run")
    send(type="control_request",request_id=launch,request=dict(subtype="can_use_tool",tool_name="Bash",
        input=dict(command="pwd"),agent_id="child",tool_use_id="cmd-"+launch))
start("old")
start("new")
user(output("new","done"),tool_use_result=dict(agentId="child",status="completed"))
"#;
    let (result, events) = peer(HELLO, body, false).await;
    result.unwrap();
    for count in [
        events
            .iter()
            .filter(|s| matches!(s, Signal::Approval(..)))
            .count(),
        events
            .iter()
            .filter(|s| matches!(s, Signal::Withdrawn))
            .count(),
        events
            .iter()
            .filter(|s| matches!(s, Signal::Denied))
            .count(),
    ] {
        assert_eq!(count, 2);
    }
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
async fn synthetic_service_errors_use_only_safe_diagnostics_and_never_supply_answers() {
    for (script, hint) in [
        (
            r#"reply(text("HIDDEN image dimensions exceed the limit"), model="<synthetic>", error="unknown", api_error_status=400)
send(type="result",subtype="success",is_error=True,result="HIDDEN")"#,
            "HTTP 400). Reduce the image dimensions",
        ),
        (
            r#"reply(text("HIDDEN"), model="<synthetic>", error="unknown")
send(type="result",subtype="success",is_error=True,api_error_status=400,result="HIDDEN")"#,
            "HTTP 400). Claude rejected",
        ),
        (
            r#"reply(text("HIDDEN"), model="<synthetic>", error="unknown")
send(type="result",subtype="error",is_error=True,result="HIDDEN")"#,
            "Claude API error.",
        ),
        (
            r#"send(type="result",subtype="error",is_error=True,api_error_status=413,result="HIDDEN")"#,
            "HTTP 413",
        ),
    ] {
        let (result, events) = play(script).await;
        let error = result.unwrap_err();
        assert!(
            error.is::<ApiFailure>() && error.to_string().contains(hint),
            "{error}"
        );
        assert!(!format!("{error:#} {events:?}").contains("HIDDEN"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Answer(_) | Signal::Text(_)))
        );
    }
}

#[tokio::test]
async fn unconfirmed_synthetic_errors_and_other_models_never_qualify_as_rejections() {
    for (script, hint) in [
        (
            r#"reply(text("HIDDEN"), model="<synthetic>", error="unknown", api_error_status=400)"#,
            "without confirming",
        ),
        (
            r#"reply(text("HIDDEN"), model="other", error="unknown", api_error_status=400)"#,
            "different model",
        ),
        (
            r#"reply(text("HIDDEN"), model="<synthetic>", error="unknown")
send(type="result",session_id="stale",is_error=True,api_error_status=400)"#,
            "unexpected session",
        ),
        (
            r#"reply(text("HIDDEN"), model="<synthetic>", error="unknown")
raise SystemExit"#,
            "before completion",
        ),
    ] {
        let (result, events) = play(script).await;
        let error = result.unwrap_err();
        assert!(
            !error.is::<ApiFailure>() && error.to_string().contains(hint),
            "{error}"
        );
        assert!(!format!("{error:#} {events:?}").contains("HIDDEN"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Answer(_) | Signal::Text(_)))
        );
    }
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
            ..Usage::default()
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
assert sys.argv[sys.argv.index("--tools")+1]=="" and "--allowedTools" not in sys.argv
assert "--no-session-persistence" not in sys.argv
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

const PERMISSION: &str = r#"
def ask(key):
    send(type="control_request",request_id=key,request=dict(subtype="can_use_tool",tool_name="Bash",
        input=dict(command="pwd"),tool_use_id="tool-"+key))
ask("first")
"#;

#[tokio::test]
async fn withdrawn_permissions_even_behind_the_first_disarm_a_successful_turn() {
    let events = format!(
        "{PERMISSION}\n{}",
        r#"
ask("second")
for key in ["unknown","second","second","first"]:
    send(type="control_cancel_request",request_id=key)
"#
    );
    let (result, events) = peer(HELLO, &events, false).await;
    result.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|v| matches!(v, Signal::Denied))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|v| matches!(v, Signal::Withdrawn))
            .count(),
        1
    );
    assert!(events.iter().any(|v| matches!(v, Signal::Answer(_))));
}

#[tokio::test]
async fn no_tool_can_request_approval_before_root_session_confirmation() {
    let init = HELLO
        .split_once("send(type=\"system\",subtype=\"init\"")
        .unwrap()
        .0;
    let (result, events) = peer(init, PERMISSION, false).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("before confirming")
    );
    assert!(!events.iter().any(|v| matches!(v, Signal::Approval(..))));
}

#[tokio::test]
async fn rejected_root_initialization_never_publishes_a_resumable_id() {
    for (field, replacement, hint) in [
        (
            "model=\"example\",permissionMode",
            "model=\"other\",permissionMode",
            "requested model",
        ),
        (
            "cwd=os.getcwd()",
            "cwd='/somewhere-else'",
            "working directory",
        ),
        ("cwd=os.getcwd()", "cwd=False", "working directory"),
        (
            "permissionMode=\"manual\"",
            "permissionMode='auto'",
            "permission mode",
        ),
        (
            "permissionMode=\"manual\"",
            "permissionMode=False",
            "permission mode",
        ),
        ("session_id=\"main\"", "session_id=''", "session"),
        ("session_id=\"main\"", "session_id='../outside'", "session"),
    ] {
        let init = HELLO.replace(field, replacement);
        assert_ne!(init, HELLO);
        let (result, events) = peer(&init, "", false).await;
        assert!(result.unwrap_err().to_string().contains(hint), "{field}");
        assert!(
            !events.iter().any(|s| matches!(s, Signal::Session(_))),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn stale_preinit_messages_cannot_bind_a_session_or_consume_live_event_ids() {
    let init = HELLO.replace("send(type=\"system\",subtype=\"init\",session_id=\"main\"",
        r#"send(type="system",subtype="init",agent_id="child",session_id="stale",model="other",uuid="init")
reply(text("OLD"),session_id="stale",uuid="reply")
reply(text("OLD"),session_id="child",parent="tool")
task("started",session_id="stale",task_id="OLD",tool_use_id="OLD",task_type="local_agent",description="OLD")
send(type="result",agent_id="child",session_id="stale",result="OLD",usage=dict(input_tokens=999,output_tokens=999))
send(type="rate_limit_event",session_id="stale",rate_limit_info=dict(rateLimitType="five_hour",status="OLD",utilization=0.25))
send(type="system",subtype="init",session_id="main",uuid="init""#);
    let (result,events)=peer(&init,r#"
send(type="system",subtype="init",session_id="main",model="example",cwd=os.getcwd(),permissionMode="manual")
reply(text("Current"),session_id="main",uuid="reply")
"#,false).await;
    result.unwrap();
    let sessions: Vec<_> = events
        .iter()
        .filter_map(|s| {
            if let Signal::Session(id) = s {
                Some(id.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(sessions, ["main"]);
    assert!(!format!("{events:?}").contains("OLD"));
    assert!(
        events
            .iter()
            .any(|s| matches!(s, Signal::Text(text) if text=="Current"))
    );
    assert!(!events.iter().any(|s| matches!(s, Signal::Limits(_))));
}

#[tokio::test]
async fn terminal_preinit_failures_keep_diagnostics_without_binding_unverified_sessions() {
    let init = HELLO
        .split_once("send(type=\"system\",subtype=\"init\"")
        .unwrap()
        .0;
    for (body, hint) in [
        (
            r#"send(type="result",session_id="stale",api_error_status=401,is_error=True)"#,
            "sign-in expired",
        ),
        (
            r#"send(type="result",session_id="stale",api_error_status=429,is_error=True)"#,
            "rate limit",
        ),
        (
            r#"send(type="system",session_id="stale",subtype="session_writes_lost")"#,
            "could not save",
        ),
        (
            r#"send(type="result",session_id="stale",subtype="success",is_error=False,result="OLD")"#,
            "did not verify",
        ),
    ] {
        let (result, events) = peer(init, body, false).await;
        assert!(result.unwrap_err().to_string().contains(hint), "{body}");
        assert!(!events.iter().any(|s| matches!(
            s,
            Signal::Session(_)
                | Signal::Activity(_)
                | Signal::Text(_)
                | Signal::Answer(_)
                | Signal::Limits(_)
                | Signal::Usage(_)
        )));
    }
}

#[tokio::test]
async fn late_data_from_another_session_stops_before_history_or_usage_changes() {
    let (result, events) = play(
        r#"reply(text("OLD"),session_id="stale",usage_report=dict(rate_limits=dict(limits=[])))"#,
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("unexpected session")
    );
    assert!(!format!("{events:?}").contains("OLD"));
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Limits(_) | Signal::Usage(_)))
    );
}

#[tokio::test]
async fn malformed_versions_never_reach_the_catalog_or_diagnostics() {
    for version in ["PRIVATE-DIAGNOSTIC", "2.1.PRIVATE-DIAGNOSTIC"] {
        let init = HELLO.replace("2.1.358", version);
        let (result, events) = peer(&init, "", false).await;
        let error = result.unwrap_err();
        assert!(error.to_string().contains("control protocol"));
        assert!(!format!("{error:#} {events:?}").contains("PRIVATE-DIAGNOSTIC"));
    }
}
