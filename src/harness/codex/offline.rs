//! Exercise the installed client without any account or external network.
//! Registration needs no model. Scripted responses run in a private Linux
//! namespace with a loopback fixture and a new checkout in tmpfs.
use super::*;
use crate::extensions::{Config, Server};

const SERVER: &str = r#"#!/usr/bin/python3 -I
import json, os, sys
assert os.environ['HOME'] == '/tmp'
assert not os.path.exists('/home')
assert not os.path.exists('/state')
assert not os.path.exists('/work')
assert 'CODEX_HOME' not in os.environ
for line in sys.stdin:
    call = json.loads(line)
    if 'id' not in call: continue
    method = call.get('method')
    if method == 'initialize':
        result = {'protocolVersion':call['params']['protocolVersion'],'capabilities':{'tools':{}},
                  'serverInfo':{'name':'check','version':'1.0'}}
    elif method == 'tools/list':
        result = {'tools':[{'name':name,'description':'Return OK','inputSchema':{'type':'object','properties':{}}}
                  for name in ['check','ignored']]}
    elif method == 'tools/call':
        assert call['params']['name']=='check'
        result = {'content':[{'type':'text','text':'fixture ok'}]}
    else:
        result = {}
    print(json.dumps({'id':call['id'], 'jsonrpc':'2.0', 'result':result}),flush=True)
"#;

fn isolated_client(binary: &Path, home: &Path, state: &Path, turn: &Turn) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear()
        .args([
            "--die-with-parent",
            "--unshare-all",
            "--new-session",
            "--clearenv",
            "--setenv",
            "PATH",
            "/client:/usr/bin",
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
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ])
        .arg("--ro-bind")
        .arg(binary)
        .arg("/client/codex");
    for name in ["codex-code-mode-host", "codex-exec-server"] {
        let path = binary.with_file_name(name);
        if path.is_file() {
            cmd.arg("--ro-bind")
                .arg(path)
                .arg(format!("/client/{name}"));
        }
    }
    for path in [&turn.cwd, home, state] {
        cmd.arg("--bind").arg(path).arg(path);
    }
    cmd.args(["--setenv", "HOME"])
        .arg(home)
        .args(["--setenv", "CODEX_HOME"])
        .arg(state)
        .arg("--chdir")
        .arg(&turn.cwd);
    crate::extensions::isolate(
        &mut cmd,
        &turn.cwd,
        home,
        state,
        turn.options.extension.as_ref(),
    )?;
    codex_arguments(&mut cmd);
    crate::extensions::configure(&mut cmd, turn)?;
    Ok(cmd)
}

async fn check_registration(pipe: &mut Pipe, turn: &Turn) -> Result<()> {
    call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
        }),
    )
    .await?;
    pipe.send(json!({"method":"initialized"})).await?;
    if let Some((name, path)) = &turn.options.skill {
        extensions::skill(pipe, &turn.cwd, name, path).await?;
    }
    let skills = call(
        pipe,
        3,
        "skills/list",
        json!({"cwds":[turn.cwd],"forceReload":true}),
    )
    .await?;
    let [entry] = array(&skills["data"]) else {
        bail!("Expected one isolated skill catalog");
    };
    assert_eq!(entry["cwd"], json!(turn.cwd));
    assert_eq!(entry["errors"], json!([]));
    let list = entry["skills"].as_array().context("Missing skill list")?;
    assert_eq!(list.len(), usize::from(turn.options.skill.is_some()));
    if let Some((server, tool)) = &turn.options.mcp {
        let id = start_thread(pipe, turn).await?;
        extensions::mcp(pipe, &id, server, tool).await?;
        assert!(extensions::mcp(pipe, &id, "missing", tool).await.is_err());
        let reply = call(
            pipe,
            6,
            "mcpServer/tool/call",
            json!({
                "threadId":id, "server":server, "tool":tool, "arguments":{}
            }),
        )
        .await?;
        assert_eq!(reply["content"][0]["text"], "fixture ok");
    }
    if turn.options.read_only {
        start_thread(pipe, turn).await?;
        // The *outer* fixture keeps work writable, so this measures the real
        // client's own read-only policy in isolation. command/exec does not
        // start a model turn, and can only reach disposable fixture files.
        fs::write(turn.cwd.join("marker"), "temporary")?;
        let probe = r#"
import errno, pathlib
assert pathlib.Path("marker").read_text() == "temporary"
try:
    pathlib.Path("unexpected").write_text("sandbox did not restrict writes")
except OSError as err:
    assert err.errno in (errno.EROFS,errno.EACCES,errno.EPERM)
    print("read only")
"#;
        let response = call(
            pipe,
            8,
            "command/exec",
            json!({
                "cwd":turn.cwd, "command":["/usr/bin/python3","-I","-c",probe],
                "sandboxPolicy":review_sandbox(), "timeoutMs":10_000
            }),
        )
        .await?;
        assert_eq!(response["exitCode"], 0, "{response}");
        assert_eq!(response["stdout"], "read only\n");
        assert!(!turn.cwd.join("unexpected").exists());
    }
    Ok(())
}

#[tokio::test]
async fn installed_codex_offline_local_skill_and_isolated_stdio_tool() -> Result<()> {
    let Some(binary) = crate::harness::tests::standalone_client(Provider::Codex).await? else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let work = dir.path().join("work");
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    for folder in [&home, &work, &state] {
        fs::create_dir(folder)?;
    }
    fs::create_dir(work.join(".git"))?;
    fs::create_dir(work.join(".codex"))?;
    let configs = [work.join(".codex/config.toml"), state.join("config.toml")];
    for path in &configs {
        fs::write(path, "invalid content is masked")?;
    }
    for base in [&home, &work] {
        let folder = base.join(".agents/skills/ignored");
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("SKILL.md"),
            "---\nname: ignored\ndescription: hidden\n---\nDo nothing",
        )?;
    }
    let skill = work.join(".agents/skills/selected");
    fs::create_dir(&skill)?;
    let skill = skill.join("SKILL.md");
    fs::write(
        &skill,
        "---\nname: selected\ndescription: Check a fixture\n---\nDo nothing",
    )?;
    let command = work.join("check");
    fs::write(&command, SERVER)?;
    fs::set_permissions(&command, fs::Permissions::from_mode(0o700))?;
    let config = Config {
        skills: vec![skill],
        mcp: vec![Server {
            name: "local".into(),
            command,
            tools: vec!["check".into()],
        }],
        ..Default::default()
    };
    let entries = crate::extensions::discover(&work, Provider::Codex, &config)?;
    assert_eq!(entries.len(), 2);
    for selected in entries.into_iter().map(Some).chain([None]) {
        let mut turn = Turn {
            provider: Provider::Codex,
            cwd: work.clone(),
            prompt: String::new(),
            session: None,
            model: "gpt-5.4".into(),
            effort: "high".into(),
            images: vec![],
            options: Default::default(),
        };
        if let Some(entry) = selected {
            let selection = entry.selection.context(entry.detail)?;
            crate::extensions::prepare(&mut turn, &selection, &config)?;
        } else {
            turn.options.read_only = true;
        }
        let mut cmd = isolated_client(&binary, &home, &state, &turn)?;
        let mut pipe = Pipe::spawn(&mut cmd)?;
        let result = timeout(
            Duration::from_secs(20),
            check_registration(&mut pipe, &turn),
        )
        .await;
        pipe.close().await;
        result.context("Offline client stalled")??;
        for path in &configs {
            assert_eq!(fs::read_to_string(path)?, "invalid content is masked");
        }
    }
    Ok(())
}

/// Only the model is scripted. The native app server controls child creation,
/// shell commands, goal scheduling, accounting and compaction itself.
async fn scripted(scenario: &str, interactive: bool) -> Result<()> {
    let Some(binary) = crate::harness::tests::standalone_client(Provider::Codex).await? else {
        return Ok(());
    };
    let temp = tempfile::tempdir_in("/tmp")?;
    let cwd = temp.path().canonicalize()?;
    let mut command = Command::new("/usr/bin/python3");
    command
        .env_clear()
        .arg("-I")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/verification/codex-native.py"))
        .arg("--stdio")
        .arg(binary)
        .arg("--checkout")
        .arg(&cwd);
    if !interactive {
        command.arg("--full");
    }
    if scenario != "children" {
        command.arg(format!("--{scenario}"));
    }
    let mut pipe = Pipe::spawn(&mut command)?;
    let result = timeout(
        Duration::from_secs(35),
        run_scripted(&mut pipe, &cwd, scenario, interactive),
    )
    .await;
    pipe.close().await;
    assert_eq!(
        fs::read_dir(&cwd)?.count(),
        0,
        "All test edits must be inside the namespace"
    );
    result.context("Scripted Codex took too long")?
}

// The app server can survive more than one operation in this probe.
// Each Mark dispatch still owns a separate, one-use controls channel.
async fn scripted_dispatch(
    pipe: &mut Pipe,
    turn: &Turn,
    events: &std::sync::Mutex<Vec<Signal>>,
) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = |signal: Signal| {
        if let Signal::Approval(key, _) = &signal {
            tx.send(Control::Decide(key.clone(), false)).unwrap();
        }
        if let Signal::BeforeSend(ack) | Signal::GoalSlot(ack) = signal {
            let _ = ack.send(());
        } else {
            events.lock().unwrap().push(signal);
        }
    };
    run(pipe, turn, &[], &emit, &mut rx).await?;
    assert!(rx.is_closed());
    Ok(())
}

async fn run_scripted(
    pipe: &mut Pipe,
    cwd: &Path,
    scenario: &str,
    interactive: bool,
) -> Result<()> {
    call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
        }),
    )
    .await?;
    pipe.send(json!({"method":"initialized"})).await?;
    let mut turn = Turn {
        provider: Provider::Codex,
        cwd: cwd.to_owned(),
        prompt: "Verify the fixture".into(),
        session: None,
        model: "gpt-5.4".into(),
        effort: "high".into(),
        images: vec![],
        options: TurnOptions {
            scripted_codex: true,
            interactive,
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
    };
    if scenario == "mcp" {
        turn.options.mcp = Some(("local".into(), "check".into()));
    }
    let events = std::sync::Mutex::new(Vec::new());
    scripted_dispatch(pipe, &turn, &events).await?;
    if scenario == "goals" {
        turn.session = events.lock().unwrap().iter().find_map(|s| {
            if let Signal::Session(id) = s {
                Some(id.clone())
            } else {
                None
            }
        });
        let objective = "Verify the saved task".to_string();
        turn.options.operation = NativeOperation::Goal {
            objective: objective.clone(),
            token_budget: 25_000,
            max_turns: 1,
        };
        turn.options.dispatch_id = Some(Uuid::new_v4());
        turn.options.fresh_goal = true;
        scripted_dispatch(pipe, &turn, &events).await?;
        let verified = call(
            pipe,
            96,
            "thread/goal/get",
            json!({"threadId":turn.session}),
        )
        .await?;
        assert_eq!(verified["goal"]["status"], "paused");
        assert_eq!(verified["goal"]["objective"], objective);

        // A separate dispatch lifts the saved limit on this same goal.
        // Leave continuation to the installed app-server and exercise Stop
        // after passing the historical eight-turn ceiling.
        call(
            pipe,
            97,
            "thread/unsubscribe",
            json!({"threadId":turn.session}),
        )
        .await?;
        turn.options.expected_goal = Some((objective.clone(), 25_000));
        turn.options.operation = NativeOperation::Goal {
            objective,
            token_budget: 0,
            max_turns: 0,
        };
        turn.options.dispatch_id = Some(Uuid::new_v4());
        turn.options.fresh_goal = false;
        let (stop, mut controls) = mpsc::unbounded_channel();
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
        let turns = AtomicUsize::new(0);
        let receipts = AtomicUsize::new(0);
        let seen_by_model = AtomicBool::new(false);
        let emit = |signal| match signal {
            Signal::BeforeSend(receipt) => {
                receipt.send(()).unwrap();
            }
            Signal::GoalTurn if turns.fetch_add(1, Relaxed) == 11 => {
                stop.send(Control::Stop).unwrap();
            }
            Signal::GoalSteerable(id) if turns.load(Relaxed) == 1 => {
                stop.send(Control::SteerGoal {
                    turn: id,
                    text: "Check keyboard navigation too".into(),
                })
                .unwrap();
            }
            Signal::Status(s) if s == "Steering delivered" => {
                receipts.fetch_add(1, Relaxed);
            }
            Signal::Answer(s) if s.contains("Keyboard request received") => {
                seen_by_model.store(true, Relaxed);
            }
            _ => {}
        };
        let stopped = run(pipe, &turn, &[], &emit, &mut controls)
            .await
            .unwrap_err();
        assert!(stopped.to_string().contains("Codex stopped"), "{stopped:#}");
        assert_eq!(turns.into_inner(), 12);
        assert_eq!(receipts.into_inner(), 1);
        assert!(seen_by_model.into_inner());
        let saved = call(
            pipe,
            98,
            "thread/goal/get",
            json!({"threadId":turn.session}),
        )
        .await?;
        assert_eq!(saved["goal"]["status"], "paused");
        assert_eq!(saved["goal"]["tokenBudget"], Value::Null);
        assert_eq!(saved["goal"]["createdAt"], verified["goal"]["createdAt"]);
        assert!(saved["goal"]["tokensUsed"].as_u64().unwrap() > 0);
    }
    let collected = events.into_inner().unwrap();
    let rows: Vec<_> = collected
        .iter()
        .filter_map(|s| {
            if let Signal::Activity(a) = s {
                Some(a)
            } else {
                None
            }
        })
        .collect();
    let answers: Vec<_> = collected
        .iter()
        .filter_map(|s| {
            if let Signal::Answer(a) = s {
                Some(a.as_str())
            } else {
                None
            }
        })
        .collect();
    let usage: Vec<_> = collected
        .iter()
        .filter_map(|s| {
            if let Signal::Usage(u) = s {
                Some(u.as_ref())
            } else {
                None
            }
        })
        .collect();
    let approvals = collected
        .iter()
        .filter(|s| matches!(s, Signal::Approval(..)))
        .count();
    match scenario {
        "mcp" => {
            assert_eq!(answers, ["One tool call completed"]);
            assert_eq!(approvals, 0);
            assert!(rows.iter().any(|r| r.kind == "tool"
                && r.key.ends_with("/check-once")
                && r.status == "done"
                && r.text == "fixture ok"));
            assert!(rows.iter().any(|r| r.kind == "tool"
                && r.key.ends_with("/check-repeat")
                && r.status == "failed"));
            assert!(collected.iter().any(|s| matches!(s, Signal::Denied)));
            assert_eq!(usage.last().and_then(|u| u.total), Some(570));
        }
        "children" => {
            assert_eq!(answers, ["Both children finished"]);
            assert_eq!(approvals, usize::from(interactive));
            let mut ids = HashSet::new();
            for name in ["alpha", "beta"] {
                let cmd = rows
                    .iter()
                    .find(|r| {
                        r.kind == "command"
                            && r.title.contains(&format!("{name}.txt"))
                            && r.text.contains(name)
                            && !r.append
                    })
                    .context("Missing child command output")?;
                assert!(!cmd.actor.is_empty() && ids.insert(&cmd.actor));
                assert!(
                    rows.iter().any(|r| r.kind == "subagent"
                        && r.actor == cmd.actor
                        && !r.agent.is_empty()
                        && r.agent != r.actor
                        && r.direct_input
                        && !r.live_turn.is_empty()),
                    "Missing child thread metadata for {name}"
                );
                assert!(rows.iter().any(|r| r.kind == "assistant"
                    && r.actor == cmd.actor
                    && r.text == format!("{name} finished")));
            }
            let proof = collected
                .iter()
                .find_map(|s| {
                    if let Signal::Proof(p) = s {
                        Some(p)
                    } else {
                        None
                    }
                })
                .context("Missing native file change receipt")?;
            assert!(
                proof.path.ends_with("/proof.txt")
                    && proof.kind == "add"
                    && proof.diff == "proof content\n"
            );
            assert!(ids.contains(&proof.agent));
            assert_eq!(usage.last().and_then(|u| u.total), Some(950));
            assert_eq!(
                collected.iter().any(|s| matches!(s, Signal::Denied)),
                interactive
            );
        }
        "goals" => {
            assert_eq!(answers, ["Goal report 1", "Goal report 2"]);
            assert_eq!(
                collected
                    .iter()
                    .filter(|s| matches!(s, Signal::GoalTurn))
                    .count(),
                1
            );
            assert!(
                collected
                    .iter()
                    .any(|s| matches!(s, Signal::GoalReserve(178)))
            );
            assert_eq!(approvals, 0);
        }
        "compact" => {
            assert_eq!(answers, ["Original answer"]);
            assert_eq!(approvals, 0);
            let final_usage = usage.last().context("No compaction usage")?;
            assert_eq!(final_usage.total, Some(219830));
            assert_eq!(final_usage.compactions, Some(1));
            assert!(
                final_usage.context_estimated
                    && final_usage
                        .context_used
                        .is_some_and(|tokens| tokens < 100_000),
                "{final_usage:?}"
            );
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[tokio::test]
async fn installed_codex_scripted_children_permissions_and_accounting() -> Result<()> {
    scripted("children", false).await?;
    scripted("children", true).await
}

#[tokio::test]
async fn installed_codex_scripted_full_mcp_only_once() -> Result<()> {
    scripted("mcp", false).await
}

#[tokio::test]
async fn installed_codex_scripted_post_turn_compaction() -> Result<()> {
    scripted("compact", false).await
}

#[tokio::test]
async fn installed_codex_scripted_goal_stops_at_one_turn_then_runs_continuously() -> Result<()> {
    scripted("goals", false).await
}
