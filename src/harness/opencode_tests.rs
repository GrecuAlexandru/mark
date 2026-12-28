//! Offline Agent Client Protocol peers for OpenCode, shaped after what
//! version 2.6.7 sends. No provider, account or network.
use super::*;
use std::sync::Mutex;

const HELLO: &str = r#"
import json, sys, os
def read(): return json.loads(input())
def send(**msg): print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)
def expect(method):
    r=read(); assert r["method"]==method, r
    return r
def reply(r, **result): send(id=r["id"], result=result)
def update(what, **data):
    send(method="session/update", params=dict(sessionId="ses_main", update=dict(sessionUpdate=what, **data)))
def say(id, text, **data): update("agent_message_chunk", messageId=id, content=dict(type="text", text=text), **data)
def think(id): update("agent_thought_chunk", messageId=id, content=dict(type="text", text="HIDDEN"))
def tool(id, status, **data): update("tool_call_update", toolCallId=id, status=status, **data)
def call(id, name, kind): update("tool_call", toolCallId=id, name=name, title=name, kind=kind, status="pending", rawInput={}, locations=[])
def out(text): return dict(type="content", content=dict(type="text", text=text))
def ask(id, call, options=("once","always","reject")):
    kinds=dict(once="allow_once", always="allow_always", reject="reject_once")
    send(id=id, method="session/request_permission", params=dict(sessionId="ses_main", toolCall=call,
         options=[dict(optionId=o, kind=kinds[o], name=o) for o in options]))
    r=read(); assert r["id"]==id, r
    return r["result"]["outcome"]["optionId"]
MODELS=["opencode/big-pickle","opencode/iceman-free","opencode-go/kimi-k3"]
state=dict(model=MODELS[0], effort="default")
def options():
    o=[dict(id="model", currentValue=state["model"], options=[dict(value=m, name="OpenCode / "+m.split("/")[1]) for m in MODELS]),
       dict(id="mode", currentValue="build", options=[dict(value="build"), dict(value="plan")])]
    if state["model"].startswith("opencode-go"):
        o.append(dict(id="effort", currentValue=state["effort"], options=[dict(value=v) for v in ("default","low","high")]))
    return o
def configure():
    r=expect("session/set_config_option"); p=r["params"]
    state[p["configId"]]=p["value"]; reply(r, configOptions=options())
assert sys.argv[-2:]==["opencode","acp"]
r=expect("initialize")
assert r["params"]["clientCapabilities"]["session"]["compaction"]=={}
assert r["params"]["clientCapabilities"]["_meta"]["opencode/child-session-updates"] is True
reply(r, protocolVersion=1, agentInfo=dict(name="OpenCode", version="2.6.7"),
      agentCapabilities=dict(promptCapabilities=dict(image=True)))
r=read()
assert r["params"]["mcpServers"]==[]
assert "sessionId" not in r["params"] or r["method"]=="session/resume"
reply(r, sessionId="ses_main", configOptions=options())
"#;
const READY: &str = r#"
configure(); configure()
prompt=expect("session/prompt")
assert prompt["params"]["prompt"]==[dict(type="text", text="Review")]
"#;
const END: &str = r#"
reply(prompt, stopReason="end_turn", usage=dict(inputTokens=600, outputTokens=60, thoughtTokens=20, cachedReadTokens=400, totalTokens=1080))
"#;

fn python(script: &str, dir: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear().args(["-I", "-c", script]).current_dir(dir);
    cmd
}

async fn play_as(script: &str, allow: bool, edit: impl Fn(&mut Turn)) -> (Result<()>, Vec<Signal>) {
    exchange(HELLO, script, allow, edit).await
}

async fn exchange(
    hello: &str,
    script: &str,
    allow: bool,
    edit: impl Fn(&mut Turn),
) -> (Result<()>, Vec<Signal>) {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = Turn {
        options: Default::default(),
        provider: Provider::OpenCode,
        cwd: dir.path().canonicalize().unwrap(),
        prompt: "Review".into(),
        session: None,
        model: "opencode-go/kimi-k3".into(),
        effort: "high".into(),
        images: vec![],
    };
    edit(&mut turn);
    let events = Mutex::new(Vec::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        match &signal {
            Signal::Approval(key, _) => tx.send(Control::Decide(key.clone(), allow)).unwrap(),
            Signal::Text(text) if text == "STOP" => tx.send(Control::Stop).unwrap(),
            _ => {}
        }
        events.lock().unwrap().push(signal);
    };
    let result = timeout(
        Duration::from_secs(8),
        drive(
            python(&format!("{hello}\n{script}"), &turn.cwd),
            turn.provider,
            Some(&turn),
            &[],
            &emit,
            &mut rx,
        ),
    )
    .await
    .expect("test provider stalled");
    (result.map(|_| ()), events.into_inner().unwrap())
}
async fn play(script: &str, allow: bool) -> (Result<()>, Vec<Signal>) {
    play_as(script, allow, |turn| turn.options.interactive = true).await
}

#[tokio::test]
async fn upload_keeps_its_file_reference_and_only_inlines_png_when_acp_offers_images() {
    let text = "Review /tmp/mark-uploads/00000000000000000000000000000000/example.png";
    for (capability, count) in [("image=True", 2), ("image=False", 1), ("", 1)] {
        let hello = HELLO.replace("image=True", capability);
        let script = format!(
            r#"
import base64, struct
configure(); configure()
prompt=expect("session/prompt")
blocks=prompt["params"]["prompt"]
assert len(blocks) == {count}
assert blocks[0] == dict(type="text", text="{text}")
if len(blocks) == 2:
    image = blocks[1]
    assert image["type"] == "image" and image["mimeType"] == "image/png"
    png = base64.b64decode(image["data"], validate=True)
    assert png[:8] == b"\x89PNG\r\n\x1a\n" and struct.unpack(">II", png[16:24]) == (32,16)
say("m1", "Received")
{END}
"#
        );
        let (result, events) = exchange(&hello, &script, true, |turn| {
            let file = turn.cwd.join("example.png");
            let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAHUlEQVR4nGOQm7aFpohh1IJRC0YtGLVg1IKhYAEA2dvQH602rJwAAAAASUVORK5CYII=").unwrap();
            fs::write(&file, png).unwrap();
            turn.options.files = vec![file];
            turn.prompt = text.into();
        }).await;
        result.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Signal::Answer(s) if s == "Received"))
        );
    }
}

/// The rows a reader ends up with, the way the engine merges them.
fn rows(events: &[Signal]) -> Vec<Activity> {
    let mut rows: Vec<Activity> = Vec::new();
    for event in events {
        let Signal::Activity(a) = event else { continue };
        let Some(row) = rows.iter_mut().find(|r| r.key == a.key) else {
            rows.push(a.clone());
            continue;
        };
        row.status = a.status.clone();
        if a.append {
            row.text.push_str(&a.text);
        } else if !a.text.is_empty() {
            row.text = a.text.clone();
        }
        if !a.title.is_empty() {
            row.title = a.title.clone();
        }
    }
    rows
}

#[tokio::test]
async fn a_turn_reports_messages_tools_and_usage_but_never_its_thoughts() {
    let script = format!(
        r#"{READY}
update("session_info_update", title="Fixture")
think("t1")
say("m1", "Looking "); say("m1", "now.")
call("a", "shell", "execute")
tool("a", "in_progress", rawInput=dict(command="cargo test"))
assert ask(7, dict(toolCallId="a", name="shell", rawInput=dict(command="cargo test")))=="once"
tool("a", "completed", content=[out("2 failed"), out("Exit code: 101")], rawOutput=dict(metadata=dict(exit=101)))
call("b", "edit", "edit")
tool("b", "completed", locations=[dict(path=os.getcwd()+"/src/main.rs")], content=[out("Edited")],
     rawOutput=dict(metadata=dict(files=[dict(file="src/main.rs", patch="@@ -1 +1 @@\n-before\n+after")])))
call("s", "subagent", "think")
tool("s", "in_progress", rawInput=dict(description="Check layout", prompt="Look at the menu"))
child=dict(_meta={{"opencode/child-session": dict(id="ses_child", parentID="ses_main", depth=1, title="Check layout")}})
say("c1", "Layout is fine.", **child)
tool("s", "completed", content=[out("Layout is fine.")])
update("usage_update", used=1200, size=200000)
say("m2", "Done.")
{END}"#
    );
    let (result, events) = play(&script, true).await;
    result.unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    let rows = rows(&events);
    let find = |kind: &str, title: &str| {
        rows.iter()
            .find(|r| r.kind == kind && r.title == title)
            .unwrap_or_else(|| panic!("{kind} {title}: {rows:#?}"))
    };
    let shell = find("command", "cargo test");
    assert!(shell.status.starts_with("failed · Exit 101 · "));
    assert_eq!(shell.text, "2 failed\nExit code 101");
    let edit = find("file", "src/main.rs");
    assert_eq!(edit.text, "@@ -1 +1 @@\n-before\n+after");
    let child = find("subagent", "Subagent · Check layout");
    assert_eq!((&*child.agent, &*child.status), ("Check layout", "ended"));
    assert_eq!(child.actor, "ses_child");
    assert_eq!(
        find("tool", "Delegate · Check layout").text,
        "Layout is fine."
    );
    let said: Vec<_> = rows
        .iter()
        .filter(|r| r.kind == "assistant")
        .map(|r| (&*r.agent, &*r.text, &*r.status))
        .collect();
    assert_eq!(
        said,
        [
            ("", "Looking now.", "done"),
            ("Check layout", "Layout is fine.", "done"),
            ("", "Done.", "done")
        ]
    );
    let main: String = events
        .iter()
        .filter_map(|s| match s {
            Signal::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(main, "Looking now.Done.");
    let answers = events
        .iter()
        .filter_map(|s| match s {
            Signal::Answer(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, ["Done."]);
    let usage = events
        .iter()
        .rev()
        .find_map(|s| match s {
            Signal::Usage(u) if u.total.is_some() => Some(u),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (usage.input, usage.output, usage.total),
        (Some(1000), Some(80), Some(1080))
    );
    assert!(events.iter().any(
        |s| matches!(s, Signal::Usage(u) if u.context_used==Some(1200) && u.context_limit==Some(200_000))
    ));
    assert!(
        events
            .iter()
            .any(|s| matches!(s, Signal::Session(id) if id == "ses_main"))
    );
}

#[test]
fn nested_children_keep_their_own_ids_and_never_bill_the_parent() {
    let events = Mutex::new(Vec::new());
    let emit = |signal| events.lock().unwrap().push(signal);
    let mut feed = Feed::new(Path::new("/project"), "root", &emit);
    let child = |id: &str, parent: &str| {
        json!({"opencode/child-session":{
            "id":id, "parentID":parent, "title":"Review"
        }})
    };
    for (id, parent) in [("inner", "outer"), ("outer", "root")] {
        let metadata = child(id, parent);
        feed.update(
            &json!({"_meta":metadata, "sessionUpdate":"agent_message_chunk",
            "messageId":"same", "content":{"type":"text","text":id}}),
        );
        feed.update(&json!({"_meta":metadata, "sessionUpdate":"tool_call",
            "toolCallId":"same","name":"shell","status":"in_progress","rawInput":{"command":id}}));
        feed.update(
            &json!({"_meta":metadata,"sessionUpdate":"usage_update","used":999,"size":1000}),
        );
    }
    for metadata in [
        child("inner", "wrong"),
        child("root", "inner"),
        child("", "root"),
    ] {
        feed.update(
            &json!({"_meta":metadata, "sessionUpdate":"agent_message_chunk",
            "messageId":"same","content":{"type":"text","text":"HIDDEN"}}),
        );
    }
    for _ in 0..2 {
        feed.update(&json!({"sessionUpdate":"compaction_update","compactionId":"fixed","status":"completed"}));
    }
    feed.finish(
        &json!({"totalTokens":45,"inputTokens":u64::MAX,"cachedReadTokens":2}),
        true,
    );
    let events = events.into_inner().unwrap();
    assert!(!format!("{events:?}").contains("HIDDEN"));
    assert!(!events.iter().any(|e| matches!(e, Signal::Text(_))));
    let list = rows(&events);
    for (id, parent) in [("outer", ""), ("inner", "outer")] {
        let by = |kind| {
            list.iter()
                .find(|row| row.actor == id && row.kind == kind && row.parent == parent)
                .unwrap()
        };
        assert_eq!(by("assistant").text, id);
        assert_eq!(by("command").title, id);
        assert_eq!(by("subagent").status, "ended");
    }
    let counts = events
        .iter()
        .filter_map(|e| match e {
            Signal::Usage(u) => Some((u.context_used, u.input, u.total, u.compactions)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        counts,
        [(None, None, None, Some(1)), (None, None, Some(45), Some(1))]
    );
}

#[tokio::test]
async fn full_access_auto_allows_only_scoped_operations_and_observes_native_compaction() {
    let rules = config(true);
    assert_eq!(rules["compaction"]["auto"], true);
    assert_eq!(rules["permissions"][0]["effect"], "deny");
    for action in [
        "edit",
        "read",
        "glob",
        "grep",
        "shell",
        "subagent",
        "webfetch",
        "websearch",
        "external_directory",
    ] {
        assert!(
            array(&rules["permissions"])
                .iter()
                .any(|r| r["action"] == action && r["effect"] == "allow")
        );
    }
    assert!(
        !array(&rules["permissions"])
            .iter()
            .any(|r| r["effect"] == "ask")
    );
    assert_eq!(rules["policies"], config(false)["policies"]);
    let script = format!(
        r#"{READY}
assert ask(7, dict(toolCallId="a", name="shell", rawInput=dict(command="echo " + "x"*1700)))=="once"
send(id=7,method="session/request_permission",params=dict(sessionId="ses_main",toolCall=dict(toolCallId="a",
     name="shell",rawInput=dict(command="date"))))
child={{"opencode/child-session":dict(id="tester",parentID="ses_main",title="Verify")}}
assert ask(8,dict(toolCallId="b",_meta=child,name="edit",locations=[dict(path=os.getcwd()+"/source.ts")]))=="once"
assert ask(9,dict(toolCallId="c",name="subagent",rawInput=dict(description="Test the source")))=="once"
for _ in range(2):
    update("compaction_update",compactionId="compact-a",status="completed")
say("m1","Done")
{END}"#
    );
    let (result, events) = play_as(&script, false, |_| {}).await;
    result.unwrap();
    assert!(!events.iter().any(|s| matches!(
        s,
        Signal::Denied | Signal::Approval(..) | Signal::Tickets(_)
    )));
    assert!(
        events
            .iter()
            .any(|s| matches!(s,Signal::Usage(u) if u.compactions==Some(1)))
    );
    assert!(
        !events
            .iter()
            .any(|s| matches!(s,Signal::Usage(u) if u.compactions.is_some_and(|n|n>1)))
    );
    let refused = format!(
        r#"{READY}
assert ask(7,dict(toolCallId="a",name="question",rawInput=dict(command="pwd")))=="reject"
assert ask(8,dict(toolCallId="b",name="edit",locations=[dict(path="/etc/hosts")]))=="reject"
assert ask(9,dict(toolCallId="c",name="shell",rawInput=dict(command="pwd")),("always","reject"))=="reject"
assert ask(10,dict(toolCallId="d",name="edit",locations=[dict(path=os.getcwd()+"/.git/config")]))=="reject"
assert ask(11,dict(toolCallId="e",name="edit",locations=[dict(path=os.getcwd()+"/..")]))=="reject"
assert ask(12,dict(toolCallId="f",name="edit",locations=[dict(path=os.getcwd()+"/main.rs"),dict()]))=="reject"
send(id=13, method="session/request_permission", params=dict(sessionId="ses_main",
     toolCall=dict(toolCallId="g",name="shell",rawInput=dict(command="pwd")),
     options=[dict(optionId="yes",kind="allow_once"),dict(optionId="yes",kind="allow_always"),
              dict(optionId="no",kind="reject_once")]))
assert read()["result"]["outcome"]["optionId"]=="no"
{END}"#
    );
    let (result, events) = play_as(&refused, true, |_| {}).await;
    assert!(result.unwrap_err().to_string().contains("declined"));
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Denied))
            .count(),
        7
    );
    assert!(!events.iter().any(|s| matches!(s, Signal::Approval(..))));
}

#[tokio::test]
async fn declining_does_not_authorize_another_turn_and_unknown_requests_are_never_shown() {
    let denied = format!(
        r#"{READY}
call("a", "shell", "execute")
assert ask(7, dict(toolCallId="a", name="shell", rawInput=dict(command="rm -r build")))=="reject"
tool("a", "failed", content=[out("Rejected")])
say("m1", "Incomplete")
reply(prompt, stopReason="cancelled")"#
    );
    let (result, events) = play(&denied, false).await;
    assert!(result.unwrap_err().to_string().contains("declined"));
    assert!(!events.iter().any(|e| matches!(e, Signal::Answer(_))));
    assert!(
        rows(&events)
            .iter()
            .any(|r| r.kind == "command" && r.status == "denied")
    );
    // A tool Mark cannot describe, an edit outside the project, and a request
    // that only offers a permanent answer.
    let unknown = format!(
        r#"{READY}
assert ask(7, dict(toolCallId="a", name="automation_create", rawInput=dict(cron="* * * * *")))=="reject"
assert ask(8, dict(toolCallId="b", name="edit", locations=[dict(path="/etc/hosts")]))=="reject"
assert ask(9, dict(toolCallId="c", name="edit", locations=[dict(path=os.getcwd()+"/../x")]))=="reject"
send(id=10, method="session/request_permission", params=dict(sessionId="ses_main",
     toolCall=dict(toolCallId="d", name="shell", rawInput=dict(command="ls")),
     options=[dict(optionId="always", kind="allow_always", name="Always")]))
assert read()["error"]["code"]==-32601
send(id=11, method="fs/write_text_file", params=dict(path="/etc/hosts", content=""))
assert read()["error"]["code"]==-32601
{END}"#
    );
    let (result, events) = play(&unknown, true).await;
    assert!(result.unwrap_err().to_string().contains("declined"));
    assert!(!events.iter().any(|s| matches!(s, Signal::Approval(..))));
}

#[tokio::test]
async fn retry_events_and_failures_only_keep_allowlisted_diagnostics() {
    let script = format!(
        r#"{READY}
say("m1","unfinished")
update("session_info_update",_meta={{"opencode/retry":dict(error=dict(message="HIDDEN",statusCode=429))}})
send(id=prompt["id"],error=dict(code=-32001,message="HIDDEN",data=dict(statusCode=429)))
"#
    );
    let (result, events) = play(&script, true).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("rate limit") && !error.contains("HIDDEN"));
    assert!(!format!("{events:?}").contains("HIDDEN"));
    assert!(!events.iter().any(|e| matches!(e, Signal::Answer(_))));
}

#[tokio::test]
async fn stopping_cancels_the_prompt_first() {
    let script = format!(
        r#"{READY}
say("m1", "STOP")
assert read()["method"]=="session/cancel"
reply(prompt, stopReason="cancelled")"#
    );
    let (result, _) = play(&script, true).await;
    assert!(result.unwrap_err().to_string().contains("stopped"));
    let cut = format!(r#"{READY} {}"#, "\nreply(prompt, stopReason='cancelled')");
    let (result, _) = play(&cut, true).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("before it finished")
    );
}

#[tokio::test]
async fn nothing_is_sent_with_another_session_model_or_version() {
    for interactive in [true, false] {
        let (result, events) = play_as("", true, |t| {
            t.options.interactive = interactive;
            t.options.read_only = true;
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("visual reviews"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Session(_) | Signal::Approval(..)))
        );
    }
    // Billed by use. The client is not even asked.
    let (result, _) = play_as("", true, |t| t.model = "opencode/big-pickle".into()).await;
    assert!(result.unwrap_err().to_string().contains("billed by use"));
    let (result, _) = play_as("", true, |t| t.model = "opencode-go/gone".into()).await;
    assert!(result.unwrap_err().to_string().contains("catalog"));
    let (result, _) = play_as("configure()", true, |t| t.effort = "ultra".into()).await;
    assert!(result.unwrap_err().to_string().contains("effort"));
    let (result, _) = play_as("", true, |t| t.session = Some("ses_other".into())).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("different session")
    );
    for (version, ok) in [
        ("2.3.0", true),
        ("2.6.7", true),
        ("2.2.9", false),
        ("1.19.6", false),
        ("3.0.0", false),
        ("", false),
    ] {
        assert_eq!(supported(version), ok, "{version}");
    }
}

async fn list(script: &str) -> Result<Catalog> {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = python(&format!("{HELLO}\n{script}"), dir.path());
    arguments(&mut cmd);
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(8), catalog(&mut pipe, dir.path())).await;
    pipe.close().await;
    result.expect("test provider stalled")
}

#[tokio::test]
async fn the_list_holds_what_the_plan_includes_and_cleans_up_after_itself() {
    let found = list(
        r#"
configure(); configure()
r=expect("session/close"); assert r["params"]["sessionId"]=="ses_main"; reply(r)
r=expect("session/delete"); assert r["params"]["sessionId"]=="ses_main"; reply(r)
"#,
    )
    .await
    .unwrap();
    let ids: Vec<_> = found
        .models
        .iter()
        .map(|m| (&*m.id, &*m.name, m.efforts.len(), m.images))
        .collect();
    assert_eq!(
        ids,
        [
            ("opencode-go/kimi-k3", "kimi-k3", 3, false),
            ("opencode/iceman-free", "iceman-free", 1, false)
        ]
    );
    assert!(found.models[1].note.contains("Free"));
    // Free models are offered to everyone. They do not mean a plan.
    let error = list(
        r#"
for _ in range(2): r=read(); reply(r)
"#,
    );
    let hello = "MODELS=[\"opencode/big-pickle\",\"opencode/iceman-free\",\"opencode-go/kimi-k3\"]";
    assert!(HELLO.contains(hello));
    assert!(error.await.is_err());
}

#[tokio::test]
async fn a_signed_out_client_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let script = HELLO.replace(",\"opencode-go/kimi-k3\"]", "]");
    let mut cmd = python(
        &format!("{script}\nfor _ in range(2): r=read(); reply(r)"),
        dir.path(),
    );
    arguments(&mut cmd);
    let mut pipe = Pipe::spawn(&mut cmd).unwrap();
    let error = catalog(&mut pipe, dir.path()).await.unwrap_err();
    assert!(matches!(Problem::from(error), Problem::SignedOut(_)));
}

#[test]
fn permission_changes_are_scoped_to_the_current_client_process() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("home");
    let state = tmp.path().join("conversation");
    let settings = home.join(".config/opencode");
    fs::create_dir_all(&settings)?;
    let original = settings.join("opencode.json");
    fs::write(&original, b"sentinel")?;
    for full_access in [true, false] {
        let mut command = Command::new("/usr/bin/bwrap");
        prepare(&mut command, &home, &state, full_access)?;
        let source = state.join("settings");
        let process: Value = serde_json::from_slice(&fs::read(source.join("opencode.json"))?)?;
        assert_eq!(process, config(full_access));
        assert_eq!(fs::read(&original)?, b"sentinel");
        let args: Vec<_> = command.as_std().get_args().collect();
        assert!(args.windows(3).any(|window| {
            window[0] == "--ro-bind"
                && window[1] == source.as_os_str()
                && window[2] == settings.as_os_str()
        }));
        assert!(command.as_std().get_envs().any(|(key, value)| {
            key == "OPENCODE_DISABLE_PROJECT_CONFIG" && value.is_some_and(|v| v == "1")
        }));
    }
    Ok(())
}

#[test]
fn the_session_starts_closed_without_extra_project_instructions() {
    let rules = config(false);
    assert_eq!(rules["share"], "disabled");
    assert_eq!(rules["instructions"], json!([]));
    assert_eq!(rules["compaction"]["auto"], true);
    assert_eq!(
        rules["permissions"][0],
        json!({"action":"*","resource":"*","effect":"deny"})
    );
    let effect = |list: &str, action: &str| {
        array(&rules[list])
            .iter()
            .rfind(|r| r["action"] == action)
            .map(|r| string(&r["effect"]).to_owned())
    };
    for tool in ["edit", "shell", "subagent", "external_directory"] {
        assert_eq!(
            effect("permissions", tool).as_deref(),
            Some("ask"),
            "{tool}"
        );
    }
    for source in ["skill.use", "plugin.use", "mcp.use"] {
        assert_eq!(effect("policies", source).as_deref(), Some("deny"));
    }
}

#[test]
fn the_allowance_is_read_only_when_it_is_complete() {
    let limits = allowance(&json!({"data":{"go":{
        "rolling":{"percent":42.5,"limited":false,"resetsAt":1_900_000_000_000i64},
        "weekly":{"percent":100,"limited":true,"resetsAt":1_900_000_000_000i64},
        "monthly":{"percent":140}
    }}}));
    assert_eq!(limits.len(), 2);
    assert_eq!(
        (limits[0].window_minutes, limits[0].resets_at),
        (Some(300), Some(1_900_000_000))
    );
    assert_eq!(limits[1].status, "rejected");
    assert!(allowance(&json!({"data":null})).is_empty());
}

#[tokio::test]
async fn malformed_or_expired_acp_permission_disarms_continuation_even_after_end_turn() {
    let script = format!(
        r#"{READY}
def permission(ident,call,options,session="ses_main"):
    send(id=ident, method="session/request_permission", params=dict(sessionId=session,toolCall=call,options=options))
    response=read()
    assert response["id"]==ident and response["error"]["code"]==-32601
yes=dict(optionId="yes",kind="allow_once")
no=dict(optionId="no",kind="reject_once")
request=dict(toolCallId="cmd",name="shell",rawInput=dict(command="echo hello"))
permission(6,request,[yes,no],"another-session")
permission(7,dict(request,_meta={{"opencode/child-session":dict(id="ses_main",parentID="ses_main")}}),[yes,no])
permission(8,dict(request,toolCallId=""),[yes,no])
permission(9,request,[yes,no,no])
permission(10,request,[yes])
call("old","shell","execute")
tool("old","completed",content=[out("finished")])
permission(11,dict(request,toolCallId="old"),[yes,no])
say("m1","Incomplete")
{END}"#
    );
    for interactive in [false, true] {
        let (result, events) =
            play_as(&script, true, |t| t.options.interactive = interactive).await;
        assert!(result.unwrap_err().to_string().contains("declined"));
        assert_eq!(
            events
                .iter()
                .filter(|s| matches!(s, Signal::Denied))
                .count(),
            5
        );
        assert!(
            !events
                .iter()
                .any(|s| matches!(s, Signal::Approval(..) | Signal::Answer(_)))
        );
    }
}

#[test]
fn finished_acp_calls_revoke_pending_permissions_without_hiding_other_children() {
    let events = Mutex::new(Vec::new());
    let emit = |signal| events.lock().unwrap().push(signal);
    let mut feed = Feed::new(Path::new("/project"), "root", &emit);
    let mut pending = Approvals::new();
    for agent in ["left", "right"] {
        let permission = Permission {
            id: json!(agent),
            tool: format!("{agent}/cmd"),
            allow: "once".into(),
            reject: "no".into(),
        };
        pending
            .ask_for(agent.into(), agent.into(), "Run?".into(), permission, &emit)
            .unwrap();
    }
    let old_key = pending.pending.front().unwrap().0.clone();
    feed.update(
        &json!({"sessionUpdate":"tool_call_update","toolCallId":"cmd","status":"failed",
        "_meta":{"opencode/child-session":{"id":"left","parentID":"root"}}}),
    );
    feed.expire_finished(&mut pending);
    assert!(feed.incomplete_permission);
    assert!(pending.resolve(&old_key, &emit).is_none());
    assert_eq!(pending.pending.len(), 1);
    assert_eq!(pending.pending.front().unwrap().2.tool, "right/cmd");
    let events = events.into_inner().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|s| matches!(s, Signal::Denied))
            .count(),
        1
    );
    assert!(events.iter().any(|s| matches!(s, Signal::Withdrawn)));
}

// Mirrors the 2.6.7 wire cases in packages/cli/test/acp/turn.test.ts.
// The generic peers above still exercise the projected fallback.
const CHILDREN: &str = r#"
def metadata(id,parent="ses_main",depth=1):
    return {"opencode/child-session":dict(id=id,parentID=parent,depth=depth,title="Check")}
def child(meta,kind="status",root="ses_main",**data):
    m=meta["opencode/child-session"]
    send(method="opencode/session/child_update",params=dict(rootSessionId=root,childSessionId=m["id"],
        parentSessionId=m["parentID"],depth=m["depth"],title=m["title"],type=kind,**data))
def stream(meta,what,**data):
    child(meta,"update",update=dict(sessionUpdate=what,_meta=meta,**data))
def speak(meta,text):
    stream(meta,"agent_message_chunk",messageId="shared",content=dict(type="text",text=text))
left=metadata("ses_left")
right=metadata("ses_right")
inner=metadata("ses_inner","ses_left",2)
for who in [left,right,inner]:
    child(who,status="created")
    child(who,status="running")
"#;

#[tokio::test]
async fn native_child_events_keep_nested_outcomes_separate_from_root_and_siblings() {
    let script = format!(
        r#"{READY}{CHILDREN}
say("shared","Root reply")
for who in [left,right,inner]:
    id=who["opencode/child-session"]["id"]
    stream(who,"tool_call",toolCallId=id+":read",name="shell",kind="execute",status="pending")
    stream(who,"tool_call_update",toolCallId=id+":read",status="in_progress",rawInput=dict(command="echo "+id))
assert ask(7,dict(toolCallId="ses_inner:read",name="shell",_meta=inner,rawInput=dict(command="echo ses_inner")))=="once"
stream(inner,"tool_call_update",toolCallId="ses_inner:read",status="completed",content=[out("child result")])
stream(left,"tool_call_update",toolCallId="ses_left:read",status="completed",content=[out("other result")])
stream(right,"tool_call_update",toolCallId="ses_right:read",status="failed",content=[out("stopped")])
speak(left,"Left text")
speak(right,"Right text")
speak(inner,"Inner text")
stream(inner,"usage_update",used=100000,size=120000)
stream(inner,"compaction_update",status="completed",compactionId="child")
child(inner,status="failed",error=dict(statusCode=429,message="HIDDEN failure"))
child(inner,status="completed")
child(inner,status="created")
speak(inner,"HIDDEN late")
child(right,status="interrupted")
child(left,status="completed")
child(left,status="running")
child(left,"update",update=dict(sessionUpdate="agent_message_chunk",messageId="new",content=dict(type="text",text="Resumed")))
child(left,status="completed")
child(metadata("ses_unfinished"),status="created")
child(metadata("ses_stale"),root="unrelated",status="created")
{END}"#
    );
    for interactive in [false, true] {
        let (result, events) =
            play_as(&script, true, |t| t.options.interactive = interactive).await;
        result.unwrap();
        assert!(!format!("{events:?}").contains("HIDDEN"));
        let list = rows(&events);
        let row = |key: &str| list.iter().find(|r| r.key == key).unwrap();
        assert_eq!(row("agent/ses_inner").parent, "ses_left");
        assert_eq!(row("agent/ses_inner").status, "failed");
        assert!(row("agent/ses_inner").text.contains("rate limit"));
        assert_eq!(row("agent/ses_right").status, "interrupted");
        assert_eq!(row("agent/ses_left").status, "done");
        assert_eq!(row("agent/ses_left/1").status, "done");
        assert_eq!(row("agent/ses_unfinished").status, "ended");
        assert!(!list.iter().any(|r| r.actor == "ses_stale"));
        assert_eq!(row("message/ses_left/new").text, "Resumed");
        assert_eq!(row("message/ses_left/shared").text, "Left text");
        assert_eq!(row("message/ses_right/shared").text, "Right text");
        assert_eq!(row("message/ses_inner/shared").parent, "ses_left");
        assert_eq!(row("tool/ses_inner/ses_inner:read").text, "child result");
        assert_eq!(row("tool/ses_left/ses_left:read").text, "other result");
        assert!(
            events
                .iter()
                .any(|s| matches!(s,Signal::Answer(a) if a=="Root reply"))
        );
        assert!(!events.iter().any(
            |s| matches!(s,Signal::Usage(u) if u.context_used.is_some() || u.compactions==Some(1))
        ));
        assert_eq!(
            events.iter().any(
                |s| matches!(s,Signal::Tickets(items) if items.iter().any(|(id,_)|id=="ses_inner"))
            ),
            interactive
        );
    }
}

#[tokio::test]
async fn native_child_events_never_reparent_or_approve_stale_and_conflicting_calls() {
    let script = format!(
        r#"{READY}{CHILDREN}
speak(metadata("ses_inner","ses_right",2),"HIDDEN reparent")
speak(metadata("ses_inner","ses_left",1),"HIDDEN depth")
speak(metadata("ses_main","ses_left",2),"HIDDEN root")
child(left,"update",update=dict(sessionUpdate="agent_message_chunk",messageId="bad",_meta=right,content=dict(type="text",text="HIDDEN mismatch")))
child(inner,status="completed")
for request,actor,tool in [(8,inner,"ses_inner:late"),(9,left,"ses_inner:stolen"),(10,{{}},"ses_left:stripped")]:
    send(id=request,method="session/request_permission",params=dict(sessionId="ses_main",
        toolCall=dict(toolCallId=tool,_meta=actor,name="shell",rawInput=dict(command="echo x")),
        options=[dict(optionId="once",kind="allow_once"),dict(optionId="reject",kind="reject_once")]))
    response=read()
    assert response["id"]==request and response["error"]["code"]==-32601
say("reply","Incomplete")
{END}"#
    );
    for interactive in [false, true] {
        let (result, events) =
            play_as(&script, true, |t| t.options.interactive = interactive).await;
        assert!(result.unwrap_err().to_string().contains("declined"));
        assert_eq!(
            events
                .iter()
                .filter(|s| matches!(s, Signal::Denied))
                .count(),
            3
        );
        assert!(
            !events
                .iter()
                .any(|s| matches!(s, Signal::Approval(..) | Signal::Answer(_)))
        );
        assert!(!format!("{events:?}").contains("HIDDEN"));
    }
}

#[test]
fn native_terminal_notification_withdraws_only_that_childs_tickets() {
    let events = Mutex::new(Vec::new());
    let emit = |signal| events.lock().unwrap().push(signal);
    let mut feed = Feed::new(Path::new("/project"), "root", &emit);
    let mut pending = Approvals::new();
    for agent in ["left", "right"] {
        let call = json!({"toolCallId":"test","name":"shell","_meta":{"opencode/child-session":{"id":agent,"parentID":"root"}}});
        let actor = feed.actor(&call).unwrap();
        let permission = Permission {
            id: json!(agent),
            tool: feed.learn(&call, actor),
            allow: "allow".into(),
            reject: "reject".into(),
        };
        pending
            .ask_for(agent.into(), agent.into(), "Run?".into(), permission, &emit)
            .unwrap();
    }
    feed.child_update(&json!({"rootSessionId":"root","childSessionId":"left","parentSessionId":"root","depth":1,"type":"status","status":"interrupted"}));
    feed.expire_finished(&mut pending);
    assert!(feed.incomplete_permission);
    assert_eq!(pending.pending.len(), 1);
    assert_eq!(pending.pending.front().unwrap().2.tool, "right/test");
    assert!(
        events
            .into_inner()
            .unwrap()
            .iter()
            .any(|s| matches!(s, Signal::Withdrawn))
    );
}

#[tokio::test]
async fn unlinked_descendants_need_confirmed_ancestry_and_a_new_permission_request() {
    let script = format!(
        r#"{READY}{CHILDREN}
orphan=metadata("ses_orphan","ses_missing",2)
speak(orphan,"Early report")
def command(id):
    return dict(toolCallId="ses_orphan:"+id,name="shell",_meta=orphan,rawInput=dict(command="echo ok"))
def attempt():
    send(id=12,method="session/request_permission",params=dict(sessionId="ses_main",
        toolCall=command("pending"),
        options=[dict(optionId="once",kind="allow_once"),dict(optionId="reject",kind="reject_once")]))
attempt()
response=read()
assert response["id"]==12 and response["error"]["code"]==-32601
child(metadata("ses_missing"),status="running")
attempt()
assert ask(13, command("fresh"))=="once"
child(orphan,status="completed")
say("reply","Incomplete")
{END}"#
    );
    for interactive in [false, true] {
        let (result, events) =
            play_as(&script, true, |t| t.options.interactive = interactive).await;
        assert!(result.unwrap_err().to_string().contains("declined"));
        assert_eq!(
            events
                .iter()
                .filter(|s| matches!(s, Signal::Denied))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|s| matches!(s, Signal::Approval(..)))
                .count(),
            usize::from(interactive)
        );
        assert!(rows(&events).iter().any(|r| r.actor == "ses_orphan"
            && r.parent == "ses_missing"
            && r.text == "Early report"));
        assert!(!events.iter().any(|s| matches!(s, Signal::Answer(_))));
    }
}
