//! Exercise native tools and automatic summaries in a private Linux namespace.
//! Production authentication never accepts the fixture's anonymous account.
use super::*;
use std::sync::Mutex;

#[tokio::test]
async fn installed_claude_scripted_foreground_child_and_automatic_compaction() -> Result<()> {
    let Some(binary) = crate::harness::tests::standalone_client(Provider::Claude).await? else {
        return Ok(());
    };
    let temp = tempfile::tempdir_in("/tmp")?;
    let turn = Turn {
        options: TurnOptions {
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
        provider: Provider::Claude,
        cwd: temp.path().canonicalize()?,
        model: "claude-sonnet-4-6".into(),
        effort: "high".into(),
        prompt: "Verify the local project".into(),
        session: None,
        images: vec![],
    };
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .arg("-I")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/verification/claude-native.py"))
        .arg("--stdio")
        .arg(binary)
        .arg("--checkout")
        .arg(&turn.cwd)
        .args([
            "--",
            "--restricted",
            "--strict-mcp-config",
            "--settings",
            SETTINGS,
        ]);
    arguments(&mut cmd, Some(&turn));
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(30), scripted(&mut pipe, &turn)).await;
    pipe.close().await;
    assert_eq!(
        fs::read_dir(&turn.cwd)?.count(),
        0,
        "The test must only write inside the namespace"
    );
    result.context("Scripted Claude Code took too long")?
}

async fn scripted(pipe: &mut Pipe, turn: &Turn) -> Result<()> {
    pipe.send(json!({"type":"control_request","request_id":"offline",
        "request":{"subtype":"initialize"}}))
        .await?;
    loop {
        let v = pipe.next().await?;
        ensure!(
            v["type"] != "control_request",
            "Claude Code requested a tool before session start"
        );
        if v["type"] == "control_response" && v["response"]["request_id"] == "offline" {
            let body = &v["response"]["response"];
            ensure!(
                v["response"]["subtype"] == "success"
                    && body["account"]["subscriptionType"].is_null()
                    && identity(&body["account"]).is_none()
                    && builtin(body, "compact"),
                "Expected a local test endpoint without a signed-in Claude account"
            );
            pipe.claude_literal = true;
            pipe.claude_compact = true;
            break;
        }
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let events = Mutex::new(Vec::new());
    let emit = |signal: Signal| {
        if let Signal::Approval(key, _) = &signal {
            tx.send(Control::Decide(key.clone(), false)).unwrap();
        }
        if let Signal::BeforeSend(ack) = signal {
            let _ = ack.send(());
        } else {
            events.lock().unwrap().push(signal);
        }
    };
    run(pipe, turn, &[], &emit, &mut rx).await?;
    let events = events.into_inner().unwrap();
    let answers = events
        .iter()
        .filter_map(|s| {
            if let Signal::Answer(a) = s {
                Some(a.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, ["Continued after compaction"]);
    assert!(
        !events
            .iter()
            .any(|s| matches!(s, Signal::Denied | Signal::Approval(..)))
    );
    let rows = events
        .iter()
        .filter_map(|s| {
            if let Signal::Activity(a) = s {
                Some(a)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let child = rows
        .iter()
        .find(|r| {
            r.key == "tool:toolu_2"
                && r.kind == "command"
                && r.status.starts_with("done")
                && r.text.contains("proof")
        })
        .context("Missing proof from the child shell command")?;
    assert!(!child.actor.is_empty());
    assert!(
        rows.iter()
            .any(|r| r.kind == "subagent" && r.actor == child.actor)
    );
    assert!(rows.iter().any(|r| r.kind == "file"
        && r.actor.is_empty()
        && r.title.contains("second.txt")
        && r.status.starts_with("done")));
    let usage = events
        .iter()
        .filter_map(|s| {
            if let Signal::Usage(sample) = s {
                Some(sample)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert!(usage.iter().any(|u| {
        u.context_estimated
            && u.context_used
                .is_some_and(|tokens| tokens > 0 && tokens < 10_000)
    }));
    let last = usage.last().context("Missing final Claude usage")?;
    assert_eq!(last.compactions, Some(1));
    assert_eq!(last.total, Some(198448));
    assert_eq!(last.context_limit, Some(200000));
    assert!(!last.context_estimated);
    Ok(())
}
