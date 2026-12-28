//! Offline executable peers. They validate the wire and emit real interleaved JSON lines.
use super::*;
use std::sync::Mutex;

pub(super) async fn standalone_client(provider: Provider) -> Result<Option<PathBuf>> {
    if !installed(provider)
        || !Path::new("/usr/bin/bwrap").is_file()
        || !Path::new("/usr/bin/python3").is_file()
    {
        eprintln!("Offline client fixture requires {provider:?}, Bubblewrap and Python 3");
        return Ok(None);
    }
    if !Command::new("/usr/bin/bwrap")
        .env_clear()
        .args([
            "--unshare-all",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/lib",
            "/lib",
            "--",
            "/usr/bin/true",
        ])
        .stderr(Stdio::null())
        .status()
        .await?
        .success()
    {
        eprintln!("Offline client fixture requires Linux user and network namespaces");
        return Ok(None);
    }
    let binary = find(provider)?.canonicalize()?;
    let mut magic = [0; 4];
    if fs::File::open(&binary)?.read_exact(&mut magic).is_err() || &magic != b"\x7fELF" {
        eprintln!("Offline fixtures require standalone {provider:?} for Linux");
        return Ok(None);
    }
    Ok(Some(binary))
}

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
        options: TurnOptions {
            interactive: true,
            ..Default::default()
        },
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
    let (mut cmd, _) = isolated(
        Provider::Codex,
        &draft,
        &root.join("session"),
        &root,
        &TurnOptions::default(),
    )
    .unwrap();
    cmd.args([
        "--",
        "/bin/sh",
        "-c",
        "echo yes > local && ! echo changed > alias && ! echo changed > \"$1\" && test ! -w \"$2\"",
        "fixture",
    ])
    .arg(&other)
    .arg(&root);
    let cmd = cmd.into_std().output().unwrap();
    assert!(
        cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&cmd.stderr)
    );
    assert_eq!(fs::read_to_string(other).unwrap(), "original");
    assert!(draft.join("local").is_file());
    let (mut review, _) = isolated(
        Provider::Codex,
        &draft,
        &root.join("session"),
        &root,
        &TurnOptions {
            read_only: true,
            ..Default::default()
        },
    )
    .unwrap();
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
    let (mut cmd, _) = isolated(
        Provider::Codex,
        &repo,
        &state.join("client"),
        &state,
        &TurnOptions::default(),
    )?;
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
    let (mut review, _) = isolated(
        Provider::Codex,
        &repo,
        &state.join("client"),
        &state,
        &TurnOptions {
            read_only: true,
            ..Default::default()
        },
    )?;
    review.args(["--", "/bin/sh", "-c", "test -r model.ts && ! touch changed"]);
    assert!(review.into_std().output()?.status.success());
    // Opus sees the current working tree with the same protections as Astra.
    let (mut opus, _) = isolated(
        Provider::Claude,
        &repo,
        &state.join("review"),
        &state,
        &TurnOptions {
            delegate: Some(delegation::Role::DesignReview),
            ..Default::default()
        },
    )?;
    opus.args([
        "--",
        "/bin/sh",
        "-ec",
        r#"test "$PWD" = "$1"
        test "$(cat model.ts)" = child
        echo opus >> model.ts
        ! touch .git/unsafe
        ! echo changed > escape"#,
        "verify",
    ])
    .arg(&repo);
    let result = opus.into_std().output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(repo.join("model.ts"))?, "child\nopus\n");
    assert_eq!(fs::read_to_string(repo.join("escape"))?, "owner");
    assert!(!repo.join(".git/unsafe").exists());
    assert!(!repo.join("changed").exists());
    assert!(validate_checkout(&repo, &repo.join("state")).is_err());
    assert!(validate_checkout(&repo.join("styles"), &state).is_err());
    Ok(())
}

fn saved_turn(cwd: &Path) -> Turn {
    Turn {
        provider: Provider::Claude,
        cwd: cwd.to_owned(),
        prompt: "Fixture message that must stay local".into(),
        session: Some("previous".into()),
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
        options: TurnOptions {
            account: account_id(Provider::Claude, &["owner@example.invalid", ""]),
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn claude_checks_ownership_and_model_before_loading_a_saved_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let turn = saved_turn(dir.path());
    let (tx, mut controls) = mpsc::unbounded_channel();
    let probe = |account, model: &str| {
        std::future::ready(Ok(Catalog {
            account,
            source: "Claude".into(),
            models: vec![Model {
                id: model.into(),
                efforts: vec!["high".into()],
                ..Default::default()
            }],
        }))
    };
    let emit = |_: Signal| panic!("Unexpected dispatch during account discovery");
    for account in [
        None,
        account_id(Provider::Claude, &["another@example.invalid", ""]),
    ] {
        let err = preflight_claude(&turn, probe(account, "example"), &emit, &mut controls)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("account changed"));
    }
    let old_model = probe(turn.options.account.clone(), "replacement");
    let err = preflight_claude(&turn, old_model, &emit, &mut controls)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("catalog"));
    preflight_claude(
        &turn,
        probe(turn.options.account.clone(), "example"),
        &emit,
        &mut controls,
    )
    .await?;
    tx.send(Control::Stop).unwrap();
    let err = preflight_claude(&turn, std::future::pending(), &emit, &mut controls)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Stopped before loading"));
    Ok(())
}

#[tokio::test]
async fn account_change_between_preflight_and_handshake_blocks_delivery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let turn = saved_turn(dir.path());
    let mut cmd = Command::new("/usr/bin/python3");
    let peer = CLAUDE.split_once("p=read()").unwrap().0.replace(
        "apiProvider=\"firstParty\"",
        "apiProvider=\"firstParty\",email=\"other@example.invalid\"",
    );
    cmd.env_clear().current_dir(dir.path()).args([
        "-I",
        "-c",
        &format!("{PRELUDE}\n{peer}\nif sys.stdin.readline():open('unexpected','w').close()"),
    ]);
    let (_tx, controls) = mpsc::unbounded_channel();
    let result = fixture(
        cmd,
        turn,
        |_| panic!("Wrong subscription should fail before sending"),
        controls,
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("account changed"));
    assert!(!dir.path().join("unexpected").exists());
    Ok(())
}

#[tokio::test]
async fn a_save_during_login_invalidates_images_before_the_dispatch_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path();
    crate::tests::init(cwd)?;
    let mut turn = saved_turn(cwd);
    let revision = crate::snapshot::digest(&crate::snapshot::stable(cwd, cwd)?);
    turn.options.image_revision = Some(revision);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |v: Signal| {
        let Signal::BeforeSend(receipt) = v else {
            panic!("Unexpected signal")
        };
        tx.send(()).unwrap();
        receipt.send(()).unwrap();
    };
    before_send(&turn, &emit).await?;
    rx.try_recv().unwrap();
    fs::write(cwd.join("model.ts"), "export const step = 11")?;
    let err = before_send(&turn, &emit).await.unwrap_err();
    assert!(err.to_string().contains("files changed"));
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn manual_attachment_survives_unsupported_or_rejected_submissions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let image = dir.path().join("pair.png");
    let bytes = b"\x89PNG\r\n\x1a\nfirst";
    fs::write(&image, bytes)?;
    let mut turn = saved_turn(dir.path());
    turn.options.account = None;
    turn.options.attachment = Some(SingleView::open(&image)?);
    turn.images.push(image.clone());
    turn.provider = Provider::OpenCode;
    let (_tx, mut rx) = mpsc::unbounded_channel();
    let images = read_images(&turn)?;
    let err = drive(
        Command::new("must-not-run"),
        Provider::OpenCode,
        Some(&turn),
        &images,
        &|_| panic!("Unexpected dispatch"),
        &mut rx,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("cannot send these images"));
    assert_eq!(fs::read(&image)?, bytes);
    turn.provider = Provider::Claude;
    before_send(&turn, &|_| {}).await.unwrap_err();
    assert_eq!(fs::read(&image)?, bytes);
    let replacement = dir.path().join("other.png");
    fs::write(&replacement, bytes)?;
    fs::rename(replacement, &image)?;
    before_send(&turn, &|_| panic!("May not send a retaken capture"))
        .await
        .unwrap_err();
    assert_eq!(fs::read(&image)?, bytes);
    turn.options.attachment = Some(SingleView::open(&image)?);
    before_send(&turn, &|signal| {
        let Signal::BeforeSend(ack) = signal else {
            panic!("Unexpected signal")
        };
        ack.send(()).unwrap();
    })
    .await?;
    assert!(!image.exists());
    let id = turn.options.dispatch_id.unwrap();
    assert_eq!(fs::read(dir.path().join(format!("{id}.png")))?, bytes);
    Ok(())
}

#[tokio::test]
async fn replaced_checkout_after_login_is_blocked_before_the_dispatch_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir(&root)?;
    crate::tests::init(&root)?;
    let project = crate::project::Project::folder(&root)?;
    let turn = Turn {
        provider: Provider::Codex,
        cwd: root.clone(),
        prompt: "Save this edit".into(),
        session: Some("session".into()),
        model: "example".into(),
        effort: "high".into(),
        images: vec![],
        options: TurnOptions {
            checkout: project.checkout(),
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
    };
    fs::rename(&root, dir.path().join("old"))?;
    fs::create_dir(&root)?;
    crate::tests::init(&root)?;
    let error = before_send(&turn, &|_| panic!("receipt must not be sent"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("checkout changed"), "{error:#}");
    Ok(())
}

#[test]
fn image_review_rejects_reuse_extensions_and_provider_controls() -> Result<()> {
    let mut turn = Turn {
        options: TurnOptions {
            read_only: true,
            ..Default::default()
        },
        provider: Provider::Codex,
        cwd: "/fixture".into(),
        session: None,
        model: "test".into(),
        effort: "high".into(),
        prompt: "Compare two views".into(),
        images: vec!["/private/a.png".into()],
    };
    validate_scope(&turn)?;
    turn.session = Some("previous".into());
    assert!(validate_scope(&turn).is_err());
    turn.session = None;
    turn.options.skill = Some(("editor".into(), "/fixture/SKILL.md".into()));
    assert!(validate_scope(&turn).is_err());
    turn.options.skill = None;
    turn.options.mcp = Some(("tool".into(), "call".into()));
    assert!(validate_scope(&turn).is_err());
    turn.options.mcp = None;
    turn.options.operation = NativeOperation::Compact;
    assert!(validate_scope(&turn).is_err());
    turn.options.operation = NativeOperation::Message;
    turn.provider = Provider::Claude;
    validate_scope(&turn)?;
    turn.provider = Provider::OpenCode;
    assert!(validate_scope(&turn).is_err());
    turn.provider = Provider::Claude;
    turn.images.clear();
    assert!(validate_scope(&turn).is_err());
    Ok(())
}

#[test]
#[ignore = "requires Bubblewrap and Linux user namespaces"]
fn uploads_only_expose_sent_copies_read_only_across_clients_and_live_children() -> Result<()> {
    use std::io::{BufRead, Write};
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let state = temp.path().join("mark-state");
    fs::create_dir(&repo)?;
    fs::create_dir(&state)?;
    crate::tests::init(&repo)?;
    let source = temp.path().join("owner notes.txt");
    for provider in Provider::ALL {
        let scope =
            crate::uploads::Scope::in_root(&state, "project", "thread", provider.program())?;
        fs::write(&source, "selected")?;
        let sent = scope.stage(std::slice::from_ref(&source))?;
        let draft = scope.stage(std::slice::from_ref(&source))?;
        let late = scope.stage(std::slice::from_ref(&source))?;
        scope.publish(&sent)?;
        fs::write(&source, "newer")?;
        let (mut cmd, _) = isolated(
            provider,
            &repo,
            &state.join("worker"),
            &state,
            &TurnOptions {
                uploads: Some(std::sync::Arc::new(scope.clone())),
                ..Default::default()
            },
        )?;
        cmd.args([
            "--",
            "/bin/sh",
            "-ec",
            r#"
            test "$(cat "$1")" = selected
            test ! -e "$2"
            test ! -e "$3"
            ! echo overwritten > "$1"
            ! touch /tmp/mark-uploads/unauthorized
            ! touch .git/upload
            echo ready
            read trigger
            /bin/sh -ec 'test "$(cat "$1")" = selected && test ! -e "$2"' child "$3" "$2"
        "#,
            "probe",
            &sent,
            &draft,
            &late,
        ]);
        let mut child = cmd
            .into_std()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut ready = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready)?;
        assert_eq!(ready, "ready\n", "{provider:?}");
        scope.publish(&late)?;
        writeln!(child.stdin.take().unwrap(), "continue")?;
        assert!(child.wait()?.success(), "{provider:?}");
        assert_eq!(fs::read_to_string(&scope.published(&sent)?[0])?, "selected");
        assert_eq!(fs::read_to_string(&source)?, "newer");
    }
    Ok(())
}

#[test]
#[ignore = "requires Bubblewrap and Linux user namespaces"]
fn design_comparison_reads_live_checkout_and_writes_only_proposals() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let state = temp.path().join("state");
    fs::create_dir(&repo)?;
    fs::create_dir(&state)?;
    crate::tests::init(&repo)?;
    fs::write(repo.join("button.tsx"), "Astra")?;
    let output = tempfile::Builder::new()
        .prefix("design-output-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&state)?;
    fs::create_dir_all(output.path().join("mounts/.mark-proposal"))?;
    fs::create_dir(output.path().join("files"))?;
    let scope = crate::uploads::Scope::in_root(&state, "p", "c", "t")?;
    scope.publish_goal("Build a button")?;
    let (mut cmd, _) = isolated(
        Provider::Claude,
        &repo,
        &state.join("worker"),
        &state,
        &TurnOptions {
            delegate: Some(delegation::Role::DesignReview),
            design_output: Some(output.path().into()),
            uploads: Some(std::sync::Arc::new(scope)),
            ..Default::default()
        },
    )?;
    cmd.args([
        "--",
        "/bin/sh",
        "-ec",
        r#"
        test "$(cat button.tsx)" = Astra
        test "$(cat "$1")" = 'Build a button'
        ! echo wrong > "$1"
        ! echo wrong > button.tsx
        ! touch .git/wrong
        printf Opus > .mark-proposal/button.tsx
    "#,
        "probe",
        &crate::uploads::goal_path("Build a button"),
    ]);
    let result = cmd.into_std().output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(repo.join("button.tsx"))?, "Astra");
    assert!(!repo.join(".mark-proposal").exists());
    assert_eq!(
        fs::read_to_string(output.path().join("files/button.tsx"))?,
        "Opus"
    );
    Ok(())
}
