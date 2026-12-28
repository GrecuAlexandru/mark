use super::*;
use crate::{flow::Line, project::Profile};
use gpui::test::TestWindowExt;

fn fixture(name: &str, root: PathBuf, catalog: bool) -> Project {
    let mut p = Project::demo();
    let mut profile = Profile {
        name: name.into(),
        root,
        inventory: "items.json".into(),
        ..Profile::default()
    };
    profile.ui.components = catalog;
    p.profile = Some(profile);
    if !catalog {
        p.items.clear();
    }
    p
}

fn slot(view: Entity<Desk>, cx: &App) -> Slot {
    let p = view.read(cx).project.profile.as_ref().unwrap();
    Slot {
        entry: Entry {
            checkout: None,
            name: p.name.clone(),
            root: p.root.clone(),
            profile: None,
        },
        desk: Some(view),
        open: true,
        saved: Vec::new(),
    }
}

#[::core::prelude::v1::test]
fn switches_projects_preserving_the_agent_tree_and_isolating_the_catalog() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let tmp = tempfile::tempdir().unwrap();
    let catalog = tmp.path().join("items.json");
    // Optional read-only screenshot input. Only the temporary fixture is edited.
    let profile = std::env::var_os("MARK_TEST_PROFILE");
    let mut studio = match profile.as_ref() {
        Some(file) => Project::load(std::path::Path::new(file)).unwrap(),
        None => fixture("Studio", tmp.path().into(), true),
    };
    let mut atlas = fixture("Atlas", tmp.path().join("atlas"), false);
    let chat = |p: &mut Project| {
        p.push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
            .unwrap()
    };
    let saved = chat(&mut studio);
    let active = chat(&mut studio);
    let other = chat(&mut atlas);
    let (a, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (b, _requests_b) = tokio::sync::mpsc::unbounded_channel();
    let (sender, events) = async_channel::unbounded();
    let (second, others) = async_channel::unbounded();
    sender
        .try_send(Event::Workspace {
            briefs: [(saved, "Check the color palette".into())].into(),
            pinned: Default::default(),
        })
        .unwrap();
    second
        .try_send(Event::Workspace {
            briefs: [(other, "Review the onboarding flow".into())].into(),
            pinned: Default::default(),
        })
        .unwrap();
    let line = |key: &str, agent: &str, kind: &str, title: &str, status: &str| Line {
        key: key.into(),
        agent: agent.into(),
        kind: kind.into(),
        title: title.into(),
        status: status.into(),
        ..Default::default()
    };
    let limit = |provider, mins, percent, wait| crate::harness::Limit {
        account: None,
        provider,
        window_minutes: Some(mins),
        label: format!("{provider:?}"),
        used_percent: Some(percent),
        resets_at: Some(crate::subscriptions::now() + wait),
        status: String::new(),
    };
    sender
        .try_send(Event::Subscriptions(
            vec![
                limit(Provider::Codex, 300, 42., 7600),
                limit(Provider::Codex, 10080, 29., 376000),
                limit(Provider::Claude, 300, 15., 9600),
                limit(Provider::Claude, 10080, 58., 191000),
            ],
            None,
        ))
        .unwrap();
    let mut metrics = crate::meter::Metrics::default();
    let clock = metrics.start(false);
    metrics.report(
        &clock,
        &crate::harness::Usage {
            input: Some(28460),
            output: Some(1380),
            total: Some(29840),
            cached_input: Some(18432),
            reasoning_output: Some(428),
            context_used: Some(28416),
            context_limit: Some(128000),
            compactions: Some(0),
            ..Default::default()
        },
    );
    metrics.elapsed_ms = 34500;
    metrics.first_text_ms = Some(1750);
    sender.try_send(Event::flow(active, Panel {
        phase:Phase::Running,
        chat_title:Some("Keyboard navigation".into()),
        provider:Some(Provider::Codex), agent:"Codex · Astra · high".into(),can_steer:true,
        choice:Some(crate::flow::Choice{ login: None, provider:Provider::Codex,model:"gpt-6.2-astra".into(),effort:"high".into()}),
        metrics:Some(Box::new(metrics)), meter_at: Some(std::time::Instant::now()-Duration::from_millis(34500)),
        timeline: vec![
            line("u","","user","Check keyboard navigation in the menu and the dialog.",""),
            line("reply","","assistant","I’ll trace the **tab order** and check where focus lands when the dialog closes.","done"),
            Line {text:"Checking focus restoration and Escape handling".into(),..line("thought","","reasoning","Reasoning summary","done")},
            line("read-menu","","file","Read src/menu.ts","done"),
            line("read-dialog","","file","Read src/dialog.ts","done"),
            line("search-escape","","command","rg -n Escape","done"),
            line("order","Aster","subagent","Check menu focus order","running"),
            Line {text:"PASS  Menu opens on Enter\nPASS  Arrow keys move focus\nPASS  Escape restores focus".into(),..line("test","Aster","command","pnpm test menu","done · 1.6s")},
            line("dialog","Lyra","subagent","Verify dialog focus return","done"),
            line("notes","Lyra","assistant","Closing with `Escape` returns focus to the trigger. The dialog tests pass.","done"),
        ].into(),..Default::default()
    })).unwrap();
    let mut first = None;
    let handle = cx
        .open_window(size(px(1210.), px(860.)), |window, cx| {
            let studio = cx.new(|cx| Desk::new(studio, active, 0, a, events, window, cx));
            let atlas = cx.new(|cx| Desk::new(atlas, other, 0, b, others, window, cx));
            first = Some(studio.clone());
            let host = cx.new(|cx| {
                let mut view =
                    Workspace::new(studio.clone(), None, Default::default(), true, window, cx);
                let space = cx.weak_entity();
                atlas.update(cx, |this, _| {
                    this.front = false;
                    this.space = Some(space);
                });
                view.slots = vec![slot(studio, cx), slot(atlas, cx)];
                view
            });
            cx.new(|cx| gpui::base::Root::new(host, window, cx))
        })
        .unwrap();
    let first = first.unwrap();
    let frame = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
            .unwrap();
    };
    frame(&mut cx);
    let child = format!("thread-agent-{active}-0");
    cx.update_window(handle.into(), |_, w, _| {
        assert!(w.try_find("catalog-toggle").is_some());
        assert_eq!(w.find(child.clone()).label(), Some("Aster"));
        assert!(w.try_find(("orchestrator", active)).is_some());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-threads.png")
        .unwrap();
    let start = cx
        .update_window(handle.into(), |_, w, cx| {
            for id in [
                "brand-drag",
                "title-drag",
                "frame-min",
                "frame-zoom",
                "frame-close",
            ] {
                assert!(w.try_find(id).is_some(), "{id}");
            }
            let start = w.find("project-divider").bounds().center();
            let target = point(start.x + px(235.), start.y + px(105.));
            w.drag(start, target, cx);
            let moved = w.find("project-divider").bounds().center();
            assert!(
                (moved.y - target.y).abs() <= px(2.),
                "expected {target:?} got {moved:?}"
            );
            assert!(first.read(cx).dragging.is_none());
            w.click("catalog-toggle", cx);
            assert!(w.try_find("project-divider").is_none());
            w.click("catalog-toggle", cx);
            assert_eq!(w.find("project-divider").bounds().center(), moved);
            start
        })
        .unwrap();
    frame(&mut cx);
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/split-moved.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        let taller = w.find("project-divider").bounds().center();
        w.drag(taller, point(taller.x, px(25.)), cx);
        let shortest = w.find("project-divider").bounds().center();
        assert!(shortest.y > px(150.) && shortest.y < start.y);
        w.double_click("project-divider", cx);
        assert_eq!(w.find("project-divider").bounds().center(), start);
        w.click(child.clone(), cx);
        w.click("activity-test", cx);
        assert!(w.try_find("result-test").is_some());
        assert!(w.try_find("conversation-usage").is_some());
        assert!(w.try_find("plan-usage").is_some());
    })
    .unwrap();
    frame(&mut cx);
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-command.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        w.click("activity-test", cx);
        w.click("crumb-thread", cx);
        w.click("plan-usage", cx);
        assert!(w.try_find("refresh-usage").is_some());
    })
    .unwrap();
    frame(&mut cx);
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-usage.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        w.click("plan-usage", cx);
        assert!(w.try_find("refresh-usage").is_none());
        w.click("conversation-usage", cx);
        assert!(w.try_find("conversation-meter").is_some());
        // One popover at a time, and Escape closes it.
        w.press("ctrl-u", cx);
        assert!(w.try_find("conversation-meter").is_none());
        w.press("escape", cx);
        assert!(w.try_find("refresh-usage").is_none());
        w.press("ctrl-u", cx);
        assert!(w.try_find("refresh-usage").is_some());
        w.press("ctrl-u", cx);
        w.click("collapse", cx);
        assert!(w.try_find("plan-usage").is_some());
        w.click("expand", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        w.click("catalog-toggle", cx);
        assert!(w.try_find("search").is_none());
        w.click("catalog-toggle", cx);
        w.click(("project", 1usize), cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        assert!(!first.read(cx).front);
        assert!(w.try_find("catalog-toggle").is_none());
        assert!(w.try_find("search").is_none());
        assert!(w.try_find("to-component").is_none());
        assert!(w.try_find(child.clone()).is_none());
        assert_eq!(w.find("saved-0-0").label(), Some("Keyboard navigation"));
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/generic.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| w.click("add-project", cx))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        assert!(w.try_find("popup-menu").is_some());
        w.press("escape", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| w.click("saved-0-0", cx))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        let desk = first.read(cx);
        assert!(desk.front);
        assert_eq!(desk.index, active);
        assert!(w.try_find(child.clone()).is_some());
        assert!(w.try_find("catalog-toggle").is_some());
        w.click("new-chat", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-chat.png")
        .unwrap();
    cx.update_window(handle.into(), |_, w, cx| w.click("model-picker", cx))
        .unwrap();
    frame(&mut cx);
    let mut discovery = Vec::new();
    while let Ok(request) = requests.try_recv() {
        match request {
            Request::Models(Provider::Codex, id) => discovery.push(id),
            Request::Flow(..) | Request::ModelFlow(..) => {
                panic!("Opening the picker must never send a prompt")
            }
            _ => {}
        }
    }
    assert_eq!(discovery.len(), 1);
    sender
        .try_send(Event::Models(
            Provider::Codex,
            discovery[0],
            Ok(crate::harness::Catalog {
                account: None,
                source: "Fixture".into(),
                models: [
                    "gpt-6.3-astra",
                    "gpt-6.2-astra",
                    "gpt-6.2-sol",
                    "gpt-6.1-terra",
                    "gpt-6.1-sol",
                    "gpt-6-astra",
                    "gpt-6-sol",
                    "gpt-6-luna",
                    "gpt-5.6-luna",
                ]
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    let efforts = if i == 1 {
                        vec!["medium", "high"]
                    } else {
                        vec!["low", "medium", "high", "xhigh", "max", "ultra"]
                    };
                    crate::harness::Model {
                        id: id.into(),
                        efforts: efforts.into_iter().map(str::to_string).collect(),
                        images: true,
                        ..Default::default()
                    }
                })
                .collect(),
            }),
        ))
        .unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| {
        w.click("pick-model-Codex-0", cx);
        assert!(w.try_find("model-menu").is_none());
        w.click("model-picker", cx);
        w.click("effort-xhigh", cx);
    })
    .unwrap();
    frame(&mut cx);
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/project-picker.png")
        .unwrap();
    cx.update_window(handle.into(),|_,w,cx|{
        // The second model lacks xhigh, so the choice falls back to medium.
        w.press("down",cx);
        w.press("enter",cx);
        assert!(w.try_find("model-menu").is_none());
        w.press("ctrl-m",cx);
        assert!(w.try_find("effort-xhigh").is_none());
        w.press("right",cx);
        w.press("escape",cx);
        let desk=first.read(cx);
        let request=desk.model_request(Action::Chat(Provider::Codex,"Local fixture".into()),cx);
        assert!(matches!(request,Request::ModelFlow(i,c,Action::Chat(..)) if i==desk.index && c.model=="gpt-6.2-astra" && c.effort=="high"));
        w.press("ctrl-m",cx);
        assert!(w.try_find("model-menu").is_some());
        w.press("escape",cx);
        assert!(w.try_find("model-menu").is_none());
    }).unwrap();
    assert!(requests.try_recv().is_err());
    if profile.is_some() {
        return;
    }
    cx.update_window(handle.into(), |_, w, cx| {
        first.update(cx, |this, cx| this.watch_catalog(w, cx));
    })
    .unwrap();
    frame(&mut cx);
    let reload = |cx: &mut HeadlessAppContext, json: &str| {
        std::fs::write(&catalog, json).unwrap();
        cx.update_window(handle.into(), |_, w, cx| w.click("reload-catalog", cx))
            .unwrap();
        frame(cx);
    };
    std::fs::write(
        &catalog,
        r#"[{"slug":"audio","title":"Audio","group":"Fixture"}]"#,
    )
    .unwrap();
    cx.advance_clock(Duration::from_secs(5));
    frame(&mut cx);
    cx.update(|cx| {
        let desk = first.read(cx);
        assert!(desk.catalog.error.is_none());
        assert!(desk.is_chat());
        assert!(!desk.project.is_available(0));
        assert_eq!(desk.visible, vec![active + 2]);
        assert_eq!(desk.project.items[desk.visible[0]].slug, "audio");
    });
    let mut sent = false;
    while let Ok(request) = requests.try_recv() {
        if let Request::Catalog(items) = request {
            sent = items.len() == 1 && items[0].slug == "audio";
        }
    }
    assert!(sent);
    reload(&mut cx, "[");
    cx.update(|cx| {
        let desk = first.read(cx);
        assert!(desk.catalog.error.is_some());
        assert_eq!(desk.visible, vec![active + 2]);
    });
    reload(
        &mut cx,
        r#"[{"slug":"signal","title":"Mixer","group":"Fixture"}]"#,
    );
    cx.update(|cx| {
        let desk = first.read(cx);
        assert!(desk.catalog.error.is_none());
        assert_eq!(desk.visible, vec![0]);
        assert_eq!(desk.project.items[0].title, "Mixer");
        assert!(desk.project.items[active].is_chat());
    });
}

#[::core::prelude::v1::test]
fn closing_flushes_all_projects_and_releases_their_writers() {
    // Set XDG paths only in a dedicated subprocess, never in the test runner.
    let key = "MARK_PROJECT_TEST_CHILD";
    if std::env::var_os(key).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(crate::tests::TEST_BINARY)
            .args([
                "--exact",
                "ui::workspace::tests::closing_flushes_all_projects_and_releases_their_writers",
                "--nocapture",
            ])
            .env(key, "1")
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(dir.path().join("state/mark/projects.json").is_file());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let roots = ["first", "second"].map(|name| temp.path().join(name));
    for root in &roots {
        std::fs::create_dir(root).unwrap();
        crate::tests::init(root).unwrap();
    }
    let mut project = Project::folder(&roots[0]).unwrap();
    // Simulate process loss before the background worker reaches schema
    // creation. A later desktop launch can finish initializing both ledgers.
    Engine::restore_chats(&mut project).unwrap();
    drop(Engine::reserve(&project).unwrap());
    assert!(projects::saved_chats(&roots[0]).unwrap().is_empty());
    Engine::restore_chats(&mut project).unwrap();
    assert!(project.items.is_empty());
    let index = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let entry = Entry::from_project(&project, None).unwrap();
    let (primary, events, thread) = worker::start(project.clone(), false, None).unwrap();
    let workers = Workers::default();
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let mut workspace = None;
    let handle = cx
        .open_window(size(px(1070.), px(720.)), |window, cx| {
            let desk =
                cx.new(|cx| Desk::new(project, index, 0, primary.clone(), events, window, cx));
            let host =
                cx.new(|cx| Workspace::new(desk, Some(entry), workers.clone(), false, window, cx));
            workspace = Some(host.clone());
            cx.new(|cx| gpui::base::Root::new(host, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let host = workspace.unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        host.update(cx, |this, cx| {
            this.open(Source::Folder(roots[1].clone()), None, w, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let view = host.read(cx);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(!view.busy);
        assert_eq!(view.slots.len(), 2);
        let current = view.current.read(cx);
        assert_eq!(current.project.name(), "second");
        assert!(!current.project.show_components());
        current
            .tx
            .send(Request::Brief(current.index, "Unsent in second".into()))
            .unwrap();
    });
    primary
        .send(Request::Brief(index, "Unsent in first".into()))
        .unwrap();
    // While the second desk is visible the first checkout is replaced.
    // Opening its old controller keeps Stop reachable, but cannot create
    // a chat in either the old desk or the unrelated active project.
    let before = cx.update(|cx| {
        host.read(cx)
            .slots
            .iter()
            .map(|s| s.desk.as_ref().unwrap().read(cx).project.items.len())
            .collect::<Vec<_>>()
    });
    let original = temp.path().join("original");
    std::fs::rename(&roots[0], &original).unwrap();
    std::fs::create_dir(&roots[0]).unwrap();
    crate::tests::init(&roots[0]).unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        host.update(cx, |this, cx| {
            let first = this
                .slots
                .iter()
                .find(|s| s.entry.root == roots[0])
                .unwrap()
                .entry
                .clone();
            this.create_chat(first, w, cx);
            assert!(
                this.error
                    .as_ref()
                    .is_some_and(|s| s.contains("previous checkout"))
            );
            assert_eq!(this.current.read(cx).project.name(), "first");
            assert_eq!(
                before,
                this.slots
                    .iter()
                    .map(|s| s.desk.as_ref().unwrap().read(cx).project.items.len())
                    .collect::<Vec<_>>()
            );
        });
    })
    .unwrap();
    std::fs::rename(&roots[0], temp.path().join("replacement")).unwrap();
    std::fs::rename(original, &roots[0]).unwrap();
    shutdown(&primary, &workers).unwrap();
    thread.join().unwrap();
    assert_eq!(projects::list().unwrap().len(), 2);
    for root in &roots {
        let mut p = Project::folder(root).unwrap();
        Engine::restore_chats(&mut p).unwrap();
        assert_eq!(p.items.len(), 1);
        let chats = projects::saved_chats(root).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].title, format!("Unsent in {}", p.name()));
        assert_eq!(chats[0].slug, p.items[0].slug);
        let (tx, _events, thread) = worker::start(p, false, None).unwrap();
        tx.send(Request::Quit).unwrap();
        thread.join().unwrap();
        assert!(
            crate::project::git_text(root, &["status", "--short"])
                .unwrap()
                .is_empty()
        );
    }
}

#[::core::prelude::v1::test]
fn narrow_idle_frame_keeps_caption_controls_and_components_reachable() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let mut project = fixture("Studio", temp.path().into(), true);
    let chat = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let (tx, _requests) = tokio::sync::mpsc::unbounded_channel();
    let (sender, rx) = async_channel::unbounded();
    sender
        .try_send(Event::Workspace {
            briefs: Default::default(),
            pinned: Default::default(),
        })
        .unwrap();
    let handle = cx
        .open_window(size(px(840.), px(580.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, chat, 0, tx, rx, window, cx));
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let controls = cx
        .update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let start = w.find("project-divider").bounds().center();
            w.drag(start, point(start.x, px(576.)), cx);
            assert!(w.find("project-divider").bounds().center().y < px(390.));
            assert!(w.find("search").bounds().bottom() < px(480.));
            let controls = ["frame-min", "frame-zoom", "frame-close"].map(|id| w.find(id).bounds());
            assert!(w.find("plan-usage").bounds().right() <= controls[0].left());
            assert!(controls[2].right() <= px(840.));
            assert!(w.try_find("jobs").is_none() && w.try_find("decisions").is_none());
            controls
        })
        .unwrap();
    let frame = cx.capture_screenshot(handle.into()).unwrap();
    let scale = frame.width() as f32 / 840.;
    for rect in controls {
        let start = (f32::from(rect.left()) * scale) as u32;
        let end = (f32::from(rect.right()) * scale) as u32;
        assert!(
            (start..end).any(|x| (4..(40. * scale) as u32).any(|y| frame.get_pixel(x, y)[0] > 140)),
            "Window control has no visible glyph"
        );
    }
    frame.save("target/frame-narrow.png").unwrap();
    cx.update_window(handle.into(), |_, w, cx| {
        w.click("frame-close", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert!(cx.windows().is_empty()));
}
