//! One native goal in a fictional conversation. All events stop at Stage's
//! in-memory worker boundary.
use super::local::SIZES;
use super::*;
use crate::{
    engine::goals::{Edit, Goal, State as GoalState},
    flow::{ChildTarget, Participant},
    harness::Usage,
};

const OUTLINE: &str = "/goal /team /views Restore focus when the dialog closes
Test Escape and the close button
Review the focus ring on desktop and mobile";

fn team_panel(stage: &Stage) -> Panel {
    let mut goal = Goal::new("studio".into(), "focus".into(), OUTLINE, 0, 0, true).unwrap();
    assert!(goal.team.views());
    goal.state = GoalState::Running;
    goal.provider = Some(Provider::Codex);
    goal.session = Some("fixture-thread".into());
    goal.checkpoint = "Checking keyboard navigation after the design review.".into();
    goal.turns = 1;
    goal.seconds = Some(74);
    goal.tokens = Some(41_408);
    goal.extra_tokens = 6_430;

    let now = crate::subscriptions::now();
    let tester = Participant {
        id: "mark-tester".into(),
        name: "Astra · Medium".into(),
        assignment: goal.milestones[0].title.clone(),
        status: "running".into(),
        started: now - 24,
        target: Some(ChildTarget {
            epoch: uuid::Uuid::new_v4(),
            thread: "mark-tester".into(),
            turn: "turn-1".into(),
            direct: true,
        }),
        ..Default::default()
    };
    let reviewer = Participant {
        id: "mark-reviewer".into(),
        name: "Opus 5.6 · High".into(),
        assignment: goal.milestones[1].title.clone(),
        status: "completed".into(),
        started: now - 26,
        ended: Some(now - 8),
        ..Default::default()
    };
    let assignment = |child: &Participant, detail: &str| Line {
        actor: child.id.clone(),
        ..line(
            &child.id,
            &child.name,
            "subagent",
            &child.assignment,
            detail,
            &child.status,
        )
    };
    let mut panel = Panel {
        chat_title: Some(goal.outcome.clone()),
        goal: Some(Box::new(goal)),
        goal_running: true,
        can_queue: false,
        can_steer: false,
        timeline: vec![
            line("request", "", "user", "You", OUTLINE, ""),
            line(
                "lead",
                "",
                "assistant",
                "Codex",
                "I restored focus to the trigger. Astra is testing both ways to close the dialog, \
                 and Opus is checking the focus ring.",
                "done",
            ),
            assignment(&tester, "Testing in this checkout"),
            assignment(&reviewer, "18.4s · 2120 tokens"),
            Line {
                actor: reviewer.id.clone(),
                ..line(
                    "review",
                    &reviewer.name,
                    "assistant",
                    "Claude",
                    "The focus ring is clear on desktop. On mobile the footer clips its bottom \
                     edge. Leave four pixels around the trigger.",
                    "done",
                )
            },
            Line {
                actor: tester.id.clone(),
                cwd: "/fixture/studio".into(),
                ..line(
                    "focus-test",
                    &tester.name,
                    "command",
                    "pnpm test dialog",
                    "PASS  Escape restores focus\nPASS  Close button restores focus",
                    "done · Exit 0 · 1.4s",
                )
            },
        ]
        .into(),
        participants: vec![tester, reviewer],
        ..stage.panel.clone()
    };
    panel.metrics.as_mut().unwrap().delegated = Some(Box::new(Usage {
        total: Some(8_630),
        cached_input: Some(2_200),
        ..Default::default()
    }));
    panel
}

#[::core::prelude::v1::test]
fn gallery_team_conversation_and_usage() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        stage.catalogs();
        let chat = stage.chat;
        // The lead's original meter stays intact when the team reports usage.
        let meter_height = |stage: &mut Stage| {
            stage.with(|w, _| w.find("conversation-meter").bounds().size.height)
        };
        stage.act(|w, cx| w.click("conversation-usage", cx));
        let lead_height = meter_height(&mut stage);
        stage.act(|w, cx| w.press("escape", cx));
        stage.send(chat, Panel::default());
        let panel = team_panel(&stage);
        let target = panel.participants[0].target.clone().unwrap();
        stage.send(chat, panel);
        stage.local_shot(
            "56-team-conversation",
            &[
                "inspect-agent-0",
                "inspect-agent-1",
                "agent-status",
                "open-goal",
                "stop-agent",
            ],
        );
        stage.with(|w, _| {
            let tester = w.find("inspect-agent-0");
            let reviewer = w.find("inspect-agent-1");
            assert_eq!(tester.label(), Some("Open Astra · Medium"));
            assert_eq!(tester.description(), Some("Running"));
            assert_eq!(reviewer.label(), Some("Open Opus 5.6 · High"));
            assert_eq!(reviewer.description(), Some("Done"));
        });

        stage.act(|w, cx| w.click("conversation-usage", cx));
        stage.local_shot("57-team-usage", &["conversation-meter", "plan-usage"]);
        assert!(meter_height(&mut stage) > lead_height);
        stage.act(|w, cx| w.press("escape", cx));
        assert!(!stage.has("conversation-meter"));

        stage.act(|w, cx| w.click("inspect-agent-1", cx));
        assert!(!stage.has("message-child") && !stage.has("stop-child"));
        assert!(!stage.has("activity-focus-test"));
        stage.act(|w, cx| w.click("activity-mark-reviewer", cx));
        stage.local_shot(
            "58-team-review",
            &["activity-mark-reviewer", "crumb-thread", "stop-agent"],
        );
        stage.act(|w, cx| w.click("crumb-thread", cx));
        assert!(stage.has("inspect-agent-0") && stage.has("inspect-agent-1"));

        stage.act(|w, cx| w.click(format!("thread-agent-{chat}-0"), cx));
        assert!(!stage.has("activity-mark-reviewer"));
        stage.act(|w, cx| w.click("activity-focus-test", cx));
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste("Check the narrow layout too.");
        assert!(!stage.has("steer") && !stage.has("queue"));
        stage.local_shot(
            "59-team-tests",
            &[
                "activity-focus-test",
                "message-child",
                "stop-child",
                "stop-agent",
            ],
        );
        stage.with(|w, _| {
            assert_eq!(w.find("activity-focus-test").expanded(), Some(true));
            assert_eq!(w.find("stop-agent").label(), Some("Stop entire turn"));
        });
        stage.act(|w, cx| w.click("message-child", cx));
        assert_eq!(
            stage.one_action(),
            Action::Child(target, Some("Check the narrow layout too.".into()))
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_team_goal_pause_and_resume() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        let mut claude = catalog(&[("claude-opus-5-6", "", "Design review", &["high"], true)]);
        claude.account = Some("fixture-reviewer".into());
        stage.model_event(Provider::Claude, Ok(claude));
        stage.send(stage.chat, Panel::default());
        let mut panel = team_panel(&stage);
        let id = panel.goal.as_ref().unwrap().id.clone();
        stage.send(stage.chat, panel.clone());
        stage.act(|w, cx| w.click("open-goal", cx));
        stage.local_shot(
            "60-team-goal",
            &["pause-goal", "cancel-goal", "opus-access"],
        );
        assert!(!stage.has("run-goal"));
        stage.act(|w, cx| w.click("pause-goal", cx));
        assert_eq!(
            stage.one_action(),
            Action::Goal(Some(id.clone()), Edit::Pause)
        );

        panel.goal_running = false;
        panel.phase = Phase::Paused;
        panel.can_resume = true;
        panel.meter_at = None;
        let goal = panel.goal.as_mut().unwrap();
        goal.state = GoalState::Paused;
        goal.checkpoint = "Paused. Review the mobile focus ring before continuing.".into();
        let tester = &mut panel.participants[0];
        tester.status = "interrupted".into();
        tester.ended = Some(crate::subscriptions::now());
        tester.target = None;
        stage.send(stage.chat, panel);
        stage.local_shot(
            "61-team-paused",
            &["run-goal", "cancel-goal", "opus-access"],
        );
        assert!(!stage.has("unlimit-goal"));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("run-goal", cx));
        assert_eq!(
            stage.one_action(),
            Action::WithReviewer(
                "fixture-reviewer".into(),
                Box::new(Action::Goal(Some(id), Edit::Run))
            )
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_team_continue_past_saved_limit_requires_explicit_click() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        let mut claude = catalog(&[("claude-opus-5-6", "", "Design review", &["high"], true)]);
        claude.account = Some("fixture-reviewer".into());
        stage.model_event(Provider::Claude, Ok(claude));
        stage.send(stage.chat, Panel::default());
        let mut panel = team_panel(&stage);
        panel.goal_running = false;
        panel.phase = Phase::Paused;
        panel.can_resume = true;
        panel.meter_at = None;
        panel.participants.clear();
        let goal = panel.goal.as_mut().unwrap();
        let id = goal.id.clone();
        goal.state = GoalState::Blocked;
        goal.max_turns = 8;
        goal.token_budget = 45_000;
        goal.blocker = Some("Goal token budget reached.".into());
        panel.unknown_owner = Some(uuid::Uuid::new_v4());
        stage.send(stage.chat, panel.clone());
        stage.act(|w, cx| w.click("open-goal", cx));
        assert!(stage.has("unlimit-goal"));
        assert!(stage.commands().is_empty());
        panel.unknown_owner = None;
        stage.send(stage.chat, panel);
        stage.local_shot("63-team-continue", &["unlimit-goal", "cancel-goal"]);
        assert!(!stage.has("run-goal"));
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("unlimit-goal", cx));
        assert_eq!(
            stage.one_action(),
            Action::WithReviewer(
                "fixture-reviewer".into(),
                Box::new(Action::Goal(Some(id), Edit::Unlimit))
            )
        );
    }
}

#[::core::prelude::v1::test]
fn gallery_goal_steering_queues_and_stop_stay_available_during_native_work() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        stage.catalogs();
        let chat = stage.chat;
        let mut panel = team_panel(&stage);
        panel.can_queue = true;
        panel.can_steer = true;
        panel.goal_turn = Some("goal-turn-1".into());
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.press("ctrl-l", cx));
        let stop = stage.with(|w, _| {
            assert_eq!(w.find("stop-agent").label(), Some("Stop goal"));
            w.find("stop-agent").bounds().center()
        });
        stage.paste("stop everything");
        stage.local_shot(
            "75-goal-steer",
            &["goal-input-status", "steer", "queue", "stop-agent"],
        );
        stage.with(|w, _| {
            assert_eq!(w.find("stop-agent").bounds().center(), stop);
            assert_eq!(
                w.find("goal-input-status").label(),
                Some("Enter steers now. Queue sends after the goal finishes.")
            );
        });
        stage.act(|w, cx| w.press("enter", cx));
        assert_eq!(
            stage.one_action(),
            Action::SteerGoal {
                turn: "goal-turn-1".into(),
                text: "stop everything".into(),
            }
        );
        assert!(stage.reply_text().is_empty());
        stage.paste("Summarize your findings.");
        stage.act(|w, cx| w.click("queue", cx));
        assert_eq!(
            stage.one_action(),
            Action::Enqueue("Summarize your findings.".into())
        );

        panel.pending = Some("Summarize your findings.".into());
        panel.scheduled = true;
        panel.can_steer = false;
        panel.goal_turn = None;
        panel.phase = Phase::Queued;
        stage.send(chat, panel.clone());
        stage.paste("Include screenshots.");
        stage.local_shot(
            "76-goal-between-turns",
            &["goal-input-status", "queued-message", "queue", "stop-agent"],
        );
        assert!(!stage.has("steer"));
        stage.act(|w, cx| w.press("enter", cx));
        assert_eq!(
            stage.one_action(),
            Action::Enqueue("Include screenshots.".into())
        );

        panel.pending = Some("Summarize your findings.\n\nInclude screenshots.".into());
        panel.can_steer = true;
        panel.goal_turn = Some("goal-turn-2".into());
        panel.phase = Phase::Running;
        stage.send(chat, panel.clone());
        stage.paste("Check the dialog too.");
        stage.local_shot(
            "77-goal-queued",
            &["steer", "queue", "stop-agent", "queued-message"],
        );
        stage.with(|w, _| {
            assert_eq!(
                w.find("queued-message").description(),
                Some("Summarize your findings. Include screenshots.")
            );
        });
        stage.act(|w, cx| w.click("steer", cx));
        assert_eq!(
            stage.one_action(),
            Action::SteerGoal {
                turn: "goal-turn-2".into(),
                text: "Check the dialog too.".into(),
            }
        );
        stage.paste("Keep these notes.");
        stage.act(|w, cx| w.click("stop-agent", cx));
        assert_eq!(stage.one_action(), Action::Stop);
        assert_eq!(stage.reply_text(), "Keep these notes.");

        panel.goal_running = false;
        panel.goal_turn = None;
        panel.scheduled = false;
        panel.can_queue = false;
        panel.can_steer = false;
        panel.phase = Phase::Paused;
        panel.goal.as_mut().unwrap().state = GoalState::Paused;
        stage.send(chat, panel);
        stage.local_shot(
            "78-goal-unsent",
            &["queued-message", "edit-pending", "dequeue"],
        );
        stage.act(|w, cx| w.click("edit-pending", cx));
        assert_eq!(stage.one_action(), Action::Dequeue);
        assert_eq!(
            stage.reply_text(),
            "Keep these notes.\n\nSummarize your findings.\n\nInclude screenshots."
        );
    }
}

#[::core::prelude::v1::test]
fn goal_steer_pressed_before_turn_change_never_targets_the_next_turn() {
    use gpui::test::TestEventExt;
    let mut stage = Stage::new(840., 580., false);
    let chat = stage.chat;
    let mut panel = team_panel(&stage);
    panel.can_steer = true;
    panel.goal_turn = Some("first".into());
    stage.send(chat, panel.clone());
    stage.act(|w, cx| w.press("ctrl-l", cx));
    stage.paste("Only this turn");
    let press = stage.with(|w, _| w.find("steer").bounds().center());
    stage.act(|w, cx| {
        w.pointer_move(press, None, cx);
        w.pointer_down(press, MouseButton::Left, cx);
    });
    panel.goal_turn = Some("second".into());
    stage.send(chat, panel);
    stage.act(|w, cx| w.pointer_up(press, MouseButton::Left, cx));
    assert!(stage.commands().is_empty());
    assert_eq!(stage.reply_text(), "Only this turn");
    stage.act(|w, cx| w.click("steer", cx));
    assert_eq!(
        stage.one_action(),
        Action::SteerGoal {
            turn: "second".into(),
            text: "Only this turn".into(),
        }
    );
}

#[::core::prelude::v1::test]
fn ordinary_turns_append_pending_messages_when_the_worker_supports_it() {
    let mut stage = Stage::new(840., 580., false);
    let mut panel = stage.panel.clone();
    panel.scheduled = true;
    panel.pending = Some("First".into());
    panel.can_queue = true;
    stage.send(stage.chat, panel.clone());
    stage.act(|w, cx| w.press("ctrl-l", cx));
    stage.paste("Second");
    stage.act(|w, cx| w.click("queue", cx));
    assert_eq!(stage.one_action(), Action::Enqueue("Second".into()));
    panel.can_steer = false;
    stage.send(stage.chat, panel);
    stage.paste("Third");
    stage.act(|w, cx| w.press("enter", cx));
    assert_eq!(stage.one_action(), Action::Enqueue("Third".into()));
}
