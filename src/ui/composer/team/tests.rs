use super::*;

#[::core::prelude::v1::test]
fn one_message_prefix_keeps_assignments_and_explicit_roles() {
    let task = "  Review Øresund\n\nKeep this example intact: /goal /team /views";
    let mut draft = task.to_owned();
    for (command, prefix) in [
        (Command::Team, "/team "),
        (Command::Goal, "/goal /team "),
        (Command::Views, "/goal /team /views "),
    ] {
        let (at, edit) = command.insertion(&draft).unwrap();
        draft.insert_str(at, &edit);
        assert_eq!(draft, format!("{prefix}{task}"));
        assert!(command.insertion(&draft).is_none());
    }
    let parsed = instruction(&draft);
    assert!(parsed.goal && parsed.grant.views());
    assert_eq!(parsed.text, task.trim_start());
    for (mut draft, expected) in [
        (String::new(), "/team /views "),
        ("/goal /team".into(), "/goal /team /views "),
        (
            "@opus ask about the layout".into(),
            "@opus /views ask about the layout",
        ),
    ] {
        let (at, edit) = Command::Views.insertion(&draft).unwrap();
        draft.insert_str(at, &edit);
        assert_eq!(draft, expected);
    }
}

#[cfg(feature = "ui-tests")]
#[::core::prelude::v1::test]
fn gallery_team_menu_preserves_the_draft_until_enter() {
    use gpui::test::TestWindowExt;
    use std::fs;

    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let dir = tempfile::tempdir().unwrap();
    crate::tests::init(dir.path()).unwrap();
    let path = dir.path().join("trusted.toml");
    fs::write(
        &path,
        format!(
            "name='Studio'\nroot={:?}\ninventory='catalog.json'",
            dir.path()
        ),
    )
    .unwrap();
    let mut project = Project::load(&path).unwrap();
    let chat = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let draft = "Review the toggle at phone width.";
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    events
        .try_send(Event::Workspace {
            briefs: [(chat, draft.into())].into(),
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
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-a", cx);
        window.click("compose-menu", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    fs::create_dir_all("target/gallery").unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/gallery/team-menu.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("/goal /team", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("opus-access").label(),
            Some("Opus can read and edit project files and run commands.")
        );
        window.click("compose-menu", cx);
        window.render_frame(cx);
        window.click("/views", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let mut saves = vec![];
    while let Ok(request) = requests.try_recv() {
        match request {
            Request::Brief(i, text) if i == chat => saves.push(text),
            Request::Flow(..) | Request::ModelFlow(..) => {
                panic!("Team options must only edit the draft")
            }
            _ => {}
        }
    }
    let expected = format!("/goal /team /views {draft}");
    assert_eq!(saves, [format!("/goal /team {draft}"), expected.clone()]);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("opus-access").label(),
            Some("Astra designs first. Opus can propose a second version for you to compare.")
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let mut submissions = vec![];
    while let Ok(request) = requests.try_recv() {
        if let Request::Flow(i, Action::Chat(Provider::Codex, text)) = request {
            assert_eq!(i, chat);
            submissions.push(text);
        }
    }
    assert_eq!(submissions, [expected]);
}
