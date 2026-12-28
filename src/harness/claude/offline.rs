//! Exercise native tools, automatic summaries and Opus proposals in a private namespace.
//! Production authentication never accepts the fixture's anonymous account.
use super::*;
use std::sync::Mutex;

const REJECTED: &str = "Reject this fixture request";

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
    run_installed(&binary, &turn).await
}

#[tokio::test]
async fn installed_claude_opus_edits_dirty_checkout_with_text_and_inline_images() -> Result<()> {
    let Some(binary) = crate::harness::tests::standalone_client(Provider::Claude).await? else {
        return Ok(());
    };
    let temp = tempfile::tempdir_in("/tmp")?;
    let root = temp.path().canonicalize()?;
    let checkout = root.join("checkout");
    fs::create_dir(&checkout)?;
    let mut turn = Turn {
        options: TurnOptions {
            dispatch_id: Some(Uuid::new_v4()),
            delegate: Some(delegation::Role::DesignReview),
            ..Default::default()
        },
        provider: Provider::Claude,
        cwd: checkout,
        model: "claude-opus-5-6".into(),
        effort: "high".into(),
        prompt: "/compact @/tmp/label-fixture.txt\nReview the focus treatment.".into(),
        session: None,
        images: vec![],
    };
    // The local client reports a synthetic assistant event before the
    // terminal API error. Exercise this with the real executable, without
    // sending anything outside the disposable test namespace.
    turn.prompt = REJECTED.into();
    run_installed(&binary, &turn).await?;
    turn.options.dispatch_id = Some(Uuid::new_v4());
    turn.prompt = "/compact @/tmp/label-fixture.txt\nReview the focus treatment.".into();
    run_installed(&binary, &turn).await?;

    // Test the transport with valid, synthetic landscape and portrait PNGs.
    // delegation::views tests the browser and revision checks separately.
    for (name, data) in [
        (
            "desktop.png",
            "iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAHUlEQVR4nGOQm7aFpohh1IJRC0YtGLVg1IKhYAEA2dvQH602rJwAAAAASUVORK5CYII=",
        ),
        (
            "mobile.png",
            "iVBORw0KGgoAAAANSUhEUgAAABAAAAAgCAIAAACU62+bAAAAHElEQVR4nGOQcY0nCTGMahjVMKphVMOohpGgAQDE+YAQZNzkOwAAAABJRU5ErkJggg==",
        ),
    ] {
        let path = root.join(name);
        fs::write(&path, STANDARD.decode(data)?)?;
        turn.images.push(path);
    }
    turn.options.dispatch_id = Some(Uuid::new_v4());
    turn.options.interactive = true;
    run_installed(&binary, &turn).await?;

    // The fixture creates both writable directories only inside its private
    // namespace. The installed client must use the proposal mount for B.
    let output = root.join("design-output-fixture");
    turn.options.dispatch_id = Some(Uuid::new_v4());
    turn.options.interactive = false;
    turn.options.design_output = Some(output.clone());
    run_installed(&binary, &turn).await?;
    assert!(!output.exists());
    Ok(())
}

async fn run_installed(binary: &Path, turn: &Turn) -> Result<()> {
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .arg("-I")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/verification/claude-native.py"))
        .arg("--stdio")
        .arg(binary)
        .arg("--checkout")
        .arg(&turn.cwd);
    if turn.options.delegate.is_some() {
        cmd.arg("--review").arg(if turn.prompt == REJECTED {
            "rejected"
        } else if turn.options.design_output.is_some() {
            "proposal"
        } else if turn.images.is_empty() {
            "text"
        } else {
            "images"
        });
    }
    cmd.args([
        "--",
        "--restricted",
        "--strict-mcp-config",
        "--settings",
        SETTINGS,
    ]);
    arguments(&mut cmd, Some(turn));
    let mut pipe = Pipe::spawn(&mut cmd)?;
    let result = timeout(Duration::from_secs(30), scripted(&mut pipe, turn)).await;
    pipe.close().await;
    assert_eq!(
        fs::read_dir(&turn.cwd)?.count(),
        0,
        "The test must only write inside the namespace"
    );
    result.context("Scripted Claude Code took too long")??;
    if turn.options.delegate.is_some() {
        // The loopback server checks for a persisted transcript after EOF.
        ensure!(
            pipe.child.try_wait()?.is_some_and(|s| s.success()),
            "The review fixture failed its final isolation checks"
        );
    }
    Ok(())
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
            if turn.options.delegate.is_some() {
                let models = body["models"]
                    .as_array()
                    .context("Missing Claude catalog")?;
                let offers = models.iter().any(|entry| {
                    let levels = entry["supportedEffortLevels"].as_array();
                    entry["resolvedModel"] == turn.model
                        && levels.is_some_and(|levels| levels.iter().any(|v| v == &turn.effort))
                });
                ensure!(offers, "Installed Claude Code did not offer Opus 5.6 high");
            }
            pipe.claude_literal = body["claude_code_version"]
                .as_str()
                .and_then(|version| version.strip_prefix("2.1."))
                .and_then(|patch| patch.parse::<u32>().ok())
                .is_some_and(|patch| patch >= 248);
            pipe.claude_compact = true;
            break;
        }
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let events = Mutex::new(Vec::new());
    let emit = |signal: Signal| {
        if let Signal::Approval(key, _) = &signal {
            tx.send(Control::Decide(key.clone(), turn.options.interactive))
                .unwrap();
        }
        if let Signal::BeforeSend(ack) = signal {
            let _ = ack.send(());
        } else {
            events.lock().unwrap().push(signal);
        }
    };
    let result = run(pipe, turn, &read_images(turn)?, &emit, &mut rx).await;
    let events = events.into_inner().unwrap();
    if turn.prompt == REJECTED {
        let error = result.unwrap_err();
        assert!(error.is::<ApiFailure>(), "{error:#}");
        assert!(error.to_string().contains("HTTP 400"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Signal::Answer(_) | Signal::Text(_) | Signal::Design(_)))
        );
        return Ok(());
    }
    result?;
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
    let expected = if turn.options.delegate.is_none() {
        "Continued after compaction"
    } else if turn.options.design_output.is_some() {
        "Proposed an alternative"
    } else if turn.images.is_empty() {
        "Reviewed the brief"
    } else {
        "Reviewed both captures"
    };
    assert_eq!(answers, [expected]);
    assert!(!events.iter().any(|s| matches!(s, Signal::Denied)));
    assert_eq!(
        events.iter().any(|s| matches!(s, Signal::Approval(..))),
        turn.options.interactive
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
    if turn.options.delegate.is_some() {
        assert!(
            rows.iter()
                .all(|row| row.actor.is_empty() && row.kind != "subagent")
        );
        assert!(rows.iter().any(|row| row.kind == "file"
            && row.title.contains("control.css")
            && row.status.starts_with("done")));
        if turn.options.design_output.is_some() {
            assert!(rows.iter().any(|row| row.kind == "file"
                && row.title.starts_with("Write ")
                && row.title.ends_with(".mark-proposal/control.css")
                && row.status.starts_with("done")));
        }
        assert!(rows.iter().any(|row| row.kind == "command"
            && row.text.contains("+outline: 2px solid currentColor;")
            && row.status.starts_with("done")));
        assert!(
            events
                .iter()
                .any(|s| matches!(s, Signal::Usage(u) if u.total == Some(864)))
        );
        return Ok(());
    }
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
