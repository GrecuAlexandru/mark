//! One user submission runs through the worker, provider protocols and SQLite.
//! Each agent is a separate offline process in the same dirty checkout.
use super::*;

mod adversarial;
mod uploads;
mod visual;
use crate::engine::goals::State;

const CHAT: usize = 1;
const LEAD: &str = "0194f6b1-f965-715a-8fd3-ba5e21ea502b";

fn fixture(case: &str) -> Result<Fixture> {
    let mut f = Fixture::new()?;
    let dir = f.dir.path();
    let path = dir.join("studio.toml");
    // Use the product's full-access defaults and actual model identifiers.
    let workers = match case {
        "busy" => "max_workers=1",
        "serial" => "max_workers=2",
        _ => "",
    };
    let profile = fs::read_to_string(&path)?
        .replace("ask_for_permissions=true", workers)
        .replace("codex_model=\"fixture\"", "");
    fs::write(&path, profile)?;
    f.project = Project::load(&path)?;
    assert_eq!(
        f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?,
        CHAT
    );
    fs::write(dir.join("repo/owner.txt"), "unsaved by Git")?;
    fs::write(dir.join("peer.py"), include_str!("delegation.py"))?;
    fs::write(dir.join("scenario"), case)?;
    Ok(f)
}

fn events(f: &Fixture) -> String {
    fs::read_to_string(f.dir.path().join("events")).unwrap_or_default()
}

async fn wait(f: &Fixture, rx: &Events, accept: impl Fn(&Panel) -> bool) -> Panel {
    timeout(Duration::from_secs(25), async {
        loop {
            if let Event::Flow(CHAT, p) = next(rx).await {
                if accept(&p) {
                    return *p;
                }
                assert!(
                    !p.problem
                        && !matches!(p.phase, Phase::Failed | Phase::Conflict)
                        && p.approval.is_none(),
                    "{p:?}\nPeer events:\n{}",
                    events(f)
                );
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("No matching chat update. Peer events:\n{}", events(f)))
}

async fn conversation(f: &Fixture, prompt: Option<&str>) -> Result<Panel> {
    let (mut worker, tx, rx) = f.start()?;
    let (_, panel) = tokio::join!(worker.run(), async {
        if let Some(prompt) = prompt {
            tx.send(Request::Flow(
                CHAT,
                Action::Chat(Provider::Codex, prompt.into()),
            ))
            .unwrap();
        }
        let panel = wait(f, &rx, |p| p.phase == Phase::Ready).await;
        tx.send(Request::Quit).unwrap();
        panel
    });
    Ok(panel)
}

fn check_team(p: &Panel) {
    let goal = p.goal.as_ref().expect("missing native goal");
    assert!(goal.native && !goal.reconcile && !p.goal_running);
    assert_eq!(goal.outcome, "My outcome");
    assert_eq!(goal.milestones[0].title, "Run tests and review");
    assert_eq!((goal.max_turns, goal.token_budget), (0, 0));
    assert_eq!(goal.turns, 1);
    assert_eq!(goal.tokens, Some(780));
    // The tester reported cumulative 40 then 65. Each fresh review cost
    // 40. Repeated snapshots never charge twice or replace the lead's context.
    let metrics = p.metrics.as_ref().unwrap();
    assert_eq!(metrics.turns, 1);
    assert_eq!(metrics.total.total, Some(780));
    assert_eq!(metrics.total.context_used, Some(390));
    assert_eq!(metrics.total.context_limit, Some(64_000));
    let delegated = metrics.delegated.as_ref().unwrap();
    assert_eq!(delegated.total, Some(145));
    assert_eq!(delegated.cached_input, Some(20));
    assert_eq!(goal.extra_tokens, 125);
    assert_eq!(goal.spent(), 905);
    assert_eq!(goal.state, State::Complete);
    assert_eq!(goal.session.as_deref(), Some(LEAD));
    assert_eq!(goal.provider, Some(Provider::Codex));
    assert_eq!(p.text, "Keyboard and design checks complete");
    assert!(!p.uncertain && p.unknown_owner.is_none() && !p.scheduled);
    assert_eq!(p.provider, Some(Provider::Codex));
    let lead = p.choice.as_ref().unwrap();
    assert_eq!(lead.model, "gpt-6.2-astra");
    assert_eq!(lead.effort, "high");
    assert_eq!(p.participants.len(), 2, "{p:?}");
    assert!(
        !p.timeline
            .iter()
            .any(|row| row.kind == "system" && row.title.ends_with(" missing"))
    );
    for child in &p.participants {
        assert!(child.ended.is_some() && child.target.is_none() && child.parent.is_empty());
        assert!(!child.name.is_empty() && !child.assignment.is_empty());
    }
    let actor = |text: &str| {
        let line = p
            .timeline
            .iter()
            .find(|l| !l.actor.is_empty() && l.text.contains(text))
            .unwrap_or_else(|| panic!("Missing child activity {text}: {:?}", p.timeline));
        assert!(p.participants.iter().any(|child| child.id == line.actor));
        &line.actor
    };
    let tester = actor("All six keyboard paths passed");
    let reviewer = actor("Give the toggle a two-pixel focus ring");
    assert_ne!(tester, reviewer);
    assert_eq!(actor("The two-pixel ring appears after Tab"), tester);
    assert_eq!(actor("The revised focus treatment is legible"), reviewer);
    assert!(p.timeline.iter().any(|l| {
        l.actor == *tester
            && l.kind == "command"
            && l.title == "check-keyboard"
            && l.text == "Tab reached the toggle"
    }));
    assert!(
        p.timeline
            .iter()
            .any(|l| { l.actor.is_empty() && l.kind == "assistant" && l.text == p.text })
    );
}

#[tokio::test]
async fn one_goal_runs_two_specialists_exchanges_findings_and_reopens() -> Result<()> {
    let f = fixture("goal")?;
    let result = conversation(&f, Some("/goal /team My outcome\nRun tests and review")).await?;
    check_team(&result);
    let log = events(&f);
    let mut calls: Vec<_> = log.lines().collect();
    calls.sort_unstable();
    assert_eq!(
        calls,
        [
            "goal",
            "integrated",
            "retested",
            "reviewed",
            "reviewed again",
            "tested"
        ]
    );
    let restored = conversation(&f, None).await?;
    check_team(&restored);
    // The in-memory continuation allowance is intentionally not persisted.
    assert_eq!(
        serde_json::to_value(&restored.goal)?,
        serde_json::to_value(&result.goal)?
    );
    assert_eq!(restored.participants, result.participants);
    assert_eq!(events(&f), log, "reopening started a new provider turn");
    assert_eq!(
        fs::read_to_string(f.dir.path().join("repo/owner.txt"))?,
        "unsaved by Git"
    );
    // Child sessions must never displace the lead or leak provider email addresses.
    let db = rusqlite::Connection::open(f.dir.path().join("state/tasks.sqlite3"))?;
    let row: String = db.query_row(
        "SELECT body FROM tasks WHERE slug=?",
        [&f.project.items[CHAT].slug],
        |r| r.get(0),
    )?;
    let task: Value = serde_json::from_str(&row)?;
    assert_eq!(task["session"], LEAD);
    assert!(
        task["goal"]["reviewer"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(task["account"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(!row.contains("@example.invalid"));
    Ok(())
}

#[tokio::test]
async fn stopping_the_lead_stops_the_tester_and_its_process_group() -> Result<()> {
    let f = fixture("stop")?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        tx.send(Request::Flow(
            CHAT,
            Action::Chat(Provider::Codex, "/team Test the toggle".into()),
        ))
        .unwrap();
        let live = wait(&f, &rx, |p| {
            p.timeline.iter().any(|l| l.title == "check-keyboard")
        })
        .await;
        assert!(live.goal.is_none() && live.participants.len() == 1);
        assert_eq!(live.participants[0].ended, None);
        let target = live.participants[0].target.clone().unwrap();
        assert!(target.direct);
        tx.send(Request::Flow(
            CHAT,
            Action::Child(target, Some("Check Enter as well".into())),
        ))
        .unwrap();
        wait(&f, &rx, |p| {
            p.timeline
                .iter()
                .any(|l| l.actor == live.participants[0].id && l.text == "Checking Enter")
        })
        .await;
        tx.send(Request::Flow(CHAT, Action::Stop)).unwrap();
        let paused = wait(&f, &rx, |p| p.phase == Phase::Paused).await;
        assert!(paused.tickets.is_empty() && !paused.scheduled && !paused.can_steer);
        assert!(paused.participants[0].ended.is_some());
        assert!(paused.participants[0].target.is_none());
        tx.send(Request::Quit).unwrap();
    });
    assert!(
        events(&f).contains("tester steered\ninterrupted"),
        "{}",
        events(&f)
    );
    let pids = fs::read_to_string(f.dir.path().join("pids"))?;
    for pid in pids.split_whitespace() {
        timeout(Duration::from_secs(3), async {
            while fs::read_to_string(format!("/proc/{pid}/status"))
                .is_ok_and(|s| !s.contains("State:\tZ"))
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Delegate process {pid} survived Stop"));
    }
    Ok(())
}

#[tokio::test]
async fn resumed_chat_scopes_authorization_and_agent_handles_to_one_dispatch() -> Result<()> {
    let f = fixture("ordinary")?;
    let panel = conversation(&f, Some("Explain the example /team in the docs")).await?;
    assert!(panel.goal.is_none() && panel.participants.is_empty());
    assert_eq!(panel.text, "No delegation authorized");
    assert_eq!(events(&f), "ordinary turn\n");
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        wait(&f, &rx, |p| p.phase == Phase::Ready).await;
        for (prompt, answer) in [
            (
                "@astra-medium Run the keyboard checks",
                "Ran only requested checks",
            ),
            ("Summarize the result", "Follow-up stayed on the lead"),
        ] {
            tx.send(Request::Flow(CHAT, Action::Resume(prompt.into())))
                .unwrap();
            let panel = wait(&f, &rx, |p| p.phase == Phase::Ready && p.text == answer).await;
            assert_eq!(panel.participants.len(), 1);
            assert!(panel.participants[0].target.is_none());
        }
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(events(&f), "ordinary turn\ntested\nexpired\n");
    Ok(())
}

#[tokio::test]
async fn legacy_thread_without_team_tools_keeps_the_assignment_unsent() -> Result<()> {
    let f = fixture("legacy")?;
    let prompt = "/team Check this toggle";
    let original = conversation(&f, Some("Summarize this repository")).await?;
    assert_eq!(original.text, "Legacy answer");
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        wait(&f, &rx, |p| p.phase == Phase::Ready).await;
        tx.send(Request::Flow(CHAT, Action::Resume(prompt.into())))
            .unwrap();
        let failed = wait(&f, &rx, |p| p.phase == Phase::Failed).await;
        assert!(failed.status.contains("team tools"), "{failed:?}");
        assert_eq!(failed.pending.as_deref(), Some(prompt));
        assert!(failed.participants.is_empty() && !failed.uncertain);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(events(&f), "ordinary turn\nlegacy resume\n");
    Ok(())
}

#[tokio::test]
async fn lead_with_no_free_workers_receives_a_failure_without_deadlock() -> Result<()> {
    let f = fixture("busy")?;
    let panel = conversation(&f, Some("/team Test the toggle")).await?;
    assert!(panel.participants.is_empty());
    assert_eq!(panel.text, "No spare workers");
    assert_eq!(events(&f), "ordinary turn\n");
    Ok(())
}

#[tokio::test]
async fn changed_tester_account_cannot_resume_or_replace_the_lead() -> Result<()> {
    let f = fixture("switch")?;
    let panel = conversation(&f, Some("/team Test the toggle")).await?;
    assert!(panel.goal.is_none() && panel.can_resume && !panel.uncertain);
    assert_eq!(panel.text, "The tester account changed");
    assert_eq!(events(&f), "ordinary turn\ntested\n");
    Ok(())
}
