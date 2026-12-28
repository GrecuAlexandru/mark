//! Interleave independent provider streams in the disposable worker fixture.
use super::*;

const GOAL: &str = "/goal /team My outcome\nRun tests and review";

// Keep the fixture's real handshakes, command-line assertions and error log.
// Override only the peer behavior relevant to the scenario before its main block.
fn peers(case: &str, changes: &[(&str, &str)], scenario: &str) -> Result<Fixture> {
    let f = fixture(case)?;
    let path = f.dir.path().join("peer.py");
    let mut source = fs::read_to_string(&path)?;
    for &(before, after) in changes {
        assert!(source.contains(before), "Missing fixture fragment {before}");
        source = source.replace(before, after);
    }
    let (setup, run) = source
        .split_once("\ntry:\n")
        .expect("Missing peer entry point");
    fs::write(path, format!("{setup}\n{scenario}\ntry:\n{run}"))?;
    Ok(f)
}

#[tokio::test]
async fn lead_and_tester_share_an_rpc_id_but_receive_independent_decisions() -> Result<()> {
    let mut f = peers(
        "permissions",
        &[
            (r#""never""#, r#""on-request""#),
            ("danger-full-access", "workspace-write"),
            ("dangerFullAccess", "workspaceWrite"),
            (
                r#"sandbox=dict(type="workspaceWrite")"#,
                r#"sandbox=dict(type="workspaceWrite", writableRoots=[], networkAccess=False,
                     excludeSlashTmp=True, excludeTmpdirEnvVar=True)"#,
            ),
        ],
        r#"
def ask(command):
    send(id="same", method="item/commandExecution/requestApproval",
         params=dict(threadId=THREAD, turnId=TURN, command=command, cwd=os.getcwd()))

def verify(expected):
    assert read() == dict(id="same", result=dict(decision=expected))
    record(f"{ROLE or 'lead'} {expected}")

def lead(goal=None):
    ask("lead check")
    call(101, role="testing", task="Exercise keyboard navigation")
    verify("decline")
    number, body = result()
    assert number == 101 and body["answer"] == CHECK
    finish("Tester allowed once")

def tester(prompt, resumed):
    ask("tester check")
    verify("accept")
    finish(CHECK)
"#,
    )?;
    f.project
        .profile
        .as_mut()
        .unwrap()
        .agents
        .ask_for_permissions = true;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let action = |a| tx.send(Request::Flow(CHAT, a)).unwrap();
        action(Action::Chat(
            Provider::Codex,
            "/team Test the toggle".into(),
        ));
        let both = chat_until(&rx, |p| p.tickets.len() == 2 && p.approval.is_some()).await;
        let (first, question) = both.approval.unwrap();
        assert!(question.contains("lead check"));
        assert_eq!(both.tickets[0], (String::new(), question));
        let tester = &both.participants[0].id;
        assert_eq!(&both.tickets[1].0, tester);
        assert!(both.tickets[1].1.contains("tester check"));
        action(Action::Decide(first.clone(), false));
        let next = chat_until(&rx, |p| {
            p.approval.as_ref().is_some_and(|(key, _)| key != &first)
        })
        .await;
        let (second, question) = next.approval.unwrap();
        assert!(question.contains("Astra") && question.contains("tester check"));
        assert_eq!(next.tickets, [(tester.clone(), question)]);
        action(Action::Decide(second, true));
        let done = chat_until(&rx, |p| p.phase == Phase::Ready).await;
        assert_eq!(done.text, "Tester allowed once");
        assert!(done.approval.is_none() && done.tickets.is_empty());
        tx.send(Request::Quit).unwrap();
    });
    let log = events(&f);
    assert_eq!(log.lines().filter(|s| *s == "lead decline").count(), 1);
    assert_eq!(log.lines().filter(|s| *s == "testing accept").count(), 1);
    Ok(())
}

#[tokio::test]
async fn declined_tester_command_interrupts_a_native_goal_even_if_success_follows() -> Result<()> {
    let f = peers(
        "goal",
        &[],
        r#"
def tester(prompt, resumed):
    # Queue the plausible answer before waiting for the rejection. A client
    # can emit a complete turn before it observes Mark's interrupt.
    send(id=17, method="item/commandExecution/requestApproval",
         params=dict(threadId=THREAD, turnId=TURN, command="extended check",
                     cwd=os.getcwd(), additionalPermissions=dict(network=True)))
    event("item/completed", item=dict(id="denied", type="commandExecution",
          command="extended check", cwd=os.getcwd(), status="declined"))
    finish(CHECK)
    assert read() == dict(id=17, result=dict(decision="decline"))
    record("tester denied")

def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation")
    pause = read("thread/goal/set")
    assert pause["params"] == dict(threadId=THREAD, status="paused", origin="automatic")
    stop = read("turn/interrupt")
    assert stop["params"] == dict(threadId=THREAD, turnId=TURN)
    assert not sys.stdin.read()
    record("goal interrupted")
"#,
    )?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        tx.send(Request::Flow(
            CHAT,
            Action::Chat(Provider::Codex, GOAL.into()),
        ))
        .unwrap();
        let done = wait(&f, &rx, |p| matches!(p.phase, Phase::Failed | Phase::Ready)).await;
        assert_eq!(done.phase, Phase::Failed, "{done:?}");
        assert!(done.status.contains("permission"), "{done:?}");
        let goal = done.goal.unwrap();
        assert!(goal.native && goal.state == State::Blocked && goal.turns == 1);
        assert!(!done.goal_running && !done.scheduled && done.approval.is_none());
        assert!(done.tickets.is_empty() && done.text.is_empty());
        tx.send(Request::Quit).unwrap();
    });
    let log = events(&f);
    assert!(
        log.contains("tester denied") && log.contains("goal interrupted"),
        "{log}"
    );
    Ok(())
}

#[tokio::test]
async fn unidentified_reviewer_receives_no_brief_and_testing_can_continue() -> Result<()> {
    let f = peers(
        "anonymous",
        &[
            (r#"email="reviewer-mark@example.invalid", "#, ""),
            (
                "    msg = read()\n    blocks =",
                r#"    if "email" not in account:
        assert not sys.stdin.read()
        record("reviewer received EOF")
        return
    msg = read()
    blocks ="#,
            ),
        ],
        r#"
def lead(goal=None):
    call(101, role="design_review", task="Critique the toggle")
    number, body = result(False)
    assert number == 101 and "account" in body["error"].lower()
    call(102, role="testing", task="Exercise keyboard navigation")
    number, body = result()
    assert number == 102 and body["answer"] == CHECK
    finish("Testing complete without review")
"#,
    )?;
    let done = conversation(&f, Some("/team Test and review the toggle")).await?;
    assert_eq!(done.text, "Testing complete without review");
    assert_eq!(events(&f), "ordinary turn\nreviewer received EOF\ntested\n");
    assert!(done.can_resume && !done.uncertain);
    assert!(
        done.participants
            .iter()
            .any(|c| c.name.contains("Opus") && c.status == "failed")
    );
    Ok(())
}

#[tokio::test]
async fn large_specialist_briefs_and_reports_survive_both_directions_and_followups() -> Result<()> {
    let f = peers(
        "goal",
        &[
            (
                "assert ROLE == \"testing\"",
                "assert ROLE == 'testing' and prompt.endswith(BRIEF)",
            ),
            (
                "assert \"Critique the toggle\" in prompt",
                "assert prompt.endswith('Critique the toggle' + BRIEF)",
            ),
            (
                "assert RECHECK in prompt and REVIEW in prompt",
                "assert RECHECK in prompt and REVIEW in prompt\n        assert 'Critique the toggle' + BRIEF in prompt and prompt.endswith('Review the rerun' + BRIEF)",
            ),
        ],
        r#"
# Use the standard pair of delegates and both peer handoffs. The normal
# peer checks compare each received report to the full expected answer.
BRIEF = "打" * 24_000 + "End of brief"
REPORT = "✓" * 24_000 + "End of report"
CHECK += REPORT
REVIEW += REPORT
RECHECK += REPORT
SECOND += REPORT

original_call = call
def call(number, tool="mark_delegate", **arguments):
    arguments["task" if tool == "mark_delegate" else "message"] += BRIEF
    original_call(number, tool, **arguments)
"#,
    )?;
    let done = conversation(&f, Some(GOAL)).await?;
    assert_eq!(done.text, "Keyboard and design checks complete");
    assert_eq!(done.goal.unwrap().state, State::Complete);
    assert!(events(&f).contains("integrated"));
    Ok(())
}

#[tokio::test]
async fn simultaneous_followups_exchange_the_last_completed_reports() -> Result<()> {
    let f = peers(
        "goal",
        &[
            (
                "record(\"retested\")",
                "again_with('design_review')\n        record('retested')",
            ),
            (
                "assert RECHECK in prompt and REVIEW in prompt",
                "assert CHECK in prompt and REVIEW in prompt and RECHECK not in prompt\n        again_with('testing')",
            ),
        ],
        r#"
def again_with(other):
    (ROOT / (ROLE + ".again")).touch()
    meet(other + ".again")

def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation")
    call(102, role="design_review", task="Critique the toggle")
    first = dict([result(), result()])
    test, design = first[101]["agent_id"], first[102]["agent_id"]
    call(103, "mark_message", agent_id=test, message="Retest after the fix", include_from=design)
    call(104, "mark_message", agent_id=design, message="Review the rerun", include_from=test)
    second = dict([result(), result()])
    assert second[103]["agent_id"] == test and second[103]["answer"] == RECHECK
    assert second[104]["agent_id"] == design and second[104]["answer"] == SECOND
    finish("Keyboard and design checks complete", goal)
"#,
    )?;
    let done = conversation(&f, Some(GOAL)).await?;
    check_team(&done);
    Ok(())
}

#[tokio::test]
async fn unmetered_tester_allows_integration_but_no_next_native_turn() -> Result<()> {
    let f = peers(
        "goal",
        &[(
            r#"p["tokenBudget"] is None"#,
            r#"p["tokenBudget"] == 100_000"#,
        )],
        r#"
def tester(prompt, resumed):
    global CASE
    CASE = "omit_usage"
    finish(CHECK)

def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation")
    pause = read("thread/goal/set")
    assert pause["params"] == dict(threadId=THREAD, status="paused", origin="automatic")
    send(id=pause["id"], result=dict(goal=dict(goal, status="paused")))
    number, body = result()
    assert number == 101 and body["answer"] == CHECK
    finish("Tester replied without a usage report")
    assert not sys.stdin.read()
    record("no continuation")
"#,
    )?;
    let done = conversation(&f, Some(&GOAL.replace("/goal", "/goal=100k"))).await?;
    assert_eq!(done.text, "Tester replied without a usage report");
    let goal = done.goal.unwrap();
    assert!(goal.native && goal.state == State::Paused && goal.turns == 1);
    assert!(!done.goal_running && !done.scheduled && !goal.reconcile);
    assert_eq!(events(&f), "goal\nno continuation\n");
    Ok(())
}

#[tokio::test]
async fn changed_claude_account_gets_no_assignment_even_with_a_valid_subscription() -> Result<()> {
    let f = peers(
        "changed",
        &[(
            "    msg = read()\n    blocks =",
            r#"    if "email" in account:
        assert not sys.stdin.read()
        record("different reviewer received EOF")
        return
    msg = read()
    blocks ="#,
        )],
        r#"
def lead(goal=None):
    call(101, role="design_review", task="Critique the toggle")
    number, body = result(False)
    assert number == 101 and "account" in body["error"].lower()
    finish("Review was unavailable")
"#,
    )?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let request = Action::Chat(Provider::Codex, "@opus Review the toggle".into());
        tx.send(Request::Flow(
            CHAT,
            Action::WithReviewer("other-identity".into(), Box::new(request)),
        ))
        .unwrap();
        let done = wait(&f, &rx, |p| p.phase == Phase::Ready).await;
        assert_eq!(done.text, "Review was unavailable");
        assert_eq!(done.participants.len(), 1);
        assert_eq!(done.participants[0].status, "failed");
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        events(&f),
        "ordinary turn\ndifferent reviewer received EOF\n"
    );
    Ok(())
}

#[tokio::test]
async fn cancelled_callback_is_refused_and_live_retries_do_not_repeat_testing() -> Result<()> {
    let f = peers(
        "callback",
        &[("gpt-6.2-astra", "gpt-6.3-astra")],
        r#"
def lead(goal=None):
    item = dict(type="dynamicToolCall", tool="mark_delegate",
                arguments=dict(role="testing", task="Exercise keyboard navigation"))
    event("item/completed", item=dict(item, id="call_mark_20", status="failed", success=False))
    call(20, **item["arguments"])
    n, error = result(False)
    assert n == 20 and "ended" in error["error"]
    event("item/started", item=dict(item, id="call_mark_21", status="inProgress"))
    call(21, **item["arguments"])
    call(21, **item["arguments"])
    n, body = result()
    assert n == 21 and body["answer"] == CHECK
    event("item/completed", item=dict(item, id="call_mark_21", status="completed", success=True,
          contentItems=[dict(type="inputText", text=json.dumps(body))]))
    call(22, repeat=21, **item["arguments"])
    assert result() == (22, body)
    call(23, repeat=21, role="testing", task="Change this tool request")
    assert result(False)[0] == 23
    finish("One assignment")
"#,
    )?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let request = Action::Chat(Provider::Codex, "@astra-medium Test this toggle".into());
        tx.send(Request::ModelFlow(
            CHAT,
            crate::flow::Choice {
                provider: Provider::Codex,
                model: "gpt-6.3-astra".into(),
                effort: "high".into(),
                login: None,
            },
            request,
        ))
        .unwrap();
        let done = wait(&f, &rx, |p| p.phase == Phase::Ready).await;
        assert_eq!(done.text, "One assignment");
        assert_eq!(done.participants.len(), 1);
        assert!(done.timeline.iter().any(|row| row.actor.is_empty()
            && row.title == "Assignment · Astra · Medium"
            && row.text == "All six keyboard paths passed"));
        assert!(
            !done
                .timeline
                .iter()
                .any(|row| row.text.contains("agent_id"))
        );
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(events(&f), "ordinary turn\ntested\n");
    Ok(())
}

#[tokio::test]
async fn parallel_requests_share_one_spare_worker_without_waiting_for_other_chats() -> Result<()> {
    let f = peers(
        "serial",
        &[(
            "        meet(\"testing\")",
            "        assert (ROOT / 'tester-closed').is_file()",
        )],
        r#"
def tester(prompt, resumed):
    record("tested")
    finish(CHECK)
    assert not sys.stdin.read()
    (ROOT / "tester-closed").touch()

def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation")
    call(102, role="design_review", task="Critique the toggle")
    assert result()[0] == 101
    assert result()[0] == 102
    finish("Both specialists checked the toggle")
"#,
    )?;
    let done = conversation(&f, Some("/team Test and review the toggle")).await?;
    assert_eq!(done.text, "Both specialists checked the toggle");
    assert_eq!(done.participants.len(), 2);
    assert_eq!(events(&f), "ordinary turn\ntested\nreviewed\n");
    Ok(())
}

#[tokio::test]
async fn the_leads_claim_cannot_stand_in_for_a_missing_specialist_report() -> Result<()> {
    for (test, expected) in [
        (false, "Team reports missing"),
        (true, "Design review missing"),
    ] {
        let f = peers(
            if test { "partial" } else { "omitted" },
            &[],
            r#"
def lead(goal=None):
    if CASE == "partial":
        call(101, role="testing", task="Exercise keyboard navigation")
        assert result()[1]["answer"] == CHECK
    finish("Both specialists approved")
"#,
        )?;
        let done = conversation(&f, Some("/team Test and review the toggle")).await?;
        assert_eq!(done.participants.len(), usize::from(test));
        assert!(
            done.timeline
                .iter()
                .any(|row| row.title == expected && row.kind == "system" && row.status == "failed")
        );
        let restored = conversation(&f, None).await?;
        assert!(restored.timeline.iter().any(|row| row.title == expected));
    }
    Ok(())
}

#[tokio::test]
async fn continuous_team_finishes_twelve_turns_despite_missing_usage_and_large_spend() -> Result<()>
{
    let f = peers(
        "goal",
        &[],
        r#"
def tester(prompt, resumed):
    global CASE
    CASE = "omit_usage"
    finish(CHECK)

def lead(goal=None):
    global TURN
    call(101, role="testing", task="Exercise keyboard navigation")
    number, body = result()
    assert number == 101 and body["answer"] == CHECK
    for i in range(1,13):
        if i > 1:
            TURN = f"0194f6b1-f965-715a-8fd3-ba5e21ea5{i:03d}"
            send(method="turn/started", params=dict(threadId=THREAD, turn=dict(id=TURN)))
        event("item/completed", item=dict(id=f"reply-{i}", type="agentMessage", phase="final_answer", text="PASS" if i < 12 else "All components verified"))
        event("thread/goal/updated", goal=dict(goal, status="complete" if i==12 else "active",
            tokensUsed=i*55000, timeUsedSeconds=12*i))
        send(method="turn/completed", params=dict(threadId=THREAD, turn=dict(id=TURN, status="completed")))
    assert not sys.stdin.read()
    record("finished without pause")
"#,
    )?;
    let done = conversation(&f, Some(GOAL)).await?;
    let goal = done.goal.unwrap();
    assert_eq!(
        (goal.turns, goal.tokens, goal.state),
        (12, Some(660_000), State::Complete)
    );
    assert!(!done.goal_running && !done.scheduled && !goal.reconcile);
    assert_eq!(events(&f), "goal\nfinished without pause\n");
    let restored = conversation(&f, None).await?;
    assert_eq!(restored.goal.unwrap().state, State::Complete);
    assert_eq!(events(&f), "goal\nfinished without pause\n");
    Ok(())
}
