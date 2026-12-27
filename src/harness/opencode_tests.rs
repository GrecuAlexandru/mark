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
reply(r, protocolVersion=1, agentInfo=dict(name="OpenCode", version="2.6.7"))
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
            python(&format!("{HELLO}\n{script}"), &turn.cwd),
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
    play_as(script, allow, |_| {}).await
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
fn the_session_starts_closed_and_names_the_projects_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let rules = config(dir.path());
    assert_eq!(rules["share"], "disabled");
    assert_eq!(rules["instructions"], json!([]));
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
    for source in ["plugin.use", "mcp.use"] {
        assert_eq!(effect("policies", source).as_deref(), Some("deny"));
    }
    std::fs::write(dir.path().join("AGENTS.md"), "Fixture").unwrap();
    assert_eq!(
        config(dir.path())["instructions"],
        json!([dir.path().join("AGENTS.md")])
    );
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
