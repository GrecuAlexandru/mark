use super::{Arc, Desk, Event, Project, Request, configure};
use gpui::test::TestWindowExt;
use gpui::{AppContext, ClipboardItem, HeadlessAppContext, px, size};

// A paste or burst of keystrokes may coalesce into several updates with
// identical contents. The worker clears the draft after accepting the command.
fn submitted_reply(
    requests: &mut tokio::sync::mpsc::UnboundedReceiver<Request>,
    index: usize,
    expected: &str,
) -> Request {
    let mut latest = None;
    loop {
        match requests
            .try_recv()
            .unwrap_or_else(|_| panic!("No submission of {expected:?}, stored {latest:?}"))
        {
            Request::Reply(i, value) => {
                assert_eq!(i, index);
                latest = Some(value);
            }
            command => {
                assert_eq!(latest.as_deref(), Some(expected));
                // No speculative clear before the worker validates the session.
                return command;
            }
        }
    }
}

#[test]
fn native_search_navigation_and_review() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    events
        .try_send(Event::Workspace {
            briefs: [(1, "Check focus".to_string())].into(),
            pinned: Default::default(),
        })
        .unwrap();
    let mut project = Project::demo();
    for title in [
        "Signal processor",
        "Slider",
        "Tabs",
        "Text field",
        "Volume",
        "Waveform",
    ] {
        let mut item = project.items[0].clone();
        item.title = title.into();
        item.slug = title.to_lowercase().replace(' ', "-");
        project.items.push(item);
    }
    let mut editor = None;
    let handle = cx
        .open_window(size(px(1060.), px(730.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, 0, 0, tx, rx, window, cx));
            editor = Some(view.read(cx).brief.clone());
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/window.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        let editor = editor.as_ref().unwrap();
        window.press("ctrl-l", cx);
        window.input("Check reversed motion", cx);
        assert_eq!(editor.read(cx).value().as_ref(), "Check reversed motion");
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        let editor = editor.as_ref().unwrap();
        window.press("escape", cx);
        window.press("ctrl-d", cx);
        window.click("pinned", cx);
        window.click("all", cx);
        window.press("ctrl-b", cx);
        window.press("ctrl-k", cx);
        assert_eq!(window.find("search").label(), Some("Find a component"));
        window.input("é", cx);
        assert_eq!(window.find("search").value(), Some("é"));
        window.press("escape", cx);
        assert_eq!(window.find("search").value(), Some(""));
        window.press("ctrl-k", cx);
        cx.write_to_clipboard(ClipboardItem::new_string("signal".into()));
        window.press("ctrl-v", cx);
        assert_eq!(window.find("search").value(), Some("signal"));
        window.press("down", cx);
        assert_eq!(editor.read(cx).value().as_ref(), "Check focus");
        window.press("up", cx);
        assert_eq!(editor.read(cx).value().as_ref(), "Check reversed motion");
        window.press("down", cx);
        window.press("enter", cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::Workspace)));
    assert!(matches!(requests.try_recv(), Ok(Request::History(0))));
    let mut latest = String::new();
    while let Ok(request) = requests.try_recv() {
        match request {
            Request::Brief(0, value) => latest = value,
            Request::Pin(0, true) => break,
            _ => panic!("Unexpected event while editing the first brief"),
        }
    }
    assert_eq!(latest, "Check reversed motion");
    assert!(matches!(requests.try_recv(), Ok(Request::History(1))));
    assert!(matches!(requests.try_recv(), Ok(Request::History(0))));
    assert!(matches!(requests.try_recv(), Ok(Request::History(1))));
    assert!(matches!(requests.try_recv(), Ok(Request::Start(1, 0))));
}

#[test]
fn jobs_approvals_and_explicit_owner_changes() {
    use crate::{
        flow::{Action, Panel, Phase, Version},
        harness::Provider,
    };
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    // In-memory model only. No project, provider or browser is opened.
    let mut project = Project::demo();
    project.profile = Some(
        toml::from_str(
            r#"
        name = "Studio"
        root = "/fixture"
        inventory = "inventory.json"
        preview = "/demo/{slug}"
        initial = "signal"
        [ui]
        components = true
    "#,
        )
        .unwrap(),
    );
    let mut other = project.items[0].clone();
    other.title = "Keyboard".into();
    other.slug = "keyboard".into();
    project.items.push(other);
    let running = Panel {
        phase: Phase::Running,
        can_steer: true,
        agent: "Codex".into(),
        status: "Reading the component".into(),
        workspace: Some("/draft/signal".into()),
        ..Default::default()
    };
    // A worker can ask for input before the local brief has finished loading.
    events
        .try_send(Event::flow(
            1,
            Panel {
                approval: Some(("permission-42".into(), "Run the keyboard test?".into())),
                workspace: Some("/draft/keyboard".into()),
                ..running.clone()
            },
        ))
        .unwrap();
    events
        .try_send(Event::Workspace {
            briefs: [(0, "Improve focus".into())].into(),
            pinned: Default::default(),
        })
        .unwrap();
    let handle = cx
        .open_window(size(px(1140.), px(800.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, 0, 0, tx, rx, window, cx));
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Save baseline, then Check agent setup.
        super::menu_pick("compose-menu", 6, window, cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::Workspace)));
    assert!(matches!(requests.try_recv(), Ok(Request::History(0))));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Discover(Provider::Codex)))
    ));
    for (phase, message) in [
        (Phase::Running, "Reading installed capabilities"),
        (Phase::Idle, "Available"),
        (Phase::Failed, "Could not capture original files"),
    ] {
        events
            .try_send(Event::flow(
                0,
                Panel {
                    phase,
                    status: message.into(),
                    ..Default::default()
                },
            ))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("agent-status").label(), Some(message));
            assert!(window.try_find("steer").is_none());
            if phase == Phase::Failed {
                window.click("create-draft", cx);
            }
        })
        .unwrap();
    }
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Create(Provider::Codex, text))) if text == "Improve focus"
    ));
    events.try_send(Event::flow(0, running.clone())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("decisions", cx);
        assert!(window.try_find("steer").is_none());
        window.click("approve", cx);
        window.click("jobs", cx);
        // With nothing to send, the one button stops the agent instead.
        assert!(window.try_find("steer").is_none());
        assert!(window.try_find("stop-agent").is_some());
        window.press("ctrl-l", cx);
        window.click("switch-brief", cx);
        window.input("Check arrow keys", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("steer", cx);
        window.click("stop-agent", cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::History(1))));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(1, Action::Decide(key, true))) if key == "permission-42"
    ));
    assert!(matches!(requests.try_recv(), Ok(Request::History(0))));
    assert!(matches!(
        submitted_reply(&mut requests, 0, "Check arrow keys"),
        Request::Flow(0, Action::Steer(message)) if message == "Check arrow keys"
    ));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Stop))
    ));
    let mut ready = Panel {
        phase: Phase::Ready,
        status: "Saved the draft".into(),
        text: "Added keyboard feedback and preserved pointer behavior.".into(),
        revisions: vec![Version {
            id: "abc123".into(),
            label: "Round one".into(),
            reviewed: false,
            files: vec!["slider.tsx".into(), "theme.css".into()],
        }],
        can_check: true,
        can_resume: true,
        can_steer: false,
        ..running
    };
    events.try_send(Event::flow(0, ready.clone())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("check-0").is_none());
        window.click("thread-draft", cx);
        window.click("visual-agent", cx);
        window.click("review-agent", cx);
        window.click("resume-agent", cx);
        window.click("inspect-0", cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(),Ok(Request::Flow(0, Action::Visual(id))) if id=="abc123"));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Continue(Provider::Claude, message))) if !message.is_empty()
    ));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Resume(message))) if message.is_empty()
    ));
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Review(id))) if id == "abc123"
    ));
    events
        .try_send(Event::Live(["before".into(), "abc123".into()]))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("refresh-base").is_none());
        window.click("decisions", cx);
        window.click("return-review", cx);
        window.click("review", cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::History(1))));
    assert!(matches!(requests.try_recv(), Ok(Request::History(0))));
    assert!(matches!(requests.try_recv(), Ok(Request::Stop)));
    events.try_send(Event::Stopped).unwrap();
    let evidence = tempfile::tempdir().unwrap();
    let report = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let demo = Project::demo();
            let mut preview =
                crate::preview::Preview::prepare(None, &demo.items[0], "demo", None, |_| {})
                    .await
                    .unwrap();
            crate::visual::inspect(
                &mut preview,
                &serde_json::json!({"title":"Signal mixer","target":"button[type=button]"}),
                evidence.path(),
                std::future::pending::<()>(),
            )
            .await
            .unwrap()
        });
    let visual_id = report.ids[1].clone();
    ready.visual = Some(Box::new(report));
    ready.revisions[0].reviewed = true;
    events.try_send(Event::flow(0, ready.clone())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/agent-ready.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("view-0", cx);
    })
    .unwrap();
    let Ok(Request::Evidence(0, key, token)) = requests.try_recv() else {
        panic!("Expected an evidence request")
    };
    let views = ready.visual.clone().unwrap();
    assert_eq!(key, views.key());
    events.try_send(Event::Evidence(token, Ok(views))).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("capture-1", cx);
        assert!(window.try_find("close-capture").is_some());
    })
    .unwrap();
    for _ in 0..5 {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/visual-review.png")
        .unwrap();
    // Both saved sizes open the picture viewer. Closing it must leave the
    // verified capture and the underlying review controls in place.
    for tab in ["capture-1", "capture-0"] {
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(tab, cx);
            window.click("capture-picture", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("picture-viewer").is_some());
            window.click("picture-in", cx);
            window.click("picture-fit", cx);
            if tab == "capture-1" {
                window.press("escape", cx);
            } else {
                window.click("picture-close", cx);
            }
            assert!(window.try_find("picture-viewer").is_none());
            assert!(window.try_find("capture-picture").is_some());
        })
        .unwrap();
    }
    cx.update_window(handle.into(),|_,window,cx|{
        window.press("escape",cx);
        assert!(window.try_find("close-capture").is_none());
        window.click("send-visual",cx);
        assert!(matches!(requests.try_recv(),Ok(Request::Flow(0,Action::AnalyzeVisual(id,Provider::Claude))) if id==visual_id));
        window.click("files-0", cx);
        assert!(window.try_find("confirm-owner-action").is_none());
        window.click("diff-0", cx);
    })
    .unwrap();
    let Ok(Request::Diff(0, id, path, token)) = requests.try_recv() else {
        panic!("missing diff request")
    };
    assert_eq!(id, "abc123");
    assert_eq!(path, "slider.tsx");
    events
        .try_send(Event::Diff(uuid::Uuid::new_v4(), Err("stale".into())))
        .unwrap();
    events.try_send(Event::Diff(token,Ok("Regular file → Regular file  ·  380 → 410 bytes\n@@ -42,3 +42,4 @@\n <Slider\n-  step={10}\n+  step={1}\n+  aria-label=\"Signal level\"\n />".into()))).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("copy-diff").is_some());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/diff.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("cancel-owner-action", cx);
        assert!(window.try_find("refresh-base").is_none());
        window.click("check-0", cx);
        window.press("escape", cx);
        assert!(requests.try_recv().is_err());
        window.click("check-0", cx);
        window.click("confirm-owner-action", cx);
    })
    .unwrap();
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Check(id))) if id == "abc123"
    ));
    events
        .try_send(Event::flow(
            0,
            Panel {
                phase: Phase::Applied,
                can_check: false,
                can_undo: true,
                ..ready
            },
        ))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("refresh-base").is_none());
        // Archive is the last entry, one step up from the first.
        window.click("thread-menu", cx);
        window.press("up", cx);
        window.press("enter", cx);
        window.click("cancel-owner-action", cx);
        window.click("undo", cx);
        assert!(requests.try_recv().is_err());
        window.click("confirm-owner-action", cx);
    })
    .unwrap();
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::Flow(0, Action::Undo))
    ));
}

#[test]
fn conversation_inspects_commands_and_subagents_then_queues_and_sends() {
    use crate::flow::{Action, Line, Panel, Phase, Version};
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let mut project = Project::demo();
    project.profile = Some(
        toml::from_str(
            r#"
        name = "Studio"
        root = "/fixture"
        inventory = "inventory.json"
        preview = "/demo/{slug}"
        initial = "signal"
        [ui]
        components = true
    "#,
        )
        .unwrap(),
    );
    let index = project
        .push_chat(format!("@chat-{}", uuid::Uuid::nil()))
        .unwrap();
    project.items[index].title = "Check keyboard navigation".into();
    let line = |key: &str, kind: &str, title: &str, text: &str, agent: &str, status: &str| Line {
        key: key.into(),
        kind: kind.into(),
        title: title.into(),
        text: text.into(),
        agent: agent.into(),
        status: status.into(),
        ..Default::default()
    };
    let command = "cargo test --offline keyboard";
    let output = "running 2 tests\ntest focus ... ok\ntest tab_order ... ok";
    let mut panel = Panel {
        phase: Phase::Running,
        agent: "Claude · Opus".into(),
        workspace: Some("/draft/signal".into()),
        can_queue: true,
        timeline: vec![
            line(
                "prompt",
                "user",
                "",
                "Check keyboard navigation and review the test coverage.",
                "",
                "done",
            ),
            line(
                "intro",
                "assistant",
                "Claude",
                "I’ll run the **keyboard tests** and ask a second agent to check the focus order.",
                "",
                "done",
            ),
            line(
                "child",
                "subagent",
                "Check the tab sequence",
                "Inspect focus traps.",
                "Aster",
                "running",
            ),
            line(
                "note",
                "assistant",
                "Aster",
                "Focus moves through the controls in DOM order.",
                "Aster",
                "done",
            ),
            line("run", "command", command, output, "", "done"),
        ]
        .into(),
        ..Default::default()
    };
    events
        .try_send(Event::Workspace {
            briefs: Default::default(),
            pinned: Default::default(),
        })
        .unwrap();
    events.try_send(Event::flow(index, panel.clone())).unwrap();

    let mut editor = None;
    let handle = cx
        .open_window(size(px(1140.), px(910.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, index, 0, tx, rx, window, cx));
            editor = Some(view.read(cx).agents.reply.clone());
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("steer").is_none());
        assert!(window.try_find("copy-line-run").is_none());
        window.click("inspect-agent-0", cx);
        assert!(window.try_find("activity-run").is_none());
        window.click("copy-line-note", cx);
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            panel.timeline[3].text
        );
        window.click("crumb-thread", cx);
        super::menu_pick("thread-menu", 4, window, cx);
        assert!(window.try_find("result-run").is_some());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        super::menu_pick("thread-menu", 4, window, cx);
        assert!(window.try_find("result-run").is_none());
        window.click("activity-run", cx);
        window.click("copy-title-run", cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), command);
        window.click("copy-line-run", cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), output);
    })
    .unwrap();
    cx.run_until_parked();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/conversation.png")
        .unwrap();

    // Ignore any unrelated startup data requests.
    while let Ok(request) = requests.try_recv() {
        assert!(!matches!(request, Request::Flow(_, _)));
    }
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("ctrl-f", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let Ok(Request::Search(i, token, q, _)) = requests.try_recv() else {
        panic!("missing history search")
    };
    assert_eq!(i, index);
    assert!(q.is_empty());
    events
        .try_send(Event::Results(
            token,
            Ok(crate::flow::Page {
                entries: panel.timeline.to_vec(),
                older: Some(52),
            }),
        ))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.input("tab_order", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let Ok(Request::Search(i, token, q, _)) = requests.try_recv() else {
        panic!("missing query")
    };
    assert_eq!(i, index);
    assert_eq!(q, "tab_order");
    events
        .try_send(Event::Results(
            token,
            Ok(crate::flow::Page {
                entries: vec![panel.timeline[4].clone()],
                older: None,
            }),
        ))
        .unwrap();
    events
        .try_send(Event::Results(
            uuid::Uuid::nil(),
            Ok(crate::flow::Page::default()),
        ))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("activity-run").is_some());
        assert!(window.try_find("copy-line-note").is_none());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/find.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| window.press("escape", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("back-to-thread").is_none());
        window.click("activity-run", cx);
        assert!(window.try_find("copy-line-run").is_none());
        editor
            .as_ref()
            .unwrap()
            .update(cx, |s, cx| s.focus(window, cx));
        window.input("Check Shift+Tab", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("queue", cx);
    })
    .unwrap();
    assert!(matches!(
        submitted_reply(&mut requests, index, "Check Shift+Tab"),
        Request::Flow(i, Action::Enqueue(msg)) if i == index && msg == "Check Shift+Tab"
    ));
    panel.pending = Some("Check Shift+Tab".into());
    events.try_send(Event::flow(index, panel.clone())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("queue").is_none());
        window.click("dequeue", cx);
    })
    .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::Flow(i, Action::Dequeue)) if i == index));
    panel.phase = Phase::Ready;
    panel.pending = None;
    panel.can_queue = false;
    panel.can_resume = true;
    panel.can_check = true;
    Arc::make_mut(&mut panel.timeline[2]).status = "done".into();
    panel.revisions.push(Version {
        id: "test".into(),
        label: "Saved tests".into(),
        reviewed: true,
        files: vec!["keys.rs".into()],
    });
    events.try_send(Event::flow(index, panel.clone())).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("thread-draft").is_none());
        assert!(window.try_find("check-0").is_none());
        assert!(window.try_find("review-agent").is_none());
        editor
            .as_ref()
            .unwrap()
            .update(cx, |s, cx| s.focus(window, cx));
        // A blank return in a completed chat must not start another paid turn.
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(requests.try_recv().is_err(), "Empty return sent a request");
    cx.update_window(handle.into(), |_, window, cx| {
        window.input("Continue", cx);
        window.press("shift-enter", cx);
        window.input("Check the fixture", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    assert!(matches!(
        submitted_reply(&mut requests, index, "Continue\nCheck the fixture"),
        Request::Flow(i, Action::Resume(msg)) if i == index && msg == "Continue\nCheck the fixture"
    ));
    while let Ok(request) = requests.try_recv() {
        assert!(matches!(request, Request::Reply(i, value) if i == index && value.is_empty()));
    }
    panel.phase = Phase::Failed;
    panel.provider = Some(crate::harness::Provider::Claude);
    events.try_send(Event::flow(index, panel)).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        editor
            .as_ref()
            .unwrap()
            .update(cx, |field, cx| field.focus(window, cx));
        window.input("Recover the draft", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("recover-chat", cx);
    })
    .unwrap();
    assert!(
        matches!(submitted_reply(&mut requests,index,"Recover the draft"),
        Request::Flow(i,Action::Continue(crate::harness::Provider::Claude,msg)) if i==index && msg=="Recover the draft")
    );
}
