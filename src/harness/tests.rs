//! Offline executable peers. They validate the wire and emit real interleaved JSON lines.
use super::*;
use std::sync::Mutex;

const PRELUDE: &str = r#"
import sys, json, os
def read(): return json.loads(input())
def send(**msg): print(json.dumps(msg), flush=True)
def expect(method):
    msg=read()
    assert msg["method"]==method, msg
    return msg
def reply(req, **data): send(id=req["id"], result=data)
def event(name, **data): send(method=name, params=dict(threadId="previous", **data))
"#;

const CODEX: &str = r#"
reply(expect("initialize"),userAgent="mark")
expect("initialized")
reply(expect("account/read"),account=dict(type="chatgpt"))
reply(expect("model/list"),data=[],nextCursor="next")
req=expect("model/list")
assert req["params"]["cursor"]=="next"
reply(req,data=[dict(model="example",supportedReasoningEfforts=[dict(reasoningEffort="high")],inputModalities=["image"])])
req=expect("thread/resume")
p=req["params"]
assert p["threadId"]=="previous" and p["cwd"]==os.getcwd() and p["sandbox"]=="workspace-write"
sandbox=dict(type="workspaceWrite", writableRoots=[], networkAccess=False, excludeSlashTmp=True, excludeTmpdirEnvVar=True)
reply(req,thread=dict(id="previous"),sandbox=sandbox,model="example",modelProvider="openai",reasoningEffort="high",cwd=os.getcwd(),approvalPolicy="on-request",approvalsReviewer="user")
p=expect("turn/start")["params"]
assert p["sandboxPolicy"]==sandbox and p["input"][0]["text"]=="Review"
assert p["input"][1]=={"type":"image","url":"data:image/png;base64,"+sys.argv[1]}
send(id=31,result=dict(turn=dict(id="active")))
event("item/agentMessage/delta",delta="stale",turnId="old")
event("item/agentMessage/delta",delta="Hello",turnId="active",itemId="chunk")
"#;

const CLAUDE: &str = r#"
assert "--resume" in sys.argv and sys.argv[sys.argv.index("--resume")+1]=="previous"
assert "--dangerously-skip-permissions" not in sys.argv
msg=read()
assert msg["request"]["subtype"]=="initialize"
hello=dict(claude_code_version="2.1.358",current_permission_mode="default",
    account=dict(subscriptionType="Claude Pro",apiProvider="firstParty"),
    models=[dict(resolvedModel="example",supportedEffortLevels=["high"])])
send(type="control_response",response=dict(request_id=msg["request_id"],subtype="success",response=hello))
p=read()
assert p["message"]["content"][1]["source"]["data"]==sys.argv[1]
send(type="system",subtype="init",session_id="previous",model="example",permissionMode="default")
send(type="stream_event",event=dict(type="content_block_delta",delta=dict(type="text_delta",text="Hello")))
send(type="assistant",message=dict(content=[dict(type="text",text="Hello")]))
"#;

async fn play(provider: Provider, script: &str, stop: bool) -> (Result<String>, Vec<Signal>) {
    let cwd = tempfile::tempdir().unwrap();
    let path = cwd.path().join("test.png");
    fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    let turn = Turn {
        options: Default::default(),
        provider,
        cwd: cwd.path().canonicalize().unwrap(),
        prompt: "Review".into(),
        session: Some("previous".into()),
        model: "example".into(),
        effort: "high".into(),
        images: vec![path],
    };
    let imgs = read_images(&turn).unwrap();
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args(["-I", "-c", &format!("{PRELUDE}\n{script}"), &imgs[0]])
        .current_dir(&turn.cwd);
    let (tx, mut controls) = mpsc::unbounded_channel();
    let events = Mutex::new(Vec::new());
    let emit = |v: Signal| {
        match &v {
            Signal::Approval(key, _) => {
                tx.send(Control::Decide("expired".into(), true)).unwrap();
                tx.send(Control::Decide(key.clone(), true)).unwrap();
            }
            Signal::Text(_) if stop => tx.send(Control::Stop).unwrap(),
            Signal::Text(_) if provider == Provider::Codex => {
                tx.send(Control::Steer("Check hover".into())).unwrap()
            }
            _ => {}
        }
        events.lock().unwrap().push(v)
    };
    let result = timeout(
        Duration::from_secs(8),
        drive(cmd, provider, Some(&turn), &imgs, &emit, &mut controls),
    )
    .await
    .expect("test provider stalled");
    if stop {
        assert!(
            cwd.path().join("interrupted").exists(),
            "missing stop frame"
        );
    }
    (result, events.into_inner().unwrap())
}

fn check(events: &[Signal]) {
    assert_eq!(
        events
            .iter()
            .filter_map(|s| if let Signal::Text(v) = s {
                Some(v.as_str())
            } else {
                None
            })
            .collect::<Vec<_>>(),
        ["Hello"]
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Signal::Session(id) if id=="previous"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Signal::Status(s) if s=="Approval expired"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Signal::Approval(_,desc) if desc.contains("pwd")))
    );
}

#[tokio::test]
async fn codex_resume_stream_steer_and_approve_once() {
    let tail = r#"
req=expect("turn/steer")
assert req["params"]["expectedTurnId"]=="active"
reply(req,turnId="active")
event("item/completed",turnId="active",item={"id":"chunk","type":"agentMessage","text":"Hello"})
send(id=22,method="item/permissions/requestApproval",params=dict(threadId="previous",turnId="active"))
assert read()["result"]["permissions"]=={}
send(id="tool-id",method="item/commandExecution/requestApproval",params=dict(threadId="previous",turnId="active",command="pwd",cwd=os.getcwd()))
assert read()==dict(id="tool-id",result=dict(decision="accept"))
event("turn/completed",turn=dict(id="active",status="completed"))
"#;
    let (r, events) = play(Provider::Codex, &format!("{CODEX}{tail}"), false).await;
    r.unwrap();
    check(&events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Signal::Status(s) if s=="Steering delivered"))
    );
}

#[tokio::test]
async fn claude_resume_and_permission_callback() {
    let tail = r#"
send(type="control_request",request_id="auth",request=dict(subtype="can_use_tool",tool_name="Bash",input=dict(command="pwd"),tool_use_id="one"))
r=read()["response"]
assert r["request_id"]=="auth" and r["response"]["updatedInput"]==dict(command="pwd") and r["response"]["behavior"]=="allow"
send(type="result",subtype="success",is_error=False,result="Hello",permission_denials=[])
"#;
    let (r, events) = play(Provider::Claude, &format!("{CLAUDE}{tail}"), false).await;
    r.unwrap();
    check(&events);
}

#[tokio::test]
async fn both_providers_receive_interrupt_before_shutdown() {
    for (provider, script, check) in [
        (
            Provider::Claude,
            CLAUDE,
            r#"assert read()["request"]["subtype"]=="interrupt""#,
        ),
        (
            Provider::Codex,
            CODEX,
            r#"assert expect("turn/interrupt")["params"]["turnId"]=="active""#,
        ),
    ] {
        let body = format!("{script}\n{check}\nopen('interrupted','w').close()\n");
        let (r, _) = play(provider, &body, true).await;
        assert!(r.unwrap_err().to_string().contains("stopped"));
    }
}

#[tokio::test]
async fn reject_billing_drift_and_false_success() {
    let paid = CODEX.replace("chatgpt", "apiKey");
    let (r, _) = play(Provider::Codex, &paid, false).await;
    assert!(r.unwrap_err().to_string().contains("API key"));
    let (r, _) = play(
        Provider::Claude,
        &CLAUDE.replace("firstParty", "bedrock"),
        false,
    )
    .await;
    assert!(r.unwrap_err().to_string().contains("subscription"));
    let (r, _) = play(
        Provider::Codex,
        &CODEX.replace("writableRoots=[]", "writableRoots=['/tmp']"),
        false,
    )
    .await;
    assert!(r.unwrap_err().to_string().contains("sandbox"));
    let (r, _) = play(Provider::Claude, CLAUDE, false).await;
    assert!(r.unwrap_err().to_string().contains("before completion"));
    let denied = format!(
        "{CLAUDE}\nsend(type='result',subtype='success',is_error=False,permission_denials=[{{}}])"
    );
    let (r, _) = play(Provider::Claude, &denied, false).await;
    assert!(r.unwrap_err().to_string().contains("denied"));
}

#[test]
#[ignore = "requires Bubblewrap and Linux user namespaces"]
fn sandbox_preserves_the_owner_file() {
    let tmp = tempfile::tempdir_in(env::current_dir().unwrap()).unwrap();
    let root = tmp.path().join("state");
    let draft = root.join("draft");
    fs::create_dir_all(&draft).unwrap();
    let other = tmp.path().join("owner");
    fs::write(&other, "original").unwrap();
    std::os::unix::fs::symlink(&other, draft.join("alias")).unwrap();
    let (mut cmd, _) = isolated(&draft, &root.join("session"), &root, false).unwrap();
    cmd.args([
        "--",
        "/bin/sh",
        "-c",
        "echo yes > local && ! echo changed > alias && ! echo changed > \"$1\"",
        "fixture",
    ])
    .arg(&other);
    let cmd = cmd.into_std().output().unwrap();
    assert!(
        cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&cmd.stderr)
    );
    assert_eq!(fs::read_to_string(other).unwrap(), "original");
    assert!(draft.join("local").is_file());
    let (mut review, _) = isolated(&draft, &root.join("session"), &root, true).unwrap();
    review.args([
        "--",
        "/bin/sh",
        "-c",
        "test -r local && ! echo edited > local && ! touch created",
    ]);
    assert!(review.into_std().output().unwrap().status.success());
    assert_eq!(fs::read_to_string(draft.join("local")).unwrap(), "yes\n");
}

#[test]
fn parallel_tool_requests_are_serialized_and_answers_are_single_use() {
    let queue = Mutex::new(Vec::new());
    let withdrawn = Mutex::new(0);
    let emit = |e| match e {
        Signal::Approval(key, question) => queue.lock().unwrap().push((key, question)),
        Signal::Withdrawn => *withdrawn.lock().unwrap() += 1,
        _ => {}
    };
    let mut tickets = Approvals::new();
    tickets.ask("first".into(), "pwd".into(), 1, &emit).unwrap();
    tickets.ask("second".into(), "ls".into(), 2, &emit).unwrap();
    assert_eq!(queue.lock().unwrap().len(), 1);
    let key = queue.lock().unwrap()[0].0.clone();
    assert_eq!(tickets.resolve("wrong", &emit), None);
    assert_eq!(tickets.resolve(&key, &emit), Some(1));
    assert_eq!(tickets.resolve(&key, &emit), None);
    assert_eq!(queue.lock().unwrap()[1].1, "ls");
    assert!(tickets.ask("first".into(), "pwd".into(), 1, &emit).is_err());
    tickets.cancel(|id| *id == 2, &emit);
    assert!(tickets.pending.is_empty());
    assert_eq!(*withdrawn.lock().unwrap(), 1);
}

#[tokio::test]
async fn malformed_reply_does_not_log_private_protocol_content() {
    let (result, _) = play(
        Provider::Codex,
        "read();print('private-data',flush=True)",
        false,
    )
    .await;
    let message = format!("{:#}", result.unwrap_err());
    assert!(message.contains("Invalid provider JSON"));
    assert!(!message.contains("private-data"));
}

#[tokio::test]
async fn closed_control_channel_stops_before_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().current_dir(dir.path()).args([
        "-I",
        "-c",
        "import sys\nif sys.stdin.readline():open('unexpected','w').close()",
    ]);
    let turn = Turn {
        options: Default::default(),
        provider: Provider::Codex,
        cwd: dir.path().to_owned(),
        prompt: "screen".into(),
        session: None,
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
    };
    let (tx, controls) = mpsc::unbounded_channel();
    drop(tx);
    let error = fixture(cmd, turn, |_| {}, controls).await.unwrap_err();
    assert!(error.to_string().contains("Stopped before sending"));
    assert!(!dir.path().join("unexpected").exists());
}

#[test]
#[ignore = "requires Bubblewrap and Linux user namespaces"]
fn local_agent_and_child_write_checkout_but_not_git_or_neighbors() -> Result<()> {
    // The launcher gives /tmp a private tmpfs. Use an ordinary host path
    // so the sibling-file check exercises the actual read-only bind.
    let dir = tempfile::tempdir_in(env::current_dir()?)?;
    let repo = dir.path().join("project");
    let state = dir.path().join("mark-state");
    fs::create_dir(&repo)?;
    fs::create_dir(&state)?;
    crate::tests::init(&repo)?;
    let parent = dir.path().join("unrelated");
    fs::write(&parent, "owner")?;
    std::os::unix::fs::symlink(&parent, repo.join("escape"))?;
    fs::write(repo.join("model.ts"), "unsaved")?;
    let (mut cmd, _) = isolated(&repo, &state.join("client"), &state, false)?;
    cmd.args([
        "--",
        "/bin/sh",
        "-ec",
        r#"
        test "$(git rev-parse --show-toplevel)" = "$PWD"
        test "$(cat model.ts)" = unsaved
        echo agent > parent.txt
        /bin/sh -ec 'test "$(cat parent.txt)" = agent; echo child > model.ts'
        test "$(cat model.ts)" = child
        ! touch .git/unsafe
        ! echo changed > escape
    "#,
    ]);
    let result = cmd.into_std().output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(repo.join("model.ts"))?, "child\n");
    assert_eq!(fs::read_to_string(parent)?, "owner");
    assert!(!repo.join(".git/unsafe").exists());
    let (mut review, _) = isolated(&repo, &state.join("client"), &state, true)?;
    review.args(["--", "/bin/sh", "-c", "test -r model.ts && ! touch changed"]);
    assert!(review.into_std().output()?.status.success());
    assert!(!repo.join("changed").exists());
    assert!(validate_checkout(&repo, &repo.join("state")).is_err());
    assert!(validate_checkout(&repo.join("styles"), &state).is_err());
    Ok(())
}
