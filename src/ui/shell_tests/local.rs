//! Exercise the real controls and inspect the worker boundary. No provider is
//! attached. Only disposable inputs back extension discovery and Git review.
use super::*;
use crate::{
    checkout::{self, Scope},
    engine::{
        changes::{Query, Response},
        goals::{Edit, Goal, State as GoalState},
    },
    flow::{ChildTarget, Page, Participant},
};
use gpui::test::TestQueryExt;
use std::fs;
use uuid::Uuid;

pub(super) const SIZES: [(f32, f32); 2] = [(1440., 900.), (840., 580.)];

impl Stage {
    fn ready(width: f32, height: f32) -> Self {
        let mut stage = Stage::new(width, height, false);
        stage.catalogs();
        stage.send(stage.chat, stage.finished());
        stage
    }

    pub(super) fn local_shot(&mut self, name: &str, controls: &[&str]) {
        let size = self.with(|w, _| w.viewport_size());
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        self.shot(&format!("{name}-{width}x{height}"));
        self.with(|w, _| {
            for id in controls {
                let control = w.find((*id).to_owned());
                let b = control.bounds();
                assert!(
                    control.visible()
                        && b.left() >= px(0.)
                        && b.top() >= px(0.)
                        && b.right() <= size.width
                        && b.bottom() <= size.height,
                    "{name} · {id} outside {size:?} at {b:?}"
                );
            }
        });
    }

    // Saving a local draft or asking for usage can accompany an interaction.
    // Never discard an unexpected turn, decision, undo or search request.
    pub(super) fn commands(&mut self) -> Vec<Request> {
        self.sent()
            .into_iter()
            .filter(|r| {
                matches!(
                    r,
                    Request::Flow(..)
                        | Request::ReviewDesign(..)
                        | Request::KeepDesign(..)
                        | Request::ModelFlow(..)
                        | Request::Checkout(..)
                        | Request::Search(..)
                )
            })
            .collect()
    }

    fn one_command(&mut self) -> Request {
        let mut requests = self.commands();
        assert_eq!(requests.len(), 1);
        requests.pop().unwrap()
    }

    pub(super) fn one_action(&mut self) -> Action {
        match self.one_command() {
            Request::Flow(i, action) | Request::ModelFlow(i, _, action) if i == self.chat => action,
            _ => panic!("Expected an action in the open conversation"),
        }
    }

    fn checkout_query(&mut self) -> (Uuid, Query) {
        match self.one_command() {
            Request::Checkout(i, token, query) if i == self.chat => (token, query),
            _ => panic!("Expected a checkout request in the open conversation"),
        }
    }

    fn show_overview(&mut self, info: &checkout::Overview) {
        let (token, query) = self.checkout_query();
        assert!(matches!(query, Query::Overview));
        self.event(Event::Checkout(token, Ok(Response::Overview(info.clone()))));
    }

    pub(super) fn reply_text(&mut self) -> String {
        self.cx
            .update(|cx| self.desk.read(cx).agents.reply.read(cx).value().to_string())
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.act(|w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            w.press("ctrl-v", cx);
        });
    }

    fn goal_edit(&mut self, goal: &Goal) -> Edit {
        match self.one_action() {
            Action::Goal(Some(key), edit) if key == goal.id => edit,
            other => panic!("Expected an edit to the saved goal, got {other:?}"),
        }
    }
}

#[::core::prelude::v1::test]
fn reply_requires_workspace_and_acknowledges_the_right_background_recovery() {
    let mut stage = Stage::ready(900., 620.);
    let chat = stage.chat;
    stage.cx.update(|cx| {
        stage.desk.update(cx, |desk, cx| {
            desk.loaded = false;
            cx.notify();
        })
    });
    stage.frame();
    stage.sent();
    stage.act(|w, cx| w.press("ctrl-l", cx));
    stage.paste("should not appear");
    stage.act(|w, cx| w.press("enter", cx));
    assert!(stage.reply_text().is_empty());
    assert!(stage.commands().is_empty());
    stage.event(Event::Replies([(chat, "Later edit".into())].into()));
    stage.event(Event::Workspace {
        briefs: Default::default(),
        pinned: Default::default(),
    });
    assert_eq!(stage.reply_text(), "Later edit");
    stage.act(|w, cx| w.press("ctrl-n", cx));
    let now = stage.cx.update(|cx| stage.desk.read(cx).index);
    assert_ne!(now, chat);
    stage.sent();
    let receipt = Uuid::new_v4();
    stage.event(Event::Unsent(chat, receipt, "Rejected".into()));
    let sent = stage.sent();
    let expected = "Rejected\n\nLater edit";
    assert!(sent.iter().any(
        |r| matches!(r,Request::RestoredReply(i,id,s) if *i==chat && *id==receipt && s==expected)
    ));
    assert!(stage.reply_text().is_empty());
    let desk = stage.desk.clone();
    stage.act(|w, cx| desk.update(cx, |d, cx| d.jump_to(chat, w, cx)));
    assert_eq!(stage.reply_text(), expected);
    assert!(stage.commands().is_empty());
}

#[::core::prelude::v1::test]
fn gallery_local_goals_need_explicit_authorization() {
    const OUTLINE: &str = "Restore focus after closing the dialog\nCover Escape with a regression test\nCheck the close button";
    const EVIDENCE: &str = "The Escape test passes in Chromium.";
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let chat = stage.chat;
        stage.act(|w, cx| w.press("ctrl-g", cx));
        stage.paste(OUTLINE);
        stage.act(|w, cx| {
            w.click("goal-turns", cx);
            w.click("goal-budget", cx);
        });
        stage.local_shot("34-goal-editor", &["goal-mode", "save-goal"]);
        stage.act(|w, cx| w.click("goal-mode", cx));
        stage.act(|w, cx| w.press("escape", cx));
        stage.act(|w, cx| w.click("open-goal", cx));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("save-goal", cx));
        assert!(
            matches!(stage.one_action(), Action::Goal(None, Edit::Create {
            outline, max_turns: 1, token_budget: 10_000, native: false
        }) if outline == OUTLINE)
        );

        let mut goal =
            Goal::new("studio".into(), "focus".into(), OUTLINE, 1, 10_000, false).unwrap();
        let mut panel = stage.finished();
        panel.goal = Some(Box::new(goal.clone()));
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.press("escape", cx));
        stage.act(|w, cx| w.click("open-goal", cx));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("run-goal", cx));
        assert!(matches!(stage.goal_edit(&goal), Edit::Run));

        goal.state = GoalState::Running;
        goal.session = Some("fixture-thread".into());
        goal.provider = Some(Provider::Codex);
        goal.checkpoint = "Checking focus after Escape".into();
        stage.send(
            chat,
            Panel {
                goal: Some(Box::new(goal.clone())),
                goal_running: true,
                ..stage.panel.clone()
            },
        );
        assert!(!stage.has("run-goal"));
        stage.act(|w, cx| w.click("pause-goal", cx));
        assert!(matches!(stage.goal_edit(&goal), Edit::Pause));

        goal.state = GoalState::Paused;
        goal.turns = 1;
        goal.tokens = Some(4520);
        goal.seconds = Some(48);
        goal.milestones[0].reported = true;
        goal.checkpoint = "Review the test result before continuing.".into();
        panel.goal = Some(Box::new(goal.clone()));
        stage.send(chat, panel.clone());
        stage.act(|w, cx| {
            let field = w
                .elements()
                .into_iter()
                .find(|e| e.author_id() == Some("goal-input"))
                .expect("Checkpoint field");
            w.click(field.path().last().unwrap().clone(), cx);
        });
        stage.paste(EVIDENCE);
        stage.local_shot(
            "35-goal-checkpoint",
            &["run-goal", "unlimit-goal", "goal-evidence"],
        );
        stage.act(|w, cx| w.click("goal-evidence", cx));
        assert!(matches!(stage.goal_edit(&goal), Edit::Evidence(text) if text == EVIDENCE));
        goal.evidence.push(EVIDENCE.into());
        panel.goal = Some(Box::new(goal.clone()));
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.click(("goal-check", 0usize), cx));
        assert!(matches!(stage.goal_edit(&goal), Edit::Toggle(0)));
        goal.milestones[0].checked = true;
        panel.goal = Some(Box::new(goal.clone()));
        stage.send(chat, panel);
        stage.act(|w, cx| w.click("cancel-goal", cx));
        stage.act(|w, cx| w.click("keep-goal", cx));
        stage.act(|w, cx| w.press("escape", cx));
        stage.local_shot("36-paused-goal", &["open-goal", "composer"]);
        stage.act(|w, cx| w.click("open-goal", cx));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("run-goal", cx));
        assert!(matches!(stage.goal_edit(&goal), Edit::Run));
    }
}

#[::core::prelude::v1::test]
fn gallery_local_history_quotes_preserve_the_draft() {
    let archived = line(
        "old",
        "Aster",
        "assistant",
        "Aster",
        "Escape returns focus to the trigger.\nThe close button still needs a test.",
        "done",
    );
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.act(|w, cx| {
            w.press("ctrl-l", cx);
            w.input("Verify this.", cx);
            w.press("ctrl-f", cx);
        });
        let Request::Search(i, first, q, i64::MAX) = stage.one_command() else {
            panic!("Expected the initial conversation page")
        };
        assert!(i == stage.chat && q.is_empty());
        stage.event(Event::Results(first, Ok(Page::default())));
        stage.act(|w, cx| {
            w.input("trigger", cx);
            w.press("enter", cx);
        });
        let Request::Search(i, token, q, i64::MAX) = stage.one_command() else {
            panic!("Expected a submitted history query")
        };
        assert!(i == stage.chat && q == "trigger" && token != first);
        stage.event(Event::Results(
            token,
            Ok(Page {
                entries: vec![archived.clone().into()],
                older: Some(51),
            }),
        ));
        stage.event(Event::Results(first, Ok(Page::default())));
        stage.local_shot("37-quote-history", &["quote-old", "older"]);
        stage.act(|w, cx| w.click("quote-old", cx));
        assert!(!stage.has("back-to-thread"));
        assert_eq!(
            stage.reply_text(),
            "Verify this.\n\nEarlier conversation excerpt\n> Escape returns focus to the trigger.\n> The close button still needs a test.\n"
        );
        stage.local_shot("38-quoted-draft", &["composer", "resume-agent"]);
        assert!(stage.commands().is_empty());
    }
}

#[::core::prelude::v1::test]
fn gallery_local_changes_only_confirm_the_previewed_turn() -> anyhow::Result<()> {
    const BEFORE: &str = "export function closeDialog(dialog) {\n  dialog.close();\n}\n";
    const AFTER: &str =
        "export function closeDialog(dialog) {\n  dialog.close();\n  dialog.trigger?.focus();\n}\n";
    for (width, height) in SIZES {
        // Generate the same opaque receipt that the real worker returns. The
        // file already has staged and unstaged changes before the agent edit.
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("studio");
        fs::create_dir(&root)?;
        crate::tests::init(&root)?;
        let file = root.join("dialog.ts");
        fs::write(&file, "export function closeDialog(dialog) {}\n")?;
        crate::project::git(&root, &["add", "dialog.ts"])?;
        let index = fs::read(root.join(".git/index"))?;
        fs::write(&file, BEFORE)?;
        fs::write(root.join("notes.md"), "Check keyboard navigation.\n")?;
        let store = crate::revision::Store::new(&temp.path().join("state"), &root)?;
        let point = checkout::begin(&store, Uuid::new_v4())?;
        fs::write(&file, AFTER)?;
        fs::write(
            root.join("styles/theme.css"),
            "button:focus { outline: auto }\n",
        )?;
        let mut proofs = checkout::Proofs::default();
        proofs.push(checkout::Proof {
            agent: "Aster".into(),
            item: "restore-focus".into(),
            path: "dialog.ts".into(),
            kind: "update".into(),
            moved_to: None,
            diff: similar::TextDiff::from_lines(BEFORE, AFTER)
                .unified_diff()
                .to_string(),
        });
        checkout::seal(&store, &point, proofs)?;
        let info = checkout::overview(&store, Some(&point))?;
        let mut stage = Stage::ready(width, height);
        stage.act(|w, cx| w.click("environment", cx));
        stage.show_overview(&info);
        stage.local_shot("39-local-changes", &["git-refresh", "close-git"]);
        for (link, row, file, scope) in [
            ("Staged", 0usize, "dialog.ts", Scope::Staged),
            ("Unstaged", 0, "dialog.ts", Scope::Unstaged),
            ("Untracked", 1, "notes.md", Scope::Unstaged),
            ("This turn", 2, "styles/theme.css", Scope::Turn),
        ] {
            stage.act(|w, cx| w.click((link, row), cx));
            let (token, query) = stage.checkout_query();
            assert!(matches!(query, Query::Diff(path, s) if path == file && s == scope));
            let diff = checkout::diff(&store, Some(&point), file, scope)?;
            stage.event(Event::Checkout(token, Ok(Response::Diff(diff))));
            assert!(!stage.has("preview-undo"));
            if scope == Scope::Turn {
                stage.local_shot("40-unattributed-edit", &["git-back"]);
            }
            stage.act(|w, cx| w.click("git-back", cx));
            stage.show_overview(&info);
        }
        // A background overview may still be in flight when the user clicks.
        stage.act(|w, cx| w.click("git-refresh", cx));
        let (old, Query::Overview) = stage.checkout_query() else {
            panic!("Expected a refresh")
        };
        stage.act(|w, cx| w.click(("This turn", 0usize), cx));
        let (token, query) = stage.checkout_query();
        assert!(matches!(query, Query::Diff(path, Scope::Turn) if path == "dialog.ts"));
        let diff = checkout::diff(&store, Some(&point), "dialog.ts", Scope::Turn)?;
        let receipt = diff.undo.clone().expect("Verified edit");
        stage.event(Event::Checkout(token, Ok(Response::Diff(diff))));
        stage.event(Event::Checkout(old, Err("Earlier refresh".into())));
        stage.act(|w, cx| w.click("preview-undo", cx));
        stage.local_shot("41-confirm-undo", &["keep-file", "confirm-undo"]);
        stage.act(|w, cx| w.press("escape", cx));
        assert!(!stage.has("confirm-undo"));
        stage.act(|w, cx| w.click("preview-undo", cx));
        stage.act(|w, cx| w.click("keep-file", cx));
        stage.act(|w, cx| w.click("preview-undo", cx));
        assert!(stage.commands().is_empty());
        assert_eq!(fs::read_to_string(&file)?, AFTER);
        stage.act(|w, cx| w.click("confirm-undo", cx));
        let (token, Query::Confirm(undo)) = stage.checkout_query() else {
            panic!("Expected the confirmed undo")
        };
        assert_eq!(undo, receipt);
        checkout::confirm(&store, &point, &undo)?;
        stage.event(Event::Checkout(token, Ok(Response::Restored)));
        stage.show_overview(&checkout::overview(&store, Some(&point))?);
        assert_eq!(fs::read_to_string(file)?, BEFORE);
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        assert_eq!(
            fs::read_to_string(root.join("styles/theme.css"))?,
            "button:focus { outline: auto }\n"
        );
        assert!(stage.with(|w, _| w.try_find(("This turn", 0usize)).is_none()));
        stage.act(|w, cx| w.press("escape", cx));
        assert!(stage.has("composer") && stage.commands().is_empty());
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn gallery_local_extensions_belong_to_one_message() -> anyhow::Result<()> {
    use crate::extensions::{Config, Server};
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    crate::tests::init(&root)?;
    fs::write(root.join("dialog.ts"), "export function closeDialog() {}")?;
    let skill = root.join("focus-audit");
    let server = root.join("accessibility");
    fs::create_dir(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: focus-audit\ndescription: Check keyboard focus.\n---\nCheck the tab order.\n",
    )?;
    // Discovery reads the file without launching it.
    fs::write(&server, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700))?;
    let config = Config {
        skills: vec![skill.join("SKILL.md"), root.join("missing/SKILL.md")],
        mcp: vec![Server {
            name: "accessibility".into(),
            command: server,
            tools: vec!["tab_order".into()],
        }],
        ..Default::default()
    };
    let open = |stage: &mut Stage| {
        stage.act(|w, cx| w.press("ctrl-p", cx));
        stage.act(|w, cx| w.input("extensions", cx));
        stage.act(|w, cx| w.press("enter", cx));
        stage.with(|w, _| {
            assert_eq!(w.find(("extension", 0usize)).label(), Some("$focus-audit"));
            let tool = w.find(("extension", 2usize));
            assert_eq!(tool.label(), Some("accessibility · tab_order"));
            assert!(
                tool.description()
                    .unwrap()
                    .starts_with("Sending allows one offline call · ")
            );
        });
    };
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.cx.update(|cx| {
            stage.desk.update(cx, |desk, cx| {
                let profile = desk.project.profile.as_mut().unwrap();
                profile.root = root.clone();
                profile.extensions = config.clone();
                cx.notify();
            })
        });
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Check the tab order in the dialog.");
        open(&mut stage);
        stage.act(|w, cx| w.press("down", cx));
        assert_eq!(
            stage.with(|w, _| w.find(("extension", 2usize)).selected()),
            Some(true)
        );
        stage.local_shot("42-extensions", &["close-extensions", "reload-extensions"]);
        stage.act(|w, cx| w.press("enter", cx));
        stage.local_shot("43-pending-extension", &["clear-extension", "resume-agent"]);
        stage.act(|w, cx| w.click("clear-extension", cx));
        assert!(!stage.has("clear-extension"));
        assert_eq!(stage.reply_text(), "Check the tab order in the dialog.");
        open(&mut stage);
        stage.act(|w, cx| w.click(("extension", 1usize), cx));
        assert!(stage.has("close-extensions"));
        stage.act(|w, cx| w.click(("extension", 0usize), cx));
        assert!(stage.has("clear-extension") && stage.commands().is_empty());
        stage.act(|w, cx| w.press("ctrl-p", cx));
        stage.act(|w, cx| w.press("escape", cx));
        assert!(stage.has("clear-extension"));
        stage.act(|w, cx| w.press("ctrl-p", cx));
        stage.act(|w, cx| w.input("#closedialog", cx));
        stage.cx.advance_clock(Duration::from_millis(150));
        stage.frame();
        stage.act(|w, cx| w.press("enter", cx));
        assert!(stage.has("clear-extension"));
        stage.act(|w, cx| w.press("enter", cx));
        let Action::WithExtension(pair) = stage.one_action() else {
            panic!("Expected a single message with the selected skill")
        };
        assert!(
            matches!(&pair.0, Action::Resume(s) if s.starts_with("Check the tab order in the dialog.") && s.contains("dialog.ts:1"))
        );
        assert_eq!(pair.1.title(), "$focus-audit");
        assert!(!stage.has("clear-extension"));
        stage.send(stage.chat, stage.finished());
        stage.act(|w, cx| {
            w.press("ctrl-l", cx);
            w.input("And Escape?", cx);
            w.press("enter", cx);
        });
        assert!(matches!(stage.one_action(), Action::Resume(s) if s == "And Escape?"));
    }
    Ok(())
}

pub(super) fn crew_panel(stage: &Stage, target: &ChildTarget) -> Panel {
    let child = |id: &str, parent: &str, task: &str| Participant {
        id: id.into(),
        parent: parent.into(),
        name: "Aster".into(),
        assignment: task.into(),
        status: "running".into(),
        started: crate::subscriptions::now() - 24,
        target: (id == "nested").then(|| target.clone()),
        ..Default::default()
    };
    let dialog = child("dialog", "", "Check the dialog");
    let menu = child("menu", "", "Check menu navigation");
    let nested = child("nested", "dialog", "Verify Escape in the dialog");
    let command = |child: &Participant, name: &str, output: &str| Line {
        actor: child.id.clone(),
        parent: child.parent.clone(),
        cwd: "/fixture/studio".into(),
        ..line(
            &child.id,
            &child.name,
            "command",
            name,
            output,
            "done · Exit 0 · 1.4s",
        )
    };
    Panel {
        timeline: vec![
            line(
                "question",
                "",
                "user",
                "You",
                "Check keyboard navigation in both controls.",
                "",
            ),
            command(&dialog, "pnpm test dialog", "PASS  Dialog opens"),
            command(&menu, "pnpm test menu", "PASS  Arrow keys wrap"),
            command(
                &nested,
                "pnpm test dialog -t Escape",
                "PASS  Escape restores focus",
            ),
        ]
        .into(),
        participants: vec![dialog, menu, nested],
        ..stage.panel.clone()
    }
}

#[::core::prelude::v1::test]
fn gallery_local_nested_agents_and_simultaneous_permissions() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        let chat = stage.chat;
        let target = ChildTarget {
            epoch: Uuid::new_v4(),
            thread: "escape-tests".into(),
            turn: "turn-1".into(),
            direct: true,
        };
        let mut panel = crew_panel(&stage, &target);
        stage.send(chat, panel.clone());
        let row = |index: usize| format!("thread-agent-{chat}-{index}");
        for (index, key) in ["dialog", "nested", "menu"].into_iter().enumerate() {
            stage.act(|w, cx| w.click(row(index), cx));
            stage.with(|w, _| {
                assert_eq!(
                    w.find(row(index)).label(),
                    Some(["Aster 1", "Aster 3", "Aster 2"][index])
                );
                assert_eq!(w.find(row(index)).selected(), Some(true));
                for id in ["dialog", "nested", "menu"] {
                    assert_eq!(w.try_find(format!("activity-{id}")).is_some(), key == id);
                }
            });
            assert_eq!(stage.has("message-child"), key == "nested");
            assert_eq!(stage.has("stop-child"), key == "nested");
        }
        stage.act(|w, cx| w.click(row(1), cx));
        stage.act(|w, cx| w.click("activity-nested", cx));
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Check the close button too.");
        stage.local_shot(
            "44-nested-agent",
            &["activity-nested", "message-child", "stop-child"],
        );
        stage.act(|w, cx| w.click("message-child", cx));
        assert!(matches!(stage.one_action(), Action::Child(to, Some(text))
            if to == target && text == "Check the close button too."));
        assert!(stage.has("activity-nested"));
        stage.act(|w, cx| {
            w.press("ctrl-l", cx);
            w.input("Summarize", cx);
            w.press("enter", cx);
        });
        assert!(matches!(stage.one_action(), Action::Steer(text) if text == "Summarize"));
        assert!(!stage.has("message-child"));

        stage.act(|w, cx| w.press("ctrl-g", cx));
        assert!(stage.has("close-goal"));
        panel.tickets = vec![
            ("nested".into(), "escape".into()),
            ("menu".into(), "arrow".into()),
        ];
        panel.approval = Some((
            "escape".into(),
            "Aster · Run pnpm test dialog -t Escape?".into(),
        ));
        stage.send(chat, panel.clone());
        assert!(!stage.has("close-goal"));
        stage.with(|w, _| {
            for index in [1, 2] {
                assert!(
                    w.find(row(index))
                        .description()
                        .unwrap()
                        .contains("Waiting")
                );
            }
        });
        stage.local_shot(
            "45-child-permissions",
            &["approval", "deny", "approve", "composer"],
        );
        stage.act(|w, cx| w.click("deny", cx));
        assert!(matches!(stage.one_action(), Action::Decide(ticket, false) if ticket == "escape"));
        panel.tickets.remove(0);
        panel.approval = Some(("arrow".into(), "Aster · Run pnpm test menu?".into()));
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.click("approve", cx));
        assert!(matches!(stage.one_action(), Action::Decide(ticket, true) if ticket == "arrow"));

        panel.tickets.clear();
        panel.approval = None;
        let nested = &mut panel.participants[2];
        nested.target = None;
        nested.status = "failed".into();
        nested.ended = Some(crate::subscriptions::now());
        stage.send(chat, panel);
        stage.act(|w, cx| w.click(row(1), cx));
        stage.with(|w, _| {
            assert!(w.find(row(1)).description().unwrap().contains("Failed"));
            assert_eq!(w.find("activity-nested").expanded(), Some(true));
        });
        assert!(!stage.has("stop-child") && !stage.has("message-child") && !stage.has("approval"));
        stage.act(|w, cx| w.click("crumb-thread", cx));
        assert!(stage.commands().is_empty());
    }
}

#[::core::prelude::v1::test]
fn gallery_local_uncertain_delivery_blocks_empty_resume_and_goal_runs() {
    const STATUS: &str = "The client disconnected before confirming delivery.";
    const UNSENT: &str = "Read the existing changes before editing.";
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let chat = stage.chat;
        let goal = Goal::new(
            "studio".into(),
            "focus".into(),
            "Verify keyboard navigation",
            1,
            25_000,
            true,
        )
        .unwrap();
        let mut panel = Panel {
            phase: Phase::Failed,
            uncertain: true,
            status: STATUS.into(),
            goal: Some(Box::new(goal)),
            ..stage.finished()
        };
        stage.send(chat, panel.clone());
        stage.local_shot(
            "46-uncertain-delivery",
            &["agent-status", "resume-agent", "recover-chat", "composer"],
        );
        stage.with(|w, _| {
            assert_eq!(w.find("agent-status").label(), Some(STATUS));
            assert_eq!(w.find("resume-agent").disabled(), Some(true));
            let bounds = w.find("composer").bounds();
            for control in ["recover-chat", "resume-agent", "model-picker"] {
                let b = w.find(control).bounds();
                assert!(
                    b.right() <= bounds.right() && b.left() >= bounds.left(),
                    "{control} at {b:?} exceeds {bounds:?}"
                );
            }
        });
        stage.act(|w, cx| {
            w.press("ctrl-l", cx);
            w.press("enter", cx);
        });
        stage.act(|w, cx| w.click("open-goal", cx));
        assert_eq!(stage.with(|w, _| w.find("run-goal").disabled()), Some(true));
        stage.act(|w, cx| w.press("escape", cx));
        assert!(stage.commands().is_empty());

        panel.uncertain = false;
        panel.status = "The signed-in account changed or cannot be verified. Switch back or start a new session.".into();
        panel.goal = None;
        stage.send(chat, panel);
        stage.event(Event::Unsent(chat, Uuid::new_v4(), UNSENT.into()));
        stage.local_shot(
            "47-unverified-session",
            &["agent-status", "recover-chat", "composer"],
        );
        assert_eq!(stage.reply_text(), UNSENT);
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("recover-chat", cx));
        assert!(
            matches!(stage.one_action(), Action::Continue(Provider::Codex, text) if text == UNSENT)
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_local_auto_compaction_and_one_click_manual_compact() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let mut panel = stage.finished();
        panel.can_compact = true;
        let total = &mut panel.metrics.as_mut().unwrap().total;
        total.context_used = Some(114_265);
        total.compactions = Some(2);
        stage.send(stage.chat, panel);
        stage.act(|w, cx| w.click("conversation-usage", cx));
        stage.local_shot("48-context-pressure", &["conversation-meter", "plan-usage"]);
        stage.act(|w, cx| w.press("escape", cx));
        // A pressure reading never sends a second request from the UI.
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| menu_pick("thread-menu", 5, w, cx));
        assert!(!stage.has("confirmation"));
        assert!(matches!(stage.one_action(), Action::Compact));
        let mut compacting = stage.finished();
        compacting.phase = Phase::Running;
        compacting.can_resume = false;
        compacting.status = "Compacting Codex context".into();
        stage.send(stage.chat, compacting);
        stage.local_shot("49-compacting", &["composer", "stop-agent"]);
        assert!(stage.commands().is_empty());
    }
}

#[::core::prelude::v1::test]
fn gallery_local_symbol_excerpt_is_inserted_as_an_editable_quote() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    crate::tests::init(&root)?;
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/AGENTS.md"), "Use keyboard tests.")?;
    fs::write(
        root.join("src/dialog.ts"),
        "// Close the dialog\nexport function closeDialog(dialog) {\n  dialog.close();\n}\n",
    )?;
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.cx.update(|cx| {
            stage.desk.update(cx, |desk, cx| {
                desk.project.profile.as_mut().unwrap().root = root.clone();
                cx.notify();
            })
        });
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Inspect this function");
        stage.act(|w, cx| w.press("ctrl-p", cx));
        stage.act(|w, cx| w.input("#closedialog", cx));
        stage.cx.advance_clock(Duration::from_millis(150));
        stage.frame();
        stage.with(|w, _| {
            let hit = w.find("palette-0");
            assert_eq!(hit.label(), Some("closeDialog"));
            assert_eq!(hit.description(), Some("src/dialog.ts:2"));
        });
        stage.local_shot("50-symbol-search", &["palette", "palette-0"]);
        stage.act(|w, cx| w.press("shift-enter", cx));
        assert!(!stage.has("palette"));
        let reply = stage.reply_text();
        assert!(reply.starts_with("Inspect this function `src/dialog.ts:2`"));
        assert!(reply.contains("\n> 2  export function closeDialog(dialog) {"));
        assert!(!reply.contains("Use keyboard tests."));
        stage.local_shot("51-symbol-excerpt", &["composer", "resume-agent"]);
        assert!(stage.commands().is_empty());
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn gallery_local_session_ownership_confirmation_preserves_text_until_approved() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let chat = stage.chat;
        let nonce = Uuid::new_v4();
        stage.send(
            chat,
            Panel {
                unknown_owner: Some(nonce),
                ..stage.finished()
            },
        );
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Inspect this project only.");
        stage.act(|w, cx| w.press("enter", cx));
        stage.local_shot(
            "52-confirm-session",
            &[
                "confirmation",
                "confirm-owner-action",
                "cancel-owner-action",
            ],
        );
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.press("escape", cx));
        assert_eq!(stage.reply_text(), "Inspect this project only.");
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("resume-agent", cx));
        stage.with(|w, _| assert_eq!(w.find("cancel-owner-action").focused(), Some(true)));
        stage.act(|w, cx| w.press("enter", cx));
        assert!(!stage.has("confirmation") && stage.commands().is_empty());
        assert_eq!(stage.reply_text(), "Inspect this project only.");
        stage.act(|w, cx| w.press("enter", cx));
        stage.act(|w, cx| w.press("shift-tab", cx));
        stage.with(|w, _| assert_eq!(w.find("confirm-owner-action").focused(), Some(true)));
        stage.act(|w, cx| w.press("tab", cx));
        stage.with(|w, _| assert_eq!(w.find("cancel-owner-action").focused(), Some(true)));
        stage.act(|w, cx| w.press("tab", cx));
        stage.act(|w, cx| w.press("enter", cx));
        assert!(
            matches!(stage.one_action(),Action::ConfirmSession(id, action) if id==nonce && *action==Action::Resume("Inspect this project only.".into()))
        );
        assert!(stage.reply_text().is_empty());
    }
}

#[::core::prelude::v1::test]
fn streaming_batches_keep_approval_transitions_and_the_last_text() {
    let (tx, rx) = async_channel::unbounded();
    let panel = |n: usize, asking: bool| {
        Event::flow(
            1,
            Panel {
                text: format!("frame {n}"),
                phase: Phase::Running,
                approval: asking.then(|| ("request".into(), "Read file?".into())),
                ..Panel::default()
            },
        )
    };
    for n in 1..16 {
        tx.try_send(panel(n, n > 4 && n <= 10)).unwrap();
    }
    tx.try_send(Event::SaveFailed("Fixture".into())).unwrap();
    tx.try_send(panel(16, false)).unwrap();
    tx.try_send(Event::flow(
        1,
        Panel {
            phase: Phase::Ready,
            ..Default::default()
        },
    ))
    .unwrap();
    let frames = event_batch(panel(0, false), &rx);
    assert_eq!(frames.len(), 6);
    for (idx, expected) in [(0, 4), (1, 10), (2, 15), (4, 16)] {
        let Event::Flow(1, p) = &frames[idx] else {
            panic!("Expected a retained panel")
        };
        assert_eq!(p.text, format!("frame {expected}"));
        assert_eq!(p.approval.is_some(), idx == 1);
    }
    assert!(matches!(&frames[3], Event::SaveFailed(_)));
    assert!(matches!(&frames[5],Event::Flow(1,p) if p.phase==Phase::Ready));
}

#[::core::prelude::v1::test]
fn gallery_long_team_goal_keeps_the_complete_composer_and_editor_input() {
    let mut plan = String::from(
        "/goal /team /views Audit keyboard navigation and visual consistency across the component library.\n\n",
    );
    for component in [
        "Accordion",
        "Button",
        "Checkbox",
        "Combobox",
        "Dialog",
        "Menu",
        "Popover",
        "Slider",
        "Tabs",
        "Tooltip",
        "Tree view",
    ] {
        plan.push_str(&format!(
            "{component}
  Review the default, focused, disabled and loading states at 375, 768 and 1440 pixels.
  Verify the tab order, focus indicator, accessible names and keyboard interactions.
  Compare the component’s spacing and typography with its neighbors and the design tokens.
  Check that longer translated labels wrap cleanly at 200% zoom.
  Exercise dark and light themes with high contrast and reduced motion enabled.
  Ask Astra Medium to reproduce every regression and add a focused test before making fixes.
  Ask Opus to inspect the screenshots independently and identify remaining usability concerns.
  Apply the agreed changes, repeat the checks and capture the resulting states for review.
  Record affected files, checks run, unresolved questions and visual evidence in the report.

"
        ));
    }
    plan.push_str("Finish by running the full suite and summarizing your findings.\n");
    assert!(plan.len() > 8_000);
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.act(|w, cx| w.press("ctrl-n", cx));
        let chat = stage.cx.update(|cx| stage.desk.read(cx).index);
        stage.paste(&plan);
        stage.local_shot(
            "69-long-team-goal",
            &["composer", "opus-access", "send-chat"],
        );
        stage.act(|w, cx| w.press("enter", cx));
        assert!(matches!(stage.one_command(),
            Request::Flow(i, Action::Chat(Provider::Codex, text))
            | Request::ModelFlow(i, _, Action::Chat(Provider::Codex, text))
                if i == chat && text == plan
        ));
    }

    let mut stage = Stage::ready(1440., 900.);
    stage.act(|w, cx| w.press("ctrl-g", cx));
    stage.paste(&plan);
    stage.act(|w, cx| w.press("escape", cx));
    stage.act(|w, cx| w.click("open-goal", cx));
    stage.local_shot("70-long-goal-editor", &["opus-access", "save-goal"]);
    stage.act(|w, cx| w.click("save-goal", cx));
    assert!(matches!(stage.one_action(),
        Action::Goal(None, Edit::Create { outline, max_turns: 0, token_budget: 0, native: true })
            if outline == plan
    ));
    stage.event(Event::GoalCommitted(stage.chat, Some(plan)));
    stage.cx.update(|cx| {
        let desk = stage.desk.read(cx);
        assert!(!desk.goal_drafts.contains_key(&stage.chat));
        assert!(
            desk.goal_attachment_field()
                .unwrap()
                .read(cx)
                .value()
                .is_empty()
        );
    });
}

#[::core::prelude::v1::test]
fn gallery_goal_drafts_survive_reopen_and_history_is_read_only() {
    use crate::engine::goals::Archive;
    const PLAN: &str = "Preserve keyboard focus\nTest the empty list";
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let chat = stage.chat;
        stage.act(|w, cx| w.press("ctrl-g", cx));
        stage.paste(PLAN);
        stage.local_shot(
            "62-continuous-editor",
            &["goal-turns", "goal-budget", "save-goal"],
        );
        let raw = stage
            .sent()
            .into_iter()
            .filter_map(|r| match r {
                Request::GoalDraft(i, text) if i == chat => Some(text),
                _ => None,
            })
            .next_back()
            .expect("Persist the unsent goal");
        assert!(raw.contains("Preserve keyboard focus"));
        stage.act(|w, cx| w.press("escape", cx));
        stage.event(Event::GoalDrafts([(chat, raw)].into()));
        assert!(stage.has("open-goal"));
        stage.act(|w, cx| w.click("open-goal", cx));
        stage.act(|w, cx| w.click("save-goal", cx));
        assert!(
            matches!(stage.one_action(),Action::Goal(None,Edit::Create{outline,max_turns:0,token_budget:0,native:true}) if outline==PLAN)
        );
        let goal = Goal::new("studio".into(), "task".into(), PLAN, 0, 0, true).unwrap();
        let mut panel = stage.finished();
        panel.goal = Some(Box::new(goal));
        stage.send(chat, panel);
        stage.event(Event::GoalCommitted(chat, Some(PLAN.into())));
        stage.act(|w, cx| w.press("escape", cx));
        stage.act(|w, cx| w.click("open-goal", cx));
        let token = stage
            .sent()
            .into_iter()
            .find_map(|r| match r {
                Request::GoalHistory(i, id, i64::MAX) if i == chat => Some(id),
                _ => None,
            })
            .unwrap();
        let mut older = Goal::new(
            "studio".into(),
            "task".into(),
            "Keep the overlay inside the viewport\nCheck the phone layout\nCheck wide screens",
            1,
            10000,
            false,
        )
        .unwrap();
        older.state = GoalState::Complete;
        older.milestones[0].checked = true;
        older.milestones[1].reported = true;
        older.turns = 2;
        older.tokens = Some(4800);
        older.checkpoint = "Marked complete by you".into();
        older
            .evidence
            .push("You · No overflow at 375 or 1280 pixels.".into());
        stage.event(Event::GoalHistory(Uuid::new_v4(), Ok(Archive::default())));
        assert!(!stage.has("earlier-goals"));
        stage.event(Event::GoalHistory(
            token,
            Ok(Archive {
                items: vec![older],
                older: Some(23),
            }),
        ));
        stage.act(|w, cx| w.click("earlier-goals", cx));
        stage.act(|w, cx| w.click(("earlier-goal", 0usize), cx));
        assert!(!stage.has("run-goal") && !stage.has("finish-goal"));
        stage.local_shot("53-earlier-goals", &["back-to-goal", "older-goals"]);
        stage.act(|w, cx| w.click("older-goals", cx));
        assert!(
            stage
                .sent()
                .into_iter()
                .any(|r| matches!(r,Request::GoalHistory(i,_,23) if i==chat))
        );
        stage.act(|w, cx| w.press("escape", cx));
        assert!(stage.has("run-goal"));
        assert!(stage.commands().is_empty());
    }
}

#[::core::prelude::v1::test]
fn gallery_local_coding_indicator_matches_the_trusted_permission_policy() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.with(|w, _| {
            assert_eq!(
                w.find("environment").label(),
                Some("Local checkout. Full permissions. Commands and edits run without asking.")
            );
        });
        stage.act(|w, cx| w.hover("environment", cx));
        stage.cx.advance_clock(Duration::from_millis(900));
        stage.local_shot("55-local-permissions", &["environment", "composer"]);
        assert!(stage.commands().is_empty());
        stage.cx.update(|cx| {
            stage.desk.update(cx, |desk, cx| {
                desk.project
                    .profile
                    .as_mut()
                    .unwrap()
                    .agents
                    .ask_for_permissions = true;
                cx.notify();
            })
        });
        stage.frame();
        stage.with(|w, _| {
            assert_eq!(
                w.find("environment").label(),
                Some("Local checkout. Tool approvals enabled.")
            );
        });
        assert!(stage.commands().is_empty());
    }
}

fn paste_image(stage: &mut Stage) {
    // A real design sheet makes both the small thumbnail and the enlarged
    // image distinguishable from a placeholder in the gallery.
    let image = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        include_bytes!("../../../assets/mark-variants/preview.png").to_vec(),
    );
    stage.act(|w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        w.press("ctrl-v", cx);
    });
}

#[::core::prelude::v1::test]
fn gallery_attachments_preserve_the_draft_until_submit() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("@opus Review the menu.");
        paste_image(&mut stage);
        let text = stage.reply_text();
        assert!(
            text.starts_with("@opus Review the menu. /tmp/mark-uploads/"),
            "{text}"
        );
        assert!(text.ends_with("/clipboard.png "));
        assert_eq!(crate::uploads::count(&text), 1);
        assert_eq!(
            uploads::display(&text),
            "@opus Review the menu. [clipboard.png] "
        );
        stage.cx.update(|cx| {
            let tokens = stage.desk.read(cx).agents.reply.read(cx).tokens();
            assert_eq!(tokens.len(), 1);
            assert_eq!(tokens[0].token().label().as_ref(), "clipboard.png");
        });
        assert!(stage.commands().is_empty());
        stage.local_shot(
            "64-attachments",
            &[
                "attachment-status",
                "picture-thumb",
                "opus-access",
                "composer",
                "resume-agent",
            ],
        );
        stage.act(|w, cx| w.press("ctrl-z", cx));
        assert_eq!(stage.reply_text(), "@opus Review the menu.");
        assert!(!stage.has("picture-thumb"));
        stage.act(|w, cx| w.press("ctrl-g", cx));
        stage.paste("Compare the supplied design");
        paste_image(&mut stage);
        stage.local_shot(
            "65-goal-attachments",
            &[
                "attach-goal",
                "save-goal",
                "attachment-status",
                "picture-thumb",
            ],
        );
        stage.act(|w, cx| w.click("save-goal", cx));
        assert!(
            matches!(stage.one_action(),Action::Goal(None,Edit::Create{outline,..}) if outline.starts_with("Compare the supplied design /tmp/mark-uploads/"))
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_attachments_open_pictures_before_and_after_sending() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Compare the mark variants.");
        paste_image(&mut stage);
        let draft = stage.reply_text();
        stage.act(|w, cx| w.click("picture-thumb", cx));
        stage.local_shot(
            "66-picture-viewer",
            &[
                "picture-viewer",
                "picture-in",
                "picture-fit",
                "picture-close",
            ],
        );
        let position = |stage: &mut Stage| {
            stage.cx.update(|cx| {
                stage
                    .desk
                    .read(cx)
                    .picture
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .position()
            })
        };
        assert_eq!(position(&mut stage), (None, Point::default()));
        stage.act(|w, cx| w.click("picture-in", cx));
        let closer = position(&mut stage).0.unwrap();
        stage.act(|w, cx| {
            w.scroll(
                "picture-canvas",
                ScrollDelta::Pixels(point(px(0.), px(115.))),
                cx,
            )
        });
        assert!(position(&mut stage).0.unwrap() > closer);
        stage.act(|w, cx| {
            let from = w.find("picture-canvas").bounds().center();
            w.drag(from, from + point(px(48.), px(38.)), cx);
        });
        assert!(position(&mut stage).1.x > px(0.));
        stage.act(|w, cx| w.press("1", cx));
        assert_eq!(position(&mut stage), (Some(1.), Point::default()));
        stage.act(|w, cx| w.click("picture-fit", cx));
        assert_eq!(position(&mut stage), (None, Point::default()));
        stage.act(|w, cx| w.press("escape", cx));
        assert!(!stage.has("picture-viewer"));
        assert_eq!(stage.reply_text(), draft);
        stage.act(|w, cx| w.click("resume-agent", cx));
        assert!(matches!(stage.one_action(), Action::Resume(body) if body == draft));
        assert!(stage.reply_text().is_empty() && !stage.has("picture-thumb"));
        let mut panel = stage.finished();
        panel
            .timeline
            .push(line("picture", "", "user", "You", &draft, "").into());
        stage.send(stage.chat, panel);
        stage.local_shot("67-picture-sent", &["picture-thumb", "composer"]);
        stage.act(|w, cx| w.click("picture-thumb", cx));
        assert!(stage.has("picture-viewer"));
        stage.act(|w, cx| w.click("picture-close", cx));
        assert!(!stage.has("picture-viewer"));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.press("ctrl-n", cx));
        stage.paste("Choose a mark.");
        paste_image(&mut stage);
        stage.local_shot(
            "68-picture-new",
            &["picture-thumb", "composer", "send-chat"],
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_attachments_drop_multiple_files_and_abandon_switched_conversations() {
    let mut stage = Stage::ready(840., 580.);
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("notes 1.md");
    let b = tmp.path().join("notes 2.md");
    fs::write(&a, "First file").unwrap();
    fs::write(&b, "Second file").unwrap();
    let paths = ExternalPaths([a, b].into_iter().collect());
    let desk = stage.desk.clone();
    stage.act(|window, cx| desk.update(cx, |desk, cx| desk.drop_files(&paths, window, cx)));
    let text = stage.reply_text();
    assert!(
        text.contains("notes_1.md") && text.contains("notes_2.md"),
        "{text}"
    );
    assert_eq!(crate::uploads::count(&text), 2);
    assert!(!stage.has("picture-thumb"));
    let other = stage.other;
    let chat = stage.chat;
    stage.act(|window, cx| desk.update(cx, |desk, cx| desk.select(other, window, cx)));
    stage.act(|window, cx| desk.update(cx, |desk, cx| desk.select(chat, window, cx)));
    assert_eq!(stage.reply_text(), text);
    stage
        .cx
        .update(|cx| assert_eq!(stage.desk.read(cx).agents.reply.read(cx).tokens().len(), 2));
    stage.act(|window, cx| {
        let reply = desk.read(cx).agents.reply.clone();
        reply.update(cx, |field, cx| {
            let at = field.tokens()[0].range().end;
            field.set_selected_range(at..at, cx);
            field.focus(window, cx);
        });
    });
    stage.act(|window, cx| window.press("backspace", cx));
    assert_eq!(
        stage.reply_text().trim(),
        text.split_whitespace().next_back().unwrap()
    );
    stage.act(|window, cx| window.press("ctrl-z", cx));
    assert_eq!(stage.reply_text(), text);
    stage
        .cx
        .update(|cx| assert_eq!(stage.desk.read(cx).agents.reply.read(cx).tokens().len(), 2));
    stage.act(|window, cx| {
        desk.update(cx, |desk, cx| {
            desk.drop_files(&paths, window, cx);
            desk.select(other, window, cx);
        })
    });
    assert!(!crate::uploads::referenced(&stage.reply_text()));
    assert!(stage.commands().is_empty());
}

#[::core::prelude::v1::test]
fn gallery_attachments_open_the_selected_picture_in_a_group_and_a_queued_reply() {
    let mut stage = Stage::ready(840., 580.);
    let tmp = tempfile::tempdir().unwrap();
    let paths = ["first.png", "second.png"].map(|name| {
        let path = tmp.path().join(name);
        brand::raster(96).save(&path).unwrap();
        path
    });
    let paths = ExternalPaths(paths.into_iter().collect());
    let desk = stage.desk.clone();
    stage.act(|w, cx| desk.update(cx, |desk, cx| desk.drop_files(&paths, w, cx)));
    let draft = stage.reply_text();
    stage.act(|w, cx| {
        assert_eq!(w.find_all("picture-thumb").len(), 2);
        w.within(("picture", 1usize)).click("picture-thumb", cx);
    });
    stage.cx.update(|cx| {
        assert_eq!(
            desk.read(cx).picture.as_ref().unwrap().read(cx).filename(),
            "second.png"
        );
    });
    stage.act(|w, cx| w.press("escape", cx));
    assert_eq!(stage.reply_text(), draft);
    stage.act(|w, cx| w.press("ctrl-z", cx));
    assert!(
        stage.reply_text().is_empty(),
        "Expected undo after closing the viewer"
    );
    let mut panel = stage.finished();
    panel.pending = Some(draft.clone());
    stage.send(stage.chat, panel);
    stage.act(|w, cx| w.click("queued-message", cx));
    stage.act(|w, cx| {
        assert_eq!(w.find_all("picture-thumb").len(), 2);
        w.within(("picture", 0usize)).click("picture-thumb", cx);
    });
    assert!(stage.has("picture-viewer"));
    stage.act(|w, cx| w.press("escape", cx));
    let mut panel = stage.finished();
    panel
        .timeline
        .push(line("agent-pictures", "", "assistant", "Codex", &draft, "").into());
    stage.send(stage.chat, panel);
    stage.with(|w, _| assert_eq!(w.find_all("picture-thumb").len(), 2));
}

fn design_pair(slug: &str, reviewed: bool, kept: Option<bool>) -> crate::design::Summary {
    crate::design::Summary {
        id: format!("pair-{slug}"),
        slug: slug.into(),
        ids: [format!("astra-{slug}"), format!("opus-{slug}")],
        files: vec![format!("src/{slug}.tsx"), format!("src/{slug}.css")],
        reviewed,
        kept,
    }
}

#[::core::prelude::v1::test]
fn gallery_designs_require_comparison_an_idle_project_and_explicit_confirmation() {
    for (width, height) in SIZES {
        let mut stage = Stage::ready(width, height);
        let chat = stage.chat;
        let mut panel = stage.finished();
        panel.designs = vec![
            design_pair("menu", false, None),
            design_pair("dialog", true, None),
            design_pair("button", true, Some(false)),
            design_pair("slider", true, Some(true)),
        ];
        stage.send(chat, panel.clone());
        stage.local_shot("71-designs-link", &["open-designs", "composer"]);
        stage.act(|w, cx| w.click("open-designs", cx));
        stage.local_shot("72-designs", &["close-designs"]);
        stage.with(|w, _| {
            assert!(w.try_find(("keep-opus", 0usize)).is_none());
            assert!(w.try_find(("keep-astra", 2usize)).is_none());
        });
        stage.act(|w, cx| w.click(("compare-design", 0usize), cx));
        assert!(
            matches!(stage.one_command(), Request::ReviewDesign(i,id) if i == chat && id == "pair-menu")
        );
        stage.event(Event::Progress("Preparing designs".into()));
        stage.event(Event::Live(panel.designs[0].ids.clone()));
        stage.with(|w, _| {
            assert!(w.try_find(("keep-opus", 0usize)).is_none());
            assert_eq!(w.find(("keep-astra", 1usize)).disabled(), Some(true));
        });
        panel.designs[0].reviewed = true;
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.click(("keep-opus", 0usize), cx));
        assert!(stage.commands().is_empty());
        stage.local_shot("73-apply-design", &["cancel-opus", "apply-opus"]);
        stage.act(|w, cx| w.press("escape", cx));
        assert!(!stage.has("apply-opus"));
        assert!(stage.commands().is_empty());

        // A task starting elsewhere invalidates an outstanding confirmation.
        stage.act(|w, cx| w.click(("keep-opus", 0usize), cx));
        stage.send(stage.other, stage.panel.clone());
        assert!(!stage.has("apply-opus"));
        stage.with(|w, _| assert_eq!(w.find(("keep-opus", 0usize)).disabled(), Some(true)));
        stage.send(stage.other, stage.finished());
        stage.act(|w, cx| w.click(("keep-opus", 0usize), cx));
        stage.act(|w, cx| w.click("apply-opus", cx));
        assert!(
            matches!(stage.one_command(), Request::KeepDesign(i,id,true) if i == chat && id == "pair-menu")
        );
        panel.designs[0].kept = Some(true);
        stage.send(chat, panel.clone());
        stage.event(Event::Stopped);
        stage.act(|w, cx| w.click(("keep-astra", 1usize), cx));
        assert!(
            matches!(stage.one_command(), Request::KeepDesign(i,id,false) if i == chat && id == "pair-dialog")
        );
        panel.designs[1].kept = Some(false);
        stage.send(chat, panel);
        stage.local_shot("74-design-history", &["close-designs"]);
        stage.act(|w, cx| w.click("close-designs", cx));
        assert!(stage.has("composer") && stage.has("open-designs"));
        assert!(stage.commands().is_empty());
    }
}
