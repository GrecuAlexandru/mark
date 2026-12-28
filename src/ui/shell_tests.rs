//! Layout and interaction checks on a clearly fictional project. The gallery
//! renders every state worth looking at into `target/gallery`.
use super::*;
use crate::{
    flow::{Choice, Line, Version},
    harness::Limit,
    projects::Entry as Folder,
};
use gpui::test::TestWindowExt;
use tokio::sync::mpsc::UnboundedReceiver;
use workspace::Workspace;

#[path = "shell_tests/local.rs"]
mod local;
#[path = "shell_tests/stack.rs"]
mod stack;
#[path = "shell_tests/team.rs"]
mod team;

fn line(key: &str, agent: &str, kind: &str, title: &str, text: &str, status: &str) -> Line {
    Line {
        key: key.into(),
        agent: agent.into(),
        kind: kind.into(),
        title: title.into(),
        text: text.into(),
        status: status.into(),
        ..Default::default()
    }
}

const ANSWER: &str = "The menu returns focus to its trigger, and the dialog now does too.

### What changed

- `closeDialog` stores the element that had focus and restores it after the exit transition.
- The menu skips disabled items with **Arrow Down** and wraps at the end.

```ts
export function closeDialog(dialog: Dialog) {
  dialog.close();
  dialog.returnFocus?.focus({ preventScroll: true });
}
```

| Path | Before | After |
| --- | --- | --- |
| Menu, Escape | Trigger | Trigger |
| Dialog, Escape | Body | Trigger |

I left the pointer behavior alone. The remaining gap is the date picker, which has no focus test yet.";

fn story(root: &str) -> Vec<Line> {
    let at = |mut line: Line| {
        line.cwd = root.into();
        line
    };
    vec![
        line(
            "u1",
            "",
            "user",
            "You",
            "Check keyboard navigation in the menu and the dialog. Fix anything that loses focus.",
            "",
        ),
        line(
            "a1",
            "",
            "assistant",
            "Codex",
            "I’ll trace the **tab order** and check where focus lands when the dialog closes.",
            "done",
        ),
        line(
            "r1",
            "",
            "reasoning",
            "Reasoning summary",
            "Checking focus restoration and Escape handling",
            "done · 8.2s",
        ),
        line("r2", "", "reasoning", "Thinking", "", "done · 12.4s"),
        line(
            "f1",
            "",
            "file",
            "Read src/menu.ts",
            "export function menu() {}",
            "done",
        ),
        line(
            "f2",
            "",
            "file",
            "Read src/dialog.ts",
            "export function dialog() {}",
            "done",
        ),
        at(line(
            "s1",
            "",
            "command",
            "rg -n Escape src",
            "src/menu.ts:41: case \"Escape\":\nsrc/dialog.ts:88: if (event.key === \"Escape\") close();",
            "done · Exit 0 · 0.1s",
        )),
        line(
            "c1",
            "Aster",
            "subagent",
            "Check the menu’s focus order",
            "Inspect Tab, arrow keys and Escape in the menu.",
            "running",
        ),
        at(line(
            "c2",
            "Aster",
            "command",
            "pnpm test menu",
            "PASS  Menu opens on Enter\nPASS  Arrow keys move focus\nPASS  Escape restores focus",
            "done · Exit 0 · 1.6s",
        )),
        line(
            "d1",
            "Lyra",
            "subagent",
            "Verify dialog focus return",
            "Close the dialog with Escape and with the button.",
            "done",
        ),
        line(
            "d2",
            "Lyra",
            "assistant",
            "Lyra",
            "Closing with `Escape` leaves focus on the body. The trigger never gets it back.",
            "done",
        ),
        line(
            "e1",
            "",
            "file",
            "Edit src/dialog.ts",
            "+ dialog.returnFocus?.focus({ preventScroll: true });",
            "done",
        ),
        at(line(
            "t1",
            "",
            "command",
            "pnpm test --filter dialog -- --reporter=verbose",
            " ✓ dialog › opens from the keyboard\n ✓ dialog › traps focus\n ✗ dialog › returns focus to the trigger\n\nAssertionError: expected <body> to be <button id=\"open\">\n    at src/dialog.test.ts:52:18\nTests: 1 failed, 2 passed",
            "failed · Exit 1 · 2.4s",
        )),
        line(
            "a2",
            "",
            "assistant",
            "Codex",
            "The restore ran before the exit transition finished. I’m moving it after `close()`.",
            "done",
        ),
        line(
            "e2",
            "",
            "file",
            "Edit src/dialog.ts",
            "- restore();\n+ await exit; restore();",
            "done",
        ),
        line(
            "e3",
            "",
            "file",
            "Edit src/dialog.test.ts",
            "+ await screen.findByRole(\"button\");",
            "done",
        ),
        at(line(
            "t2",
            "",
            "command",
            "pnpm test --filter dialog",
            " ✓ dialog › opens from the keyboard\n ✓ dialog › traps focus\n ✓ dialog › returns focus to the trigger\n\nTests: 3 passed",
            "done · Exit 0 · 2.1s",
        )),
    ]
}

fn turn(key: &str) -> Line {
    let summary = crate::flow::Summary {
        elapsed_ms: 134_000,
        model: "gpt-6.2-astra".into(),
        effort: "high".into(),
        files: 2,
        added: 3,
        removed: 1,
        tokens: Some(139_840),
    };
    Line {
        at: crate::subscriptions::now(),
        ..line(
            key,
            "",
            "turn",
            "",
            &serde_json::to_string(&summary).unwrap(),
            "done",
        )
    }
}

struct Stage {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    host: Entity<Workspace>,
    desk: Entity<Desk>,
    events: async_channel::Sender<Event>,
    requests: UnboundedReceiver<Request>,
    chat: usize,
    other: usize,
    panel: Panel,
}

fn catalog(models: &[(&str, &str, &str, &[&str], bool)]) -> crate::harness::Catalog {
    crate::harness::Catalog {
        account: None,
        source: "Fixture".into(),
        models: models
            .iter()
            .map(|(id, name, note, efforts, images)| crate::harness::Model {
                id: (*id).into(),
                name: (*name).into(),
                note: (*note).into(),
                efforts: efforts.iter().map(|e| e.to_string()).collect(),
                images: *images,
            })
            .collect(),
    }
}

impl Stage {
    fn event(&mut self, event: Event) {
        self.events.try_send(event).unwrap();
        self.frame();
    }
    fn model_event(
        &mut self,
        p: Provider,
        result: Result<crate::harness::Catalog, crate::harness::Problem>,
    ) {
        let id = self
            .cx
            .update(|cx| cx.default_global::<models::Catalogs>().fixture_request(p));
        self.event(Event::Models(p, id, result));
    }
    fn login_event(&mut self, p: Provider, step: crate::harness::login::Step) {
        let id = self
            .cx
            .update(|cx| cx.global::<accounts::Logins>().fixture_id(p));
        self.event(Event::Connect(p, id, step));
    }
    /// What three connected accounts report.
    fn catalogs(&mut self) {
        let four = &["low", "medium", "high", "xhigh"][..];
        let three = &four[..3];
        let none = &["default"][..];
        for (provider, models) in [
            (
                Provider::Codex,
                &[
                    (
                        "gpt-6.2-astra",
                        "",
                        "Frontier model for long and complex coding work",
                        four,
                        true,
                    ),
                    (
                        "gpt-6.2-sol",
                        "",
                        "Balanced for everyday changes",
                        four,
                        true,
                    ),
                    ("gpt-6-luna", "", "Fast and light", three, false),
                ][..],
            ),
            (
                Provider::Claude,
                &[
                    (
                        "claude-opus-5-6",
                        "",
                        "Most capable for complex work",
                        three,
                        true,
                    ),
                    (
                        "claude-sonnet-5-6",
                        "",
                        "Best for everyday tasks",
                        three,
                        true,
                    ),
                    (
                        "claude-haiku-5-5",
                        "",
                        "Fastest for quick answers",
                        three,
                        true,
                    ),
                ][..],
            ),
            (
                Provider::OpenCode,
                &[
                    ("opencode-go/kimi-k3", "Kimi K3", "", three, false),
                    ("opencode-go/glm-6", "GLM 6", "", none, false),
                    (
                        "opencode/hy4-flash-free",
                        "Hy4.1 flash Free",
                        "Free. The provider may keep what you send.",
                        none,
                        false,
                    ),
                ][..],
            ),
        ] {
            self.model_event(provider, Ok(catalog(models)));
        }
    }
    fn signed_out(&mut self, provider: Provider) {
        self.model_event(
            provider,
            Err(crate::harness::Problem::SignedOut(format!(
                "Sign in with your {} plan",
                accounts::account_name(provider)
            ))),
        );
    }
    fn has(&mut self, id: &str) -> bool {
        let id = id.to_owned();
        self.with(|w, _| w.try_find(id).is_some())
    }
    fn sent(&mut self) -> Vec<Request> {
        std::iter::from_fn(|| self.requests.try_recv().ok()).collect()
    }
    fn new(width: f32, height: f32, components: bool) -> Self {
        let mut cx = HeadlessAppContext::with_platform(
            gpui::platform::current_platform(true).text_system(),
            Arc::new(crate::icons::MarkAssets),
            gpui::platform::current_headless_renderer,
        );
        cx.update(|cx| {
            gpui::init(cx);
            configure(cx);
            // A frame shows where things end up, not how they get there.
            cx.set_reduce_motion(true);
        });
        let root = "/fixture/studio";
        let mut project = Project::demo();
        project.items.clear();
        for (slug, title) in [
            ("accordion", "Accordion"),
            ("avatar", "Avatar"),
            ("button", "Button"),
            ("calendar", "Calendar"),
            ("checkbox", "Checkbox"),
            ("combobox", "Combobox"),
            ("command", "Command menu"),
            ("dialog", "Dialog"),
            ("menu", "Menu"),
            ("popover", "Popover"),
            ("slider", "Slider"),
            ("tabs", "Tabs"),
        ] {
            project.items.push(crate::project::Item {
                reference: None,
                slug: slug.into(),
                title: title.into(),
                description: "Keyboard, pointer and touch input with visible focus.".into(),
                group: "Primitives".into(),
            });
        }
        let mut profile = crate::project::Profile {
            name: "Studio".into(),
            root: root.into(),
            ..Default::default()
        };
        profile.ui.components = components;
        project.profile = Some(profile);
        let chat = |project: &mut Project| {
            project
                .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
                .unwrap()
        };
        let other = chat(&mut project);
        let draft = chat(&mut project);
        let main = chat(&mut project);
        let (tx, requests) = tokio::sync::mpsc::unbounded_channel();
        let (events, rx) = async_channel::unbounded();
        events
            .try_send(Event::Workspace {
                briefs: [(draft, "Compare the two color palettes".into())].into(),
                pinned: [2, 7].into(),
            })
            .unwrap();
        let limit = |provider, mins, percent, wait| Limit {
            account: None,
            provider,
            window_minutes: Some(mins),
            label: format!("{provider:?}"),
            used_percent: Some(percent),
            resets_at: Some(crate::subscriptions::now() + wait),
            status: String::new(),
        };
        events
            .try_send(Event::Subscriptions(
                vec![
                    limit(Provider::Codex, 300, 42., 7600),
                    limit(Provider::Codex, 10080, 29., 376_000),
                    limit(Provider::Claude, 300, 15., 9600),
                    limit(Provider::Claude, 10080, 84., 191_000),
                ],
                None,
            ))
            .unwrap();
        let mut metrics = crate::meter::Metrics::default();
        let clock = metrics.start(false);
        metrics.report(
            &clock,
            &crate::harness::Usage {
                input: Some(128_460),
                output: Some(11_380),
                total: Some(139_840),
                cached_input: Some(98_432),
                reasoning_output: Some(4428),
                context_used: Some(58_416),
                context_limit: Some(128_000),
                compactions: Some(0),
                ..Default::default()
            },
        );
        metrics.elapsed_ms = 74_500;
        metrics.first_text_ms = Some(1750);
        let panel = Panel {
            phase: Phase::Running,
            chat_title: Some("Keyboard navigation in the menu and dialog".into()),
            provider: Some(Provider::Codex),
            agent: "Codex · Astra · high".into(),
            can_steer: true,
            can_queue: true,
            workspace: Some(root.into()),
            choice: Some(Choice {
                login: None,
                provider: Provider::Codex,
                model: "gpt-6.2-astra".into(),
                effort: "high".into(),
            }),
            metrics: Some(Box::new(metrics)),
            meter_at: Some(std::time::Instant::now() - Duration::from_millis(74_500)),
            timeline: story(root).into(),
            ..Default::default()
        };
        events.try_send(Event::flow(main, panel.clone())).unwrap();
        events
            .try_send(Event::flow(
                other,
                Panel {
                    phase: Phase::Ready,
                    chat_title: Some("Tidy up the release notes".into()),
                    provider: Some(Provider::Claude),
                    can_resume: true,
                    workspace: Some(root.into()),
                    timeline: vec![
                        line("n1", "", "user", "You", "Tidy up the release notes.", ""),
                        line("n2", "", "assistant", "Claude", ANSWER, "done"),
                    ]
                    .into(),
                    ..Default::default()
                },
            ))
            .unwrap();
        let mut desk = None;
        let mut host = None;
        let window = cx
            .open_window(size(px(width), px(height)), |window, cx| {
                let view = cx.new(|cx| Desk::new(project, main, 0, tx, rx, window, cx));
                desk = Some(view.clone());
                let space =
                    cx.new(|cx| Workspace::new(view, None, Default::default(), true, window, cx));
                space.update(cx, |space, _| {
                    space.stage(
                        Folder {
                            checkout: None,
                            root: root.into(),
                            name: "Studio".into(),
                            profile: None,
                        },
                        Folder {
                            checkout: None,
                            root: "/fixture/atlas".into(),
                            name: "Atlas".into(),
                            profile: None,
                        },
                        ["Review the onboarding flow", "Trace a slow query"],
                    )
                });
                host = Some(space.clone());
                cx.new(|cx| gpui::base::Root::new(space, window, cx))
            })
            .unwrap()
            .into();
        let mut stage = Self {
            cx,
            window,
            host: host.unwrap(),
            desk: desk.unwrap(),
            events,
            requests,
            chat: main,
            other,
            panel,
        };
        stage.frame();
        stage
    }
    fn frame(&mut self) {
        // Layout effects such as following the tail settle on later frames.
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.with(|window, cx| window.render_frame(cx));
        }
    }
    fn with<R>(&mut self, run: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.cx
            .update_window(self.window, |_, window, cx| run(window, cx))
            .unwrap()
    }
    /// Act, then settle.
    fn act(&mut self, run: impl FnOnce(&mut Window, &mut App)) {
        self.with(run);
        self.frame();
    }
    fn send(&mut self, i: usize, panel: Panel) {
        self.events.try_send(Event::flow(i, panel)).unwrap();
        self.frame();
    }
    fn shot(&mut self, name: &str) {
        self.frame();
        std::fs::create_dir_all("target/gallery").unwrap();
        self.cx
            .capture_screenshot(self.window)
            .unwrap()
            .save(format!("target/gallery/{name}.png"))
            .unwrap();
    }
    fn frames(&mut self) -> [usize; 3] {
        self.cx.update(|cx| {
            let panes = &self.desk.read(cx).panes;
            [&panes.rail, &panes.stream, &panes.usage].map(|pane| pane.read(cx).frames)
        })
    }
    fn streaming(&mut self, words: usize) -> Panel {
        let mut panel = self.panel.clone();
        let text = "The focus order now follows the page. ".repeat(words);
        panel
            .timeline
            .push(line("live", "", "assistant", "Codex", &text, "streaming").into());
        panel
    }
    fn finished(&self) -> Panel {
        let mut panel = self.panel.clone();
        panel
            .timeline
            .push(line("a3", "", "assistant", "Codex", ANSWER, "done").into());
        panel.timeline.push(turn("done-1").into());
        Arc::make_mut(&mut panel.timeline[6]).status = "done".into();
        Panel {
            phase: Phase::Ready,
            can_steer: false,
            can_queue: false,
            can_resume: true,
            meter_at: None,
            ..panel
        }
    }
}

#[::core::prelude::v1::test]
fn streaming_repaints_only_the_conversation() {
    let mut stage = Stage::new(1280., 800., true);
    let first = stage.streaming(2);
    stage.send(stage.chat, first);
    let before = stage.frames();
    for words in 3..13 {
        let next = stage.streaming(words);
        stage
            .events
            .try_send(Event::flow(stage.chat, next))
            .unwrap();
        stage.cx.run_until_parked();
    }
    let after = stage.frames();
    assert!(after[1] > before[1], "{before:?} {after:?}");
    assert_eq!(before[0], after[0], "The sidebar repainted");
}

#[::core::prelude::v1::test]
fn reading_position_survives_streaming_switches_and_agents() {
    let mut stage = Stage::new(1100., 560., false);
    let panel = stage.finished();
    stage.send(stage.chat, panel);
    let following = |stage: &mut Stage| {
        let desk = stage.desk.clone();
        stage
            .cx
            .update(|cx| desk.read(cx).agents.thread.following())
    };
    assert!(following(&mut stage));
    assert!(stage.with(|w, _| w.try_find("latest-activity").is_none()));
    stage.act(|w, cx| {
        w.scroll(
            "conversation",
            ScrollDelta::Pixels(point(px(0.), px(420.))),
            cx,
        )
    });
    assert!(!following(&mut stage));
    let place = |stage: &mut Stage| stage.with(|w, _| w.find("activity-t1").bounds().top());
    let top = place(&mut stage);
    // New output below must not move what is being read.
    let mut panel = stage.finished();
    panel
        .timeline
        .push(line("a4", "", "assistant", "Codex", ANSWER, "streaming").into());
    stage.send(stage.chat, panel);
    assert_eq!(place(&mut stage), top);
    let (chat, other) = (stage.chat, stage.other);
    stage.act(|w, cx| w.click(("chat-thread", other), cx));
    stage.act(|w, cx| w.click(("chat-thread", chat), cx));
    assert_eq!(place(&mut stage), top);
    stage.act(|w, cx| w.click(format!("thread-agent-{chat}-0"), cx));
    assert!(stage.with(|w, _| w.try_find("activity-c2").is_some()));
    stage.act(|w, cx| w.click("crumb-thread", cx));
    assert_eq!(place(&mut stage), top);
    stage.act(|w, cx| w.click("latest-activity", cx));
    assert!(following(&mut stage));
}

#[::core::prelude::v1::test]
fn one_column_holds_messages_and_composer_at_every_size() {
    for (width, height) in [(840., 580.), (1280., 720.), (1920., 1080.)] {
        let mut stage = Stage::new(width, height, true);
        let (composer, menu, column) = stage.with(|w, _| {
            (
                w.find("composer").bounds(),
                w.find("activity-t1").bounds(),
                w.find("conversation").bounds(),
            )
        });
        // Rows bleed eight pixels so that their text lines up.
        let inset = f32::from(composer.left() - menu.left());
        assert!((0. ..=8.).contains(&inset), "{width}: {inset}");
        let gap = f32::from(composer.left() - column.left());
        let right = f32::from(column.right() - composer.right());
        assert!((gap - right).abs() <= 1., "{width}: {gap} {right}");
        assert!(composer.size.width <= px(COLUMN));
        assert!(composer.bottom() <= px(height));
        // The accounts never slide under the window controls.
        let (usage, controls) =
            stage.with(|w, _| (w.find("plan-usage").bounds(), w.find("frame-min").bounds()));
        assert!(usage.right() <= controls.left());
        let center = |b: Bounds<Pixels>| f32::from(b.center().y);
        assert!((center(usage) - center(controls)).abs() <= 1.);
    }
}

#[::core::prelude::v1::test]
fn sidebar_resizes_within_limits_and_folds_from_the_keyboard() {
    let mut stage = Stage::new(1280., 800., true);
    let edge = |stage: &mut Stage| stage.with(|w, _| w.find("rail-divider").bounds().center());
    let start = edge(&mut stage);
    stage.act(|w, cx| w.drag(start, point(start.x + px(80.), start.y), cx));
    let wide = edge(&mut stage);
    assert!((wide.x - start.x - px(80.)).abs() <= px(2.));
    stage.act(|w, cx| w.drag(wide, point(px(20.), start.y), cx));
    assert!(edge(&mut stage).x >= px(206.));
    let narrow = edge(&mut stage);
    stage.act(|w, cx| w.drag(narrow, point(px(1200.), start.y), cx));
    assert!(edge(&mut stage).x <= px(424.));
    stage.act(|w, cx| w.double_click("rail-divider", cx));
    assert_eq!(edge(&mut stage).x, start.x);
    // The shortcut works while typing, and the draft survives it.
    stage.act(|w, cx| {
        w.press("ctrl-l", cx);
        w.input("Half a thought", cx);
        w.press("ctrl-b", cx);
    });
    assert!(stage.with(|w, _| w.try_find("rail-divider").is_none()));
    assert!(stage.with(|w, _| w.try_find("plan-usage").is_some()));
    stage.act(|w, cx| w.click("expand", cx));
    let desk = stage.desk.clone();
    let text = stage
        .cx
        .update(|cx| desk.read(cx).agents.reply.read(cx).value().to_string());
    assert_eq!(text, "Half a thought");
}

#[::core::prelude::v1::test]
fn renaming_is_saved_and_can_be_abandoned() {
    let mut stage = Stage::new(1100., 760., false);
    while stage.requests.try_recv().is_ok() {}
    let chat = stage.chat;
    stage.act(|w, cx| w.double_click(("chat-thread", chat), cx));
    assert!(stage.with(|w, _| w.try_find("rename-chat").is_some()));
    stage.act(|w, cx| {
        w.input("Focus audit", cx);
        w.press("enter", cx);
    });
    assert_eq!(
        stage.with(|w, _| w.find(("chat-thread", chat)).label().map(str::to_owned)),
        Some("Focus audit".into())
    );
    let mut saved = Vec::new();
    while let Ok(request) = stage.requests.try_recv() {
        match request {
            Request::Rename(i, name) => saved.push((i, name)),
            Request::Flow(..) | Request::ModelFlow(..) => {
                panic!("Renaming must not reach an agent")
            }
            _ => {}
        }
    }
    assert_eq!(saved, [(chat, "Focus audit".to_owned())]);
    stage.act(|w, cx| w.double_click(("chat-thread", chat), cx));
    stage.act(|w, cx| {
        w.input("Never mind", cx);
        w.press("escape", cx);
    });
    assert_eq!(
        stage.with(|w, _| w.find(("chat-thread", chat)).label().map(str::to_owned)),
        Some("Focus audit".into())
    );
    while let Ok(request) = stage.requests.try_recv() {
        assert!(!matches!(request, Request::Rename(..)));
    }
}

#[::core::prelude::v1::test]
fn search_runs_from_the_keyboard_and_gives_focus_back() {
    let mut stage = Stage::new(1100., 760., true);
    stage.act(|w, cx| w.press("ctrl-p", cx));
    assert!(stage.with(|w, _| w.try_find("palette").is_some()));
    stage.act(|w, cx| w.input("release", cx));
    assert_eq!(
        stage.with(|w, _| w.find("palette-0").label().map(str::to_owned)),
        Some("Tidy up the release notes".into())
    );
    stage.act(|w, cx| w.press("enter", cx));
    let (host, desk) = (stage.host.clone(), stage.desk.clone());
    let other = stage.other;
    stage.cx.update(|cx| {
        assert_eq!(desk.read(cx).index, other);
        assert!(!host.read(cx).searching());
    });
    // Commands sit after the conversations, and Up wraps to the last one.
    stage.act(|w, cx| w.press("ctrl-p", cx));
    stage.act(|w, cx| w.input("sidebar", cx));
    stage.act(|w, cx| {
        w.press("up", cx);
        w.press("down", cx);
        w.press("enter", cx);
    });
    assert!(stage.with(|w, _| w.try_find("rail-divider").is_none()));
    stage.act(|w, cx| w.press("ctrl-p", cx));
    stage.act(|w, cx| w.press("escape", cx));
    assert!(stage.with(|w, _| w.try_find("palette").is_none()));
    stage.act(|w, cx| w.input("Typed after closing", cx));
    let text = stage
        .cx
        .update(|cx| desk.read(cx).agents.reply.read(cx).value().to_string());
    assert_eq!(text, "Typed after closing");
}

#[::core::prelude::v1::test]
fn long_output_opens_at_its_end_and_failures_show_their_reason() {
    let mut stage = Stage::new(1100., 760., false);
    let mut panel = stage.finished();
    let long = (0..5000)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    panel.timeline.push(
        line(
            "big",
            "",
            "command",
            "pnpm build",
            &long,
            "done · Exit 0 · 9.1s",
        )
        .into(),
    );
    stage.send(stage.chat, panel);
    let start = std::time::Instant::now();
    stage.act(|w, cx| w.click("activity-big", cx));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(stage.with(|w, _| w.try_find("full-output-big").is_some()));
    stage.act(|w, cx| w.click("copy-line-big", cx));
    let copied = stage
        .cx
        .update(|cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied, long);
    stage.act(|w, cx| w.click("full-output-big", cx));
    assert!(stage.with(|w, _| w.try_find("full-output-big").is_none()));
}

#[::core::prelude::v1::test]
fn a_retired_conversation_is_readable_and_has_nowhere_to_type() {
    let mut stage = Stage::new(1100., 760., false);
    let mut panel = stage.finished();
    panel.legacy = true;
    panel.can_resume = false;
    panel.revisions = vec![Version {
        id: "0ld".into(),
        label: "Version 1".into(),
        files: vec!["src/dialog.ts".into()],
        reviewed: false,
    }];
    stage.send(stage.chat, panel);
    stage.with(|w, _| {
        assert!(w.try_find("view-only").is_some());
        assert!(w.try_find("composer").is_none());
        assert!(w.try_find("thread-draft").is_some());
        assert!(w.try_find("inspect-0").is_none() && w.try_find("check-0").is_none());
    });
}

#[::core::prelude::v1::test]
fn the_model_menu_opens_complete_and_is_driven_from_the_keyboard() {
    let mut stage = Stage::new(1100., 760., false);
    stage.catalogs();
    stage.act(|w, cx| w.click("new-chat", cx));
    stage.sent();
    stage.act(|w, cx| w.press("ctrl-m", cx));
    // Everything was read before the menu opened, so nothing is asked now.
    assert!(stage.has("pick-model-Codex-0") && stage.has("pick-model-OpenCode-2"));
    assert!(
        !stage
            .sent()
            .iter()
            .any(|r| matches!(r, Request::Models(..)))
    );
    let height = |stage: &mut Stage| stage.with(|w, _| w.find("model-menu").bounds().size.height);
    let full = height(&mut stage);
    for _ in 0..4 {
        stage.act(|w, cx| w.press("down", cx));
    }
    assert_eq!(height(&mut stage), full);
    // Typing filters across accounts, by name or by account.
    stage.act(|w, cx| w.input("opus", cx));
    assert!(stage.has("pick-model-Claude-0") && !stage.has("pick-model-Codex-0"));
    stage.act(|w, cx| w.press("enter", cx));
    assert!(!stage.has("model-menu"));
    let chosen = |stage: &mut Stage| {
        let desk = stage.desk.clone();
        stage.cx.update(|cx| {
            let desk = desk.read(cx);
            desk.choice(desk.agents.provider(desk.index))
        })
    };
    assert_eq!(chosen(&mut stage).model, "claude-opus-5-6");
    // Escape clears the filter first, then closes, and the field has focus.
    stage.act(|w, cx| w.press("ctrl-m", cx));
    stage.act(|w, cx| w.input("zzz", cx));
    assert!(!stage.has("pick-model-Claude-0"));
    stage.act(|w, cx| w.press("escape", cx));
    assert!(stage.has("pick-model-Claude-0"));
    stage.act(|w, cx| {
        w.press("left", cx);
        w.press("escape", cx);
        w.input("Hello", cx);
        w.press("enter", cx);
    });
    let sent = stage.sent();
    assert!(
        sent.iter().any(|r| matches!(r,
            Request::ModelFlow(_, c, Action::Chat(Provider::Claude, text))
                if text == "Hello" && c.model == "claude-opus-5-6")),
        "{:?}",
        chosen(&mut stage)
    );
}

#[::core::prelude::v1::test]
fn a_new_chat_starts_with_the_last_pick_or_an_account_that_works() {
    let mut stage = Stage::new(1100., 760., false);
    let chosen = |stage: &mut Stage| {
        let desk = stage.desk.clone();
        stage.cx.update(|cx| {
            let desk = desk.read(cx);
            desk.choice(desk.agents.provider(desk.index))
        })
    };
    stage.act(|w, cx| w.click("new-chat", cx));
    stage.signed_out(Provider::Codex);
    // The usual account is gone. The first list that arrives takes over.
    stage.model_event(
        Provider::OpenCode,
        Ok(catalog(&[(
            "opencode-go/kimi-k3",
            "Kimi K3",
            "",
            &["default"],
            false,
        )])),
    );
    assert_eq!(chosen(&mut stage).model, "opencode-go/kimi-k3");
    stage.catalogs();
    stage.act(|w, cx| w.click("model-picker", cx));
    stage.act(|w, cx| w.click("pick-model-Codex-1", cx));
    // A pick stays with its conversation and starts the next one.
    let chat = stage.chat;
    stage.act(|w, cx| w.click(("chat-thread", chat), cx));
    assert_eq!(chosen(&mut stage).model, "gpt-6.2-astra");
    stage.act(|w, cx| w.click("new-chat", cx));
    assert_eq!(chosen(&mut stage).model, "gpt-6.2-sol");
}

#[::core::prelude::v1::test]
fn an_account_connects_from_the_model_menu_and_reports_each_step() {
    use crate::harness::login::{Reply, Step};
    let mut stage = Stage::new(1100., 760., false);
    stage.catalogs();
    stage.signed_out(Provider::Claude);
    stage.act(|w, cx| w.click("new-chat", cx));
    stage.act(|w, cx| w.click("model-picker", cx));
    assert!(!stage.has("pick-model-Claude-0"));
    let before = stage
        .sent()
        .into_iter()
        .find_map(|r| match r {
            Request::Models(Provider::Claude, id) => Some(id),
            _ => None,
        })
        .unwrap();
    stage.act(|w, cx| w.click("connect-model-Claude", cx));
    assert!(stage.has("usage") && !stage.has("model-menu"));
    let sent = stage.sent();
    let [Request::Connect(Provider::Claude, id)] = sent.as_slice() else {
        panic!("Expected a single Claude login")
    };
    let page = |url: &str| {
        Event::Connect(
            Provider::Claude,
            *id,
            Step::Page {
                url: url.into(),
                code: None,
            },
        )
    };
    stage.event(page("https://claude.ai/oauth/fixture"));
    stage.act(|w, cx| w.click("login-code", cx));
    stage.act(|w, cx| {
        w.input("fixture-code", cx);
        w.press("enter", cx);
    });
    assert!(matches!(
        stage.sent().as_slice(),
        [Request::ConnectReply(Provider::Claude, current, Reply::Code(code))] if current == id && code == "fixture-code"
    ));
    // Closing the panel does not end the sign-in. Its success reads the list.
    stage.act(|w, cx| w.press("escape", cx));
    assert!(!stage.has("usage"));
    stage.event(Event::Connect(Provider::Claude, *id, Step::Done));
    // The menu had asked before the sign-in. That answer is out of date
    // even if it arrives after the new catalog.
    let after = stage
        .sent()
        .into_iter()
        .find_map(|r| match r {
            Request::Models(Provider::Claude, id) => Some(id),
            _ => None,
        })
        .unwrap();
    assert_ne!(before, after);
    stage.event(Event::Models(
        Provider::Claude,
        after,
        Ok(catalog(&[("active", "", "", &["high"], true)])),
    ));
    stage.event(Event::Models(
        Provider::Claude,
        before,
        Err(crate::harness::Problem::SignedOut("previous".into())),
    ));
    assert_eq!(
        stage.cx.update(|cx| models::access(Provider::Claude, cx)),
        accounts::Access::Ready
    );
    // A late step of a cancelled sign-in must not bring it back.
    stage.event(page("https://claude.ai/oauth/late"));
    let desk = stage.desk.clone();
    assert!(
        !stage.cx.update(|cx| {
            accounts::signing_in(Provider::Claude, cx) || desk.read(cx).usage_open
        })
    );
}

#[::core::prelude::v1::test]
fn a_turn_ends_without_moving_its_last_row() {
    let mut stage = Stage::new(1100., 760., false);
    let chat = stage.chat;
    let mut running = stage.finished();
    running.timeline.pop();
    running.phase = Phase::Running;
    running.can_steer = true;
    running.meter_at = Some(std::time::Instant::now());
    stage.send(chat, running);
    let live = stage.with(|w, _| w.find("agent-status").bounds());
    let label = stage.with(|w, _| w.find("agent-status").label().map(str::to_owned));
    assert_eq!(label.as_deref(), Some("Thinking"));
    let done = stage.finished();
    stage.send(chat, done);
    assert!(!stage.has("agent-status"));
    let turn = stage.with(|w, _| w.find("turn-done-1").bounds());
    assert!((turn.center().y - live.center().y).abs() <= px(1.));
    // Thinking without a summary says how long it took and opens nothing.
    let mut stage = Stage::new(1100., 1500., false);
    assert!(stage.has("thought-r2") && !stage.has("activity-r2"));
}

#[::core::prelude::v1::test]
fn a_failed_turn_offers_the_sign_in_that_would_fix_it() {
    let mut stage = Stage::new(1100., 760., false);
    let (chat, done) = (stage.chat, stage.finished());
    stage.sent();
    stage.send(
        chat,
        Panel {
            phase: Phase::Failed,
            status: "Sign in with your ChatGPT plan".into(),
            ..done
        },
    );
    assert!(!stage.has("connect-failed"));
    assert!(
        stage
            .sent()
            .iter()
            .any(|r| matches!(r, Request::Models(Provider::Codex, _)))
    );
    stage.signed_out(Provider::Codex);
    stage.act(|w, cx| w.click("connect-failed", cx));
    assert!(
        stage
            .sent()
            .iter()
            .any(|r| matches!(r, Request::Connect(Provider::Codex, _)))
    );
}

/// The word for what the agent does moves while someone can watch it.
#[::core::prelude::v1::test]
fn the_live_word_moves_only_when_motion_is_welcome() {
    let mut stage = Stage::new(1440., 900., false);
    let look = |stage: &mut Stage, name: &str| {
        stage.cx.advance_clock(Duration::from_millis(350));
        stage.shot(name);
        let area = stage.with(|w, _| w.find("agent-status").bounds());
        let image = stage.cx.capture_screenshot(stage.window).unwrap();
        let scale = image.width() as f32 / 1440.;
        let at = |v: Pixels| (f32::from(v) * scale) as u32;
        (at(area.top())..at(area.bottom()))
            .flat_map(|y| (at(area.left())..at(area.right())).map(move |x| (x, y)))
            .map(|(x, y)| image.get_pixel(x, y).0)
            .collect::<Vec<_>>()
    };
    let still = look(&mut stage, "30-live-still");
    assert_eq!(still, look(&mut stage, "30-live-still"));

    stage.cx.update(|cx| cx.set_reduce_motion(false));
    stage.act(|w, _| w.activate_window());
    let frames: Vec<_> = (1..=4)
        .map(|n| look(&mut stage, &format!("30-live-moving-{n}")))
        .collect();
    assert!(frames.windows(2).all(|pair| pair[0] != pair[1]));
    assert!(frames.iter().all(|frame| frame.len() == still.len()));
}

/// Rendered for review by eye. Each file name says what it shows.
#[::core::prelude::v1::test]
fn gallery_accounts() {
    use crate::harness::{Problem, login::Step};
    let mut stage = Stage::new(1440., 900., true);
    stage.catalogs();
    stage.model_event(
        Provider::OpenCode,
        Err(Problem::Missing(Provider::OpenCode)),
    );
    stage.signed_out(Provider::Claude);
    stage.act(|w, cx| w.click("plan-usage", cx));
    stage.shot("21-accounts");
    stage.act(|w, cx| w.click("connect-plans-Claude", cx));
    stage.login_event(
        Provider::Claude,
        Step::Page {
            url: "https://claude.ai/oauth/fixture".into(),
            code: None,
        },
    );
    stage.shot("22-connecting-claude");
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.click("new-chat", cx));
    stage.act(|w, cx| w.press("ctrl-m", cx));
    stage.shot("23-models-with-one-account");
    stage.act(|w, cx| w.press("escape", cx));
    for p in Provider::ALL {
        stage.signed_out(p);
    }
    stage.login_event(
        Provider::Claude,
        Step::Failed("The sign-in took too long".into()),
    );
    stage.shot("24-nothing-connected");
    stage.act(|w, cx| w.click("connect-welcome-OpenCode", cx));
    stage.login_event(
        Provider::OpenCode,
        Step::Page {
            url: "https://opencode.ai/console/device?user_code=FIXT-CODE".into(),
            code: Some("FIXT-CODE".into()),
        },
    );
    stage.shot("25-connecting-opencode");
}

#[::core::prelude::v1::test]
fn gallery_chat() {
    let mut stage = Stage::new(1440., 900., false);
    stage.catalogs();
    let chat = stage.chat;
    let panel = stage.streaming(9);
    stage.send(chat, panel);
    stage.shot("26-writing");
    let mut panel = stage.panel.clone();
    panel.status = "Retrying · The server is overloaded".into();
    stage.send(chat, panel);
    stage.shot("29-retrying");
    let done = stage.finished();
    stage.send(chat, done);
    stage.act(|w, cx| w.click("activity-edits:e2", cx));
    stage.act(|w, cx| w.click("activity-e2", cx));
    stage.shot("27-edits-open");
    stage.act(|w, cx| w.click("model-picker", cx));
    stage.act(|w, cx| w.input("k", cx));
    stage.shot("28-model-filter");
}

/// Rendered for review by eye. Each file name says what it shows.
#[::core::prelude::v1::test]
fn gallery_running() {
    let mut stage = Stage::new(1440., 900., true);
    stage.shot("01-running-1440x900");
    stage.act(|w, cx| w.click("activity-t1", cx));
    stage.shot("02-failed-command");
    stage.act(|w, cx| w.click("activity-t1", cx));
    stage.act(|w, cx| w.click("activity-explore:f1", cx));
    stage.act(|w, cx| w.click("activity-t2", cx));
    stage.shot("03-expanded");
    let chat = stage.chat;
    stage.act(|w, cx| w.click(format!("thread-agent-{chat}-0"), cx));
    stage.shot("04-subagent");
    stage.act(|w, cx| w.click("crumb-thread", cx));
}

#[::core::prelude::v1::test]
fn gallery_popovers() {
    let mut stage = Stage::new(1440., 900., true);
    let chat = stage.chat;
    stage.act(|w, cx| w.click("plan-usage", cx));
    stage.shot("05-usage");
    stage.act(|w, cx| w.click("plan-usage", cx));
    stage.act(|w, cx| w.click("conversation-usage", cx));
    stage.shot("06-conversation-usage");
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.press("ctrl-p", cx));
    stage.shot("07-search");
    stage.act(|w, cx| w.input("dialog", cx));
    stage.shot("08-search-query");
    stage.act(|w, cx| w.press("escape", cx));
    let mut asking = stage.panel.clone();
    asking.approval = Some((
        "ask".into(),
        "Run `pnpm install --offline` in /fixture/studio?".into(),
    ));
    stage.send(chat, asking);
    stage.shot("09-approval");
}

#[::core::prelude::v1::test]
fn gallery_finished() {
    let mut stage = Stage::new(1440., 900., true);
    let chat = stage.chat;
    let done = stage.finished();
    stage.send(chat, done.clone());
    stage.shot("10-finished");
    stage.act(|w, cx| w.press("ctrl-m", cx));
    stage.catalogs();
    stage.shot("11-models");
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.hover(("chat-thread", chat), cx));
    stage.act(|w, cx| w.right_click(("chat-thread", chat), cx));
    stage.shot("12-context-menu");
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.double_click(("chat-thread", chat), cx));
    stage.shot("13-rename");
    stage.act(|w, cx| w.press("escape", cx));
    stage.send(
        chat,
        Panel {
            phase: Phase::Failed,
            status: "The client closed its connection. Your message was not sent.".into(),
            ..done
        },
    );
    stage.shot("14-failed");
    stage.act(|w, cx| w.press("ctrl-b", cx));
    stage.shot("15-collapsed");
    stage.act(|w, cx| w.press("ctrl-b", cx));
}

#[::core::prelude::v1::test]
fn gallery_new_and_components() {
    let mut stage = Stage::new(1440., 900., true);
    stage.act(|w, cx| w.click("new-chat", cx));
    stage.shot("16-new-chat");
    stage.act(|w, cx| w.click("compose-menu", cx));
    stage.shot("17-compose-menu");
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.click(("component", 7usize), cx));
    stage.shot("18-component");
    let versions = ["Version 1", "Version 2"]
        .into_iter()
        .enumerate()
        .map(|(n, label)| Version {
            id: format!("{n}f3ac91b7d204"),
            label: label.into(),
            files: vec!["src/dialog.ts".into(), "src/dialog.test.ts".into()],
            reviewed: n == 0,
        })
        .collect::<Vec<_>>();
    let mut task = stage.finished();
    task.chat_title = None;
    task.can_check = true;
    task.revisions = versions;
    task.status = "Saved Version 2 · 2 changed files".into();
    stage.send(7, task);
    stage.shot("19-component-task");
    stage.act(|w, cx| w.click("thread-draft", cx));
    stage.shot("20-component-revisions");
}

#[::core::prelude::v1::test]
fn gallery_sizes() {
    for (name, width, height) in [
        ("30-minimum-840x580", 840., 580.),
        ("31-1280x720", 1280., 720.),
        ("32-1920x1080", 1920., 1080.),
    ] {
        let mut stage = Stage::new(width, height, true);
        let done = stage.finished();
        stage.send(stage.chat, done);
        stage.shot(name);
        if height < 600. {
            // The tallest popovers stay inside the smallest window.
            stage.catalogs();
            stage.signed_out(Provider::Claude);
            stage.act(|w, cx| w.click("plan-usage", cx));
            let bottom = stage.with(|w, _| w.find("usage").bounds().bottom());
            assert!(bottom <= px(height), "{bottom}");
            stage.act(|w, cx| w.press("escape", cx));
            stage.act(|w, cx| w.click("new-chat", cx));
            stage.act(|w, cx| w.press("ctrl-m", cx));
            let menu = stage.with(|w, _| w.find("model-menu").bounds());
            assert!(
                menu.top() >= px(0.) && menu.bottom() <= px(height),
                "{menu:?}"
            );
            stage.shot("33-models-840x580");
        }
    }
}
