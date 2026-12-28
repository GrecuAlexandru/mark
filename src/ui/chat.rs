//! Conversations run directly in the selected project's local checkout.
use super::*;

impl Desk {
    pub(super) fn is_chat(&self) -> bool {
        self.project.items[self.index].is_chat()
    }
    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.project.verify_checkout() {
            self.agents.error = Some(error.to_string());
            cx.notify();
            return;
        }
        let provider = self
            .agents
            .panels
            .get(&self.index)
            .and_then(|panel| panel.provider)
            .unwrap_or_else(|| self.agents.provider(self.index));
        let empty = self
            .project
            .items
            .iter()
            .enumerate()
            .rev()
            .find(|(i, item)| {
                self.loaded
                    && item.is_chat()
                    && !self.chat_titles.contains_key(i)
                    && !self.names.contains_key(i)
                    && !self.goal_drafts.contains_key(i)
                    && self
                        .agents
                        .unsent
                        .get(i)
                        .is_none_or(|s| s.trim().is_empty())
                    && self.agents.status(*i).is_none()
                    && self.agents.panels.get(i).is_none_or(|p| p.goal.is_none())
                    && self.briefs.get(i).is_none_or(|s| s.trim().is_empty())
            })
            .map(|(i, _)| i);
        let index = if let Some(i) = empty {
            i
        } else {
            let slug = format!("@chat-{}", uuid::Uuid::new_v4());
            let Ok(i) = self.project.push_chat(slug.clone()) else {
                return;
            };
            if self.tx.send(Request::AddChat(i, slug)).is_err() {
                self.project.items.pop();
                self.save_error = Some("The workspace has stopped. Restart Mark.".into());
                return;
            }
            i
        };
        self.expand_active(window, cx);
        self.agents.set_provider(index, provider);
        self.jump_to(index, window, cx);
        self.brief.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    pub(super) fn submit_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded
            || self.submitting.contains(&self.index)
            || self.has_task()
            || self.agents.confirm.is_some()
        {
            return;
        }
        let text = self.brief.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let provider = self.agents.provider(self.index);
        let action = if self.is_chat() {
            Action::Chat(provider, text)
        } else if !self.busy() {
            Action::Create(provider, text)
        } else {
            return;
        };
        if self.command(action, cx) {
            if self.is_chat() {
                self.submitting.insert(self.index);
            }
            self.focus.focus(window, cx);
        }
    }
}

#[cfg(all(test, feature = "ui-tests"))]
#[::core::prelude::v1::test]
fn project_chat_keyboard_starter_and_shift_enter() {
    use gpui::test::TestWindowExt;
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
name="Studio"
root="/fixture"
inventory="catalog.json"
preview="/preview/{slug}"
initial="signal"
"#,
        )
        .unwrap(),
    );
    events
        .try_send(Event::Workspace {
            briefs: Default::default(),
            pinned: Default::default(),
        })
        .unwrap();
    let handle = cx
        .open_window(size(px(1140.), px(770.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(project, 0, 0, tx, rx, window, cx));
            cx.new(|cx| gpui::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-n", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("send-chat").is_some());
        assert!(window.try_find("review").is_none());
    })
    .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save("target/new-chat.png")
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        // A starter fills the empty field. It never sends anything.
        menu_pick("compose-menu", 5, window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let mut created = false;
    let mut starter = false;
    while let Ok(msg) = requests.try_recv() {
        match msg {
            Request::AddChat(1, _) => created = true,
            Request::Brief(1, text) if !text.is_empty() => starter = true,
            Request::Flow(..) | Request::ModelFlow(..) => panic!("A starter may only save a draft"),
            _ => {}
        }
    }
    assert!(created && starter);
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("Check the keyboard flow.", cx);
        window.press("shift-enter", cx);
        window.input("Explain before editing.", cx);
    })
    .unwrap();
    cx.run_until_parked();
    while let Ok(msg) = requests.try_recv() {
        assert!(!matches!(msg, Request::Flow(..)));
    }
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("enter", cx);
        window.press("ctrl-l", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let mut prompts = vec![];
    while let Ok(msg) = requests.try_recv() {
        if let Request::Flow(1, Action::Chat(Provider::Codex, text)) = msg {
            prompts.push(text)
        }
    }
    assert_eq!(
        prompts,
        ["Check the keyboard flow.\nExplain before editing."]
    );
    let original = prompts.remove(0);
    // A worker rejection unlocks the exact draft without a second send.
    events
        .try_send(Event::Submitted(1, original.clone(), false))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-l", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        std::iter::from_fn(|| requests.try_recv().ok())
            .any(|r| matches!(r,Request::Flow(1,Action::Chat(_,ref t)) if t==&original))
    );
    events
        .try_send(Event::Submitted(1, original, true))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-l", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !std::iter::from_fn(|| requests.try_recv().ok()).any(|r| matches!(r, Request::Flow(..)))
    );
}
