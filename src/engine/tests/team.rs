//! Exercise the real queue and SQLite checkpoints without launching a client.
use super::*;
use goals::{Edit, State};
use harness::Usage;
use tokio::sync::oneshot;

const REQUEST: &str = "/goal /team Verify the toggle\nTest the keyboard";

fn new_chat() -> Result<(OldProject, usize)> {
    let mut old = OldProject::new(0)?;
    let i = old.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    Ok((old, i))
}

fn edit(e: &mut Engine, i: usize, edit: Edit) -> Result<()> {
    let id = e.tasks[&i].goal.as_ref().unwrap().id.clone();
    e.action(i, Action::Goal(Some(id), edit), None)
}

// Take the queued job at the same boundary as dispatch, then drive the
// provider events ourselves so a test can close between individual receipts.
fn begin(e: &mut Engine, i: usize) -> Result<mpsc::UnboundedReceiver<Control>> {
    assert_eq!(e.queue.pop_front(), Some(i));
    let task = e.tasks.get_mut(&i).unwrap();
    let job = task.queued.take().unwrap();
    assert!(job.goal_run() || matches!(job, Job::Native(NativeOperation::CompleteGoal)));
    task.phase = Phase::Running;
    let (tx, rx) = mpsc::unbounded_channel();
    e.active.insert(i, Active::new(Uuid::new_v4(), tx, job));
    e.save(i)?;
    Ok(rx)
}

fn update(e: &mut Engine, index: usize, message: Message) -> Result<()> {
    e.update(Update {
        index,
        epoch: e.active[&index].epoch,
        message,
    })
}

fn signal(e: &mut Engine, i: usize, signal: Signal) -> Result<()> {
    update(e, i, Message::Signal(signal))
}

fn connect(e: &mut Engine, i: usize, thread: &str) -> Result<()> {
    signal(e, i, Signal::Account("verified".into()))?;
    signal(e, i, Signal::Session(thread.into()))
}

fn receipt(e: &mut Engine, i: usize, make: fn(oneshot::Sender<()>) -> Signal) -> Result<()> {
    let (tx, mut rx) = oneshot::channel();
    signal(e, i, make(tx))?;
    rx.try_recv()?;
    Ok(())
}

#[test]
fn queued_pause_and_failed_preflight_leave_the_first_goal_runnable() -> Result<()> {
    let (old, i) = new_chat()?;
    let (mut e, _) = old.claim()?;
    e.action(i, Action::Chat(Provider::Codex, REQUEST.into()), None)?;
    let id = e.panel(i).goal.unwrap().id;
    edit(&mut e, i, Edit::Pause)?;
    assert!(e.queue.is_empty() && e.panel(i).can_start_goal);
    drop(e);

    let (mut e, _) = old.claim()?;
    let panel = e.panel(i);
    assert!(panel.can_start_goal && !panel.can_resume && !panel.goal_running);
    assert!(e.queue.is_empty() && !e.working());
    assert_eq!(panel.goal.unwrap().state, State::Paused);
    edit(&mut e, i, Edit::Run)?;
    let _controls = begin(&mut e, i)?;
    let failure = Err(anyhow::anyhow!("Model unavailable"));
    update(&mut e, i, Message::Done(Box::new(failure)))?;
    let panel = e.panel(i);
    assert!(panel.can_start_goal && !panel.can_resume && !panel.uncertain);
    let goal = panel.goal.unwrap();
    assert_eq!(goal.id, id);
    assert_eq!(goal.state, State::Blocked);
    assert!(goal.team.enabled() && !goal.linked());
    edit(&mut e, i, Edit::Run)?;
    assert_eq!(e.queue, [i]);
    assert_eq!(
        e.panel(i)
            .timeline
            .iter()
            .filter(|l| l.kind == "user")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn only_the_first_send_receipt_binds_a_new_goal_thread_across_crashes() -> Result<()> {
    let (old, i) = new_chat()?;
    let (mut e, _) = old.claim()?;
    e.action(i, Action::Chat(Provider::Codex, REQUEST.into()), None)?;
    let _controls = begin(&mut e, i)?;
    connect(&mut e, i, "unwritten")?;
    // Force an unrelated checkpoint between allocation and BeforeSend.
    signal(&mut e, i, Signal::Status("Connecting".into()))?;
    drop(e);

    let (mut e, _) = old.claim()?;
    let task = &e.tasks[&i];
    assert!(task.session.is_none() && task.provider_goal.is_none());
    assert!(task.goal.as_ref().unwrap().session.is_none());
    assert!(e.queue.is_empty() && e.panel(i).can_start_goal);
    edit(&mut e, i, Edit::Run)?;
    let _controls = begin(&mut e, i)?;
    connect(&mut e, i, "bound")?;
    receipt(&mut e, i, Signal::BeforeSend)?;
    // The provider never acknowledged activation. Reopen for reconciliation.
    drop(e);

    let (e, _) = old.claim()?;
    let task = &e.tasks[&i];
    let goal = task.goal.as_ref().unwrap();
    assert_eq!(task.session.as_deref(), Some("bound"));
    assert_eq!(goal.session, task.session);
    assert_eq!(task.provider_goal, goal.expected());
    assert!(goal.reconcile && goal.linked() && goal.team.enabled());
    assert_eq!(goal.state, State::Paused);
    assert!(e.queue.is_empty() && !e.working() && !e.panel(i).can_start_goal);
    Ok(())
}

#[test]
fn a_new_goal_session_resets_the_cursor_but_keeps_prior_chat_spend() -> Result<()> {
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    let usage = |total, context| Usage {
        total: Some(total),
        context_used: Some(context),
        cumulative: true,
        ..Default::default()
    };
    let metrics = &mut e.tasks.get_mut(&i).unwrap().metrics;
    let clock = metrics.start(false);
    metrics.report(&clock, &usage(1000, 900));
    e.action(i, Action::Continue(Provider::Codex, REQUEST.into()), None)?;
    let _controls = begin(&mut e, i)?;
    connect(&mut e, i, "new-thread")?;
    receipt(&mut e, i, Signal::BeforeSend)?;
    assert_eq!(e.tasks[&i].metrics.total.context_used, None);
    for _ in 0..2 {
        signal(&mut e, i, Signal::Usage(Box::new(usage(100, 80))))?;
    }
    let metrics = &e.tasks[&i].metrics;
    assert_eq!(metrics.last.total, Some(100));
    assert_eq!(metrics.total.total, Some(1100));
    assert_eq!(metrics.total.context_used, Some(80));
    Ok(())
}

#[test]
fn confirming_an_unidentified_session_caps_a_composer_goal_at_one_turn() -> Result<()> {
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    let nonce = e.panel(i).unknown_owner.unwrap();
    let request = || Action::Resume(REQUEST.into());
    assert!(e.action(i, request(), None).is_err());
    e.action_with(i, request(), None, None, Some(nonce))?;
    assert!(matches!(
        e.tasks[&i].queued,
        Some(Job::Native(NativeOperation::Goal { max_turns: 1, .. }))
    ));
    edit(&mut e, i, Edit::Pause)?;
    let id = e.panel(i).goal.unwrap().id;
    let run = Action::Goal(Some(id), Edit::Run);
    assert!(e.action_with(i, run, None, None, Some(nonce)).is_err());
    assert!(e.queue.is_empty());
    Ok(())
}

#[test]
fn a_second_composer_goal_waits_for_explicit_replacement() -> Result<()> {
    let (old, i) = new_chat()?;
    let (mut e, _) = old.claim()?;
    e.action(i, Action::Chat(Provider::Codex, REQUEST.into()), None)?;
    let _controls = begin(&mut e, i)?;
    connect(&mut e, i, "original")?;
    receipt(&mut e, i, Signal::BeforeSend)?;
    receipt(&mut e, i, Signal::GoalSlot)?;
    signal(&mut e, i, Signal::GoalTurn)?;
    signal(
        &mut e,
        i,
        Signal::Goal {
            status: "complete".into(),
            tokens: 123,
            seconds: 4,
        },
    )?;
    signal(&mut e, i, Signal::ClientFinished { success: true })?;
    update(
        &mut e,
        i,
        Message::Done(Box::new(Ok(Outcome::NativeComplete))),
    )?;
    let first = e.tasks[&i].provider_goal.clone().unwrap();
    e.action(i, Action::Resume("/goal /team Check contrast".into()), None)?;
    drop(e);

    let (mut e, _) = old.claim()?;
    let panel = e.panel(i);
    assert!(panel.replaces_goal && !panel.goal_running && e.queue.is_empty());
    assert_eq!(panel.goal.unwrap().state, State::Paused);
    assert_eq!(e.tasks[&i].provider_goal.as_ref(), Some(&first));
    let archive = e.goal_history(i, i64::MAX)?;
    assert_eq!(archive.items.len(), 1);
    assert_eq!(archive.items[0].tokens, Some(123));
    edit(&mut e, i, Edit::Run)?;
    assert_eq!(e.queue, [i]);
    assert!(matches!(
        &e.tasks[&i].queued,
        Some(Job::Native(NativeOperation::Goal { objective, .. }))
            if objective.starts_with("Check contrast")
    ));
    Ok(())
}

fn checklist(e: &mut Engine, i: usize, provider: Provider) -> Result<()> {
    let task = e.tasks.get_mut(&i).unwrap();
    task.provider = Some(provider);
    task.account = Some("verified".into());
    task.refresh_owner();
    let create = Edit::Create {
        outline: "/team Verify the toggle".into(),
        max_turns: 3,
        token_budget: 10_000,
        native: false,
    };
    e.action(i, Action::Goal(None, create), None)
}

#[test]
fn a_non_codex_checklist_cannot_silently_discard_team_permissions() -> Result<()> {
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    checklist(&mut e, i, Provider::Claude)?;
    let error = edit(&mut e, i, Edit::Run).unwrap_err();
    assert!(error.to_string().contains("Codex"), "{error:#}");
    assert_eq!(e.panel(i).goal.unwrap().state, State::Paused);
    assert!(e.queue.is_empty() && !e.working());
    Ok(())
}

#[test]
fn a_delegate_needs_a_live_receipt_and_can_exhaust_the_checklist_budget_alone() -> Result<()> {
    let old = OldProject::new(2)?;
    let i = old.first + 1;
    let (mut e, _) = old.claim()?;
    checklist(&mut e, i, Provider::Codex)?;
    edit(&mut e, i, Edit::Run)?;
    let mut controls = begin(&mut e, i)?;
    connect(&mut e, i, "thread-1")?;
    let authorize = |e: &mut Engine, dispatch| -> Result<bool> {
        let (receipt, mut ack) = oneshot::channel();
        signal(e, i, Signal::DelegateSend { dispatch, receipt })?;
        Ok(ack.try_recv().is_ok())
    };
    assert!(!authorize(&mut e, Uuid::new_v4())?);
    receipt(&mut e, i, Signal::BeforeSend)?;
    let dispatch = Uuid::new_v4();
    assert!(authorize(&mut e, dispatch)?);
    assert!(!authorize(&mut e, dispatch)?);
    signal(
        &mut e,
        i,
        Signal::DelegateUsage(Box::new(Usage {
            total: Some(10_001),
            ..Default::default()
        })),
    )?;
    assert!(matches!(controls.try_recv(), Ok(Control::Stop)));
    assert!(!authorize(&mut e, Uuid::new_v4())?);
    drop(e);

    let (e, _) = old.claim()?;
    let panel = e.panel(i);
    let goal = panel.goal.unwrap();
    assert_eq!(goal.state, State::Blocked);
    assert_eq!(goal.spent(), 10_001);
    assert!(panel.metrics.unwrap().last.total.is_none());
    assert!(e.queue.is_empty() && !e.working());
    Ok(())
}

#[test]
fn goal_reviewer_stays_bound_across_pause_restart_and_a_changed_catalog() -> Result<()> {
    for catalog in [None, Some("claude-one".to_owned())] {
        let (old, i) = new_chat()?;
        let (mut e, _) = old.claim()?;
        e.submit(
            i,
            Action::Chat(Provider::Codex, REQUEST.into()),
            None,
            None,
            None,
            catalog.clone(),
        )?;
        if catalog.is_none() {
            let _controls = begin(&mut e, i)?;
            connect(&mut e, i, "lead")?;
            receipt(&mut e, i, Signal::BeforeSend)?;
            receipt(&mut e, i, Signal::GoalSlot)?;
            signal(&mut e, i, Signal::GoalTurn)?;
            signal(&mut e, i, Signal::Reviewer("claude-one".into()))?;
            receipt(&mut e, i, |receipt| Signal::DelegateSend {
                dispatch: Uuid::new_v4(),
                receipt,
            })?;
            // Even a crash directly after the dispatch receipt can't drop
            // the reviewer. Recovery itself never re-sends the request.
        } else {
            edit(&mut e, i, Edit::Pause)?;
        }
        drop(e);
        let (mut e, _) = old.claim()?;
        let goal = e.panel(i).goal.unwrap();
        assert_eq!(goal.reviewer.as_deref(), Some("claude-one"));
        assert!(!e.working() && e.queue.is_empty());
        if catalog.is_some() {
            e.submit(
                i,
                Action::Goal(Some(goal.id), Edit::Run),
                None,
                None,
                None,
                Some("claude-two".into()),
            )?;
            assert_eq!(
                e.panel(i).goal.unwrap().reviewer.as_deref(),
                Some("claude-one")
            );
            assert_eq!(e.queue, [i]);
        }
    }
    Ok(())
}

#[test]
fn an_explicit_team_budget_survives_restart_and_a_bad_limit_sends_nothing() -> Result<()> {
    let (old, i) = new_chat()?;
    let (mut e, _) = old.claim()?;
    for bad in [
        "/goal=0k",
        "/goal=25",
        "/goal /goal=10k",
        "/goal=9223372036854776k",
        "/goal=18446744073709551615k",
        "/goal=1.5k",
    ] {
        let text = format!("{bad} /team Verify the toggle");
        let err = e
            .action(i, Action::Chat(Provider::Codex, text), None)
            .unwrap_err();
        assert!(err.to_string().contains("/goal"), "{err}");
        assert!(e.queue.is_empty() && e.panel(i).goal.is_none());
    }
    let text = "/goal=250k /team /views Verify the catalog\nInspect the toggle";
    e.action(i, Action::Chat(Provider::Codex, text.into()), None)?;
    edit(&mut e, i, Edit::Pause)?;
    drop(e);
    let (mut e, _) = old.claim()?;
    edit(&mut e, i, Edit::Run)?;
    let goal = e.panel(i).goal.unwrap();
    assert!(goal.team.views() && goal.token_budget == 250_000);
    assert_eq!(goal.outcome, "Verify the catalog");
    assert!(
        matches!(&e.tasks[&i].queued, Some(Job::Native(NativeOperation::Goal {
        objective, token_budget: 250_000, max_turns: 0
    })) if !objective.contains("/goal="))
    );
    Ok(())
}

#[test]
fn interrupted_unlimit_recovers_the_actual_binding_even_on_manual_completion() -> Result<()> {
    for confirmed in [0, 750_000] {
        let (old, i) = new_chat()?;
        let (mut e, _) = old.claim()?;
        e.action(
            i,
            Action::Chat(Provider::Codex, REQUEST.replace("/goal", "/goal=750k")),
            None,
        )?;
        let _lead = begin(&mut e, i)?;
        connect(&mut e, i, "original")?;
        receipt(&mut e, i, Signal::BeforeSend)?;
        receipt(&mut e, i, Signal::GoalSlot)?;
        signal(&mut e, i, Signal::GoalTurn)?;
        signal(
            &mut e,
            i,
            Signal::Goal {
                status: "budgetLimited".into(),
                tokens: 750_001,
                seconds: 10,
            },
        )?;
        signal(&mut e, i, Signal::ClientFinished { success: true })?;
        update(
            &mut e,
            i,
            Message::Done(Box::new(Ok(Outcome::NativeComplete))),
        )?;
        assert!(edit(&mut e, i, Edit::Run).is_err());
        edit(&mut e, i, Edit::Unlimit)?;
        let _next = begin(&mut e, i)?;
        connect(&mut e, i, "original")?;
        receipt(&mut e, i, Signal::BeforeSend)?;
        drop(e);

        let (mut e, _) = old.claim()?;
        let goal = e.panel(i).goal.unwrap();
        assert_eq!(
            (goal.token_budget, goal.max_turns, goal.previous_budget),
            (0, 0, Some(750_000))
        );
        assert_eq!(goal.tokens, Some(750_001));
        assert!(e.queue.is_empty() && !e.working() && e.tasks[&i].prior_binding.is_none());
        edit(&mut e, i, Edit::Complete)?;
        let _done = begin(&mut e, i)?;
        signal(
            &mut e,
            i,
            Signal::GoalVersion(
                harness::GoalVersion {
                    tokens: 750_001,
                    seconds: 10,
                    ..Default::default()
                },
                confirmed,
            ),
        )?;
        signal(
            &mut e,
            i,
            Signal::Goal {
                status: "complete".into(),
                tokens: 750_001,
                seconds: 10,
            },
        )?;
        update(
            &mut e,
            i,
            Message::Done(Box::new(Ok(Outcome::NativeComplete))),
        )?;
        drop(e);
        let (e, _) = old.claim()?;
        assert_eq!(e.tasks[&i].provider_goal.as_ref().unwrap().1, confirmed);
        assert!(e.panel(i).goal.unwrap().previous_budget.is_none());
    }
    Ok(())
}

#[test]
fn long_goal_uses_the_same_native_reference_after_pause_and_restart() -> Result<()> {
    for size in [3930, 12000] {
        let (old, i) = new_chat()?;
        let text = format!("Improve Nook\n\n## Testing\n  {} ✓\nEnd", "x".repeat(size));
        let path = crate::uploads::goal_path(&text);
        let (mut e, _) = old.claim()?;
        e.action(
            i,
            Action::Chat(Provider::Codex, format!("/goal /team /views {text}")),
            None,
        )?;
        let goal = e.panel(i).goal.unwrap();
        let (objective, budget) = goal.expected().unwrap();
        assert_eq!(budget, 0);
        assert!(objective.starts_with("Improve Nook\n") && objective.contains(&path));
        assert!(objective.chars().count() <= harness::MAX_GOAL_CHARS);
        assert!(goal.team.views() && goal.team.enabled());
        edit(&mut e, i, Edit::Pause)?;
        drop(e);
        let (mut e, _) = old.claim()?;
        assert!(e.queue.is_empty());
        edit(&mut e, i, Edit::Run)?;
        let restored = e.panel(i).goal.unwrap();
        assert_eq!(goal.id, restored.id);
        assert_eq!(restored.brief.as_deref(), Some(text.as_str()));
        assert_eq!(restored.expected(), Some((objective, 0)));
    }
    Ok(())
}

#[test]
fn failed_goal_validation_does_not_consume_the_new_chat() -> Result<()> {
    let (old, i) = new_chat()?;
    let (mut e, _) = old.claim()?;
    assert!(
        e.action(
            i,
            Action::Chat(Provider::Codex, "/goal=0k /team Draft".into()),
            None
        )
        .is_err()
    );
    e.action(i, Action::Chat(Provider::Codex, REQUEST.into()), None)?;
    let goal = e.panel(i).goal.unwrap();
    assert!(goal.brief.is_none());
    assert!(goal.expected().unwrap().0.contains("Test the keyboard"));
    Ok(())
}

#[test]
fn live_goal_steering_is_turn_specific_and_the_queue_waits_for_real_completion() -> Result<()> {
    for outcome in [
        "complete",
        "paused",
        "blocked",
        "usageLimited",
        "stop",
        "failed",
        "restart",
    ] {
        let (old, i) = new_chat()?;
        let (mut e, _) = old.claim()?;
        e.action(i, Action::Chat(Provider::Codex, REQUEST.into()), None)?;
        let mut controls = begin(&mut e, i)?;
        connect(&mut e, i, "bound")?;
        receipt(&mut e, i, Signal::BeforeSend)?;
        signal(&mut e, i, Signal::GoalTurn)?;
        signal(&mut e, i, Signal::GoalSteerable("first".into()))?;
        signal(&mut e, i, Signal::DelegateUnmetered)?;
        assert!(e.panel(i).can_steer && e.panel(i).can_queue);
        let steer = || Action::SteerGoal {
            turn: "first".into(),
            text: "stop everything".into(),
        };
        e.action(i, steer(), None)?;
        assert!(
            matches!(controls.try_recv(), Ok(Control::SteerGoal { turn, text }) if turn == "first" && text == "stop everything")
        );
        signal(&mut e, i, Signal::SteeringClosed)?;
        assert!(!e.panel(i).can_steer && e.panel(i).can_queue);
        e.action(i, Action::Enqueue("Inspect the result".into()), None)?;
        assert!(e.panel(i).scheduled && e.panel(i).can_queue);
        signal(&mut e, i, Signal::GoalTurn)?;
        signal(&mut e, i, Signal::GoalSteerable("second".into()))?;
        assert!(e.action(i, steer(), None).is_err());
        assert!(e.action(i, Action::Steer("Unbound".into()), None).is_err());
        assert!(controls.try_recv().is_err());
        assert!(
            e.action(i, Action::Enqueue("/team Change providers".into()), None)
                .is_err()
        );
        e.action(i, Action::Enqueue("Report the checks".into()), None)?;
        let combined = "Inspect the result\n\nReport the checks";
        assert_eq!(e.panel(i).pending.as_deref(), Some(combined));
        if outcome != "restart" {
            if outcome == "stop" {
                e.action(i, Action::Stop, None)?;
                assert!(matches!(controls.try_recv(), Ok(Control::Stop)));
                assert!(!e.panel(i).scheduled);
            } else if outcome != "failed" {
                signal(
                    &mut e,
                    i,
                    Signal::Goal {
                        status: outcome.into(),
                        tokens: 124,
                        seconds: 2,
                    },
                )?;
            }
            signal(
                &mut e,
                i,
                Signal::ClientFinished {
                    success: outcome != "failed",
                },
            )?;
            let result = if outcome == "failed" {
                Err(anyhow::anyhow!("Disconnected"))
            } else {
                Ok(Outcome::NativeComplete)
            };
            update(&mut e, i, Message::Done(Box::new(result)))?;
            if outcome == "complete" {
                assert_eq!(e.queue, [i]);
                assert!(matches!(&e.tasks[&i].queued,Some(Job::Turn(text,true)) if text==combined));
                assert!(e.panel(i).pending.is_none());
            } else {
                assert!(e.queue.is_empty());
                assert_eq!(e.panel(i).pending.as_deref(), Some(combined));
            }
        }
        drop(e);
        let (e, _) = old.claim()?;
        assert!(!e.panel(i).scheduled && !e.panel(i).can_steer && e.queue.is_empty());
        assert_eq!(e.panel(i).pending.as_deref(), Some(combined));
    }
    Ok(())
}
