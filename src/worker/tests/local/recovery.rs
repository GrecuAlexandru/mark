//! Each block starts and stops the real single-owner worker. Only the
//! subscription peer is simulated. Its append-only log detects extra sends.
use super::*;

const START: &str = r#"
session(True)
start("Remember the first decision")
answer("Anchor in the first answer",1000)
"#;

fn fixture() -> Result<Fixture> {
    let mut f = Fixture::new()?;
    f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    peer(&f, START);
    Ok(f)
}

fn send(tx: &Handle, action: Action) {
    tx.send(Request::Flow(1, action)).unwrap();
}

async fn wait(rx: &Events, accept: impl Fn(&Panel) -> bool) -> Panel {
    loop {
        if let Event::Flow(1, panel) = next(rx).await {
            if accept(&panel) {
                return *panel;
            }
            assert!(
                !panel.problem && panel.phase != Phase::Failed,
                "{}",
                panel.status
            );
        }
    }
}

async fn ready(rx: &Events) -> Panel {
    wait(rx, |p| p.phase == Phase::Ready).await
}

async fn begin(tx: &Handle, rx: &Events) -> Panel {
    send(
        tx,
        Action::Chat(Provider::Codex, "Remember the first decision".into()),
    );
    let panel = ready(rx).await;
    assert!(panel.can_resume && !panel.uncertain && panel.unknown_owner.is_none());
    panel
}

async fn seed(f: &Fixture) -> Result<()> {
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        begin(&tx, &rx).await;
        tx.send(Request::Quit).unwrap();
    });
    Ok(())
}

async fn goal(tx: &Handle, rx: &Events, native: bool, turns: u32) -> String {
    send(tx, create(native, turns));
    let g = wait(rx, |p| p.goal.is_some()).await.goal.unwrap();
    assert_eq!(g.state, State::Paused);
    assert_eq!(g.turns, 0);
    g.id
}

#[tokio::test]
async fn a_crash_after_dispatch_and_before_reply_never_repeats_a_tool_or_goal_step() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
r=read("turn/start")
p=r["params"]
assert "Exercise the control" in p["input"][0]["text"]
(root/"dispatch").write_text(p["clientUserMessageId"])
with Path("kept").open("a") as out: print("side effect",file=out)
mark("executed before ack")
os._exit(23)
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            let id = goal(&tx, &rx, false, 3).await;
            send(&tx, Action::Goal(Some(id), Edit::Run));
            let failed = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(failed.uncertain && failed.pending.is_none());
            let g = failed.goal.unwrap();
            assert_eq!(g.turns, 1);
            assert_eq!(g.state, State::Blocked);
            tx.send(Request::Quit).unwrap();
        });
    }
    peer(
        &f,
        r#"
session()
start("Only inspect previous work")
answer("One change was retained",2000)
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let p = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(p.uncertain && p.pending.is_none());
            assert_eq!(log(&f).len(), 2);
            let id = p.goal.unwrap().id;
            send(&tx, Action::Goal(Some(id), Edit::Run));
            assert!(wait(&rx, |p| p.problem).await.status.contains("uncertain"));
            send(&tx, Action::Resume(String::new()));
            assert!(wait(&rx, |p| p.problem).await.status.contains("uncertain"));
            assert_eq!(log(&f).len(), 2);
            send(&tx, Action::Resume("Only inspect previous work".into()));
            let end = ready(&rx).await;
            assert!(!end.uncertain && end.pending.is_none());
            assert_eq!(end.goal.unwrap().turns, 1);
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "executed before ack",
            "reconciled",
            "send Only inspect previous work"
        ]
    );
    assert_eq!(
        fs::read_to_string(f.dir.path().join("repo/kept"))?,
        "side effect\n"
    );
    Ok(())
}

#[tokio::test]
async fn account_change_preserves_exact_long_unsent_message_and_does_not_load_history() -> Result<()>
{
    let f = fixture()?;
    seed(&f).await?;
    let message = format!("prefix{}\nend<>\n", "aé".repeat(45_000));
    fs::write(
        f.dir.path().join("peer.py"),
        format!(
            "{}\nif sys.stdin.readline(): mark('exposed session')\n",
            LOCAL.replace("offline@example.invalid", "other@example.invalid")
        ),
    )?;
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            send(&tx, Action::Resume(message.clone()));
            let failed = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(failed.status.contains("account changed"));
            assert_eq!(failed.pending.as_deref(), Some(message.as_str()));
            assert!(!failed.uncertain && !failed.scheduled);
            tx.send(Request::Quit).unwrap();
        });
    }
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let restored = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(!restored.uncertain && !restored.scheduled && restored.unknown_owner.is_none());
            assert_eq!(restored.pending.as_deref(), Some(message.as_str()));
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(log(&f), ["send Remember the first decision"]);
    Ok(())
}

#[tokio::test]
async fn bounded_checklist_runs_use_only_authoritative_reports_and_keep_a_safe_restart_point()
-> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
n=len((root/"effects").read_text().splitlines())
assert 1<=n<=2
start("milestone "+str(n))
answer("MARK_EVIDENCE: verified section "+str(n),1000*(n+1))
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            let id = goal(&tx, &rx, false, 2).await;
            send(&tx, Action::Goal(Some(id), Edit::Run));
            let g = ready(&rx).await.goal.unwrap();
            assert_eq!(g.turns, 2);
            assert_eq!(g.state, State::Paused);
            assert_eq!(g.tokens, Some(2000));
            assert_eq!(g.evidence.len(), 2);
            assert!(g.milestones[0].reported && !g.milestones[0].checked);
            assert_eq!(g.next_step(), Some(2));
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(log(&f).len(), 3);
    peer(
        &f,
        r#"
session()
start("milestone 3")
event("item/agentMessage/delta",itemId="final",delta="MARK_EVIDENCE: a provisional success that must be replaced")
item("final","agentMessage",phase="final_answer",text="MARK_BLOCKED: need input")
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=3500)))
done()
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let g = ready(&rx).await.goal.unwrap();
        assert_eq!(g.state, State::Paused);
        assert_eq!(g.next_step(), Some(2));
        assert_eq!(log(&f).len(), 3);
        send(&tx, Action::Goal(Some(g.id), Edit::Run));
        let g = ready(&rx).await.goal.unwrap();
        assert_eq!(g.state, State::Blocked);
        assert_eq!(g.blocker.as_deref(), Some("need input"));
        assert_eq!(g.evidence.len(), 2);
        assert_eq!(g.failures, 1);
        assert_eq!(g.spent(), 2500);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f).len(), 4);
    Ok(())
}

#[tokio::test]
async fn compaction_and_reopen_keep_older_messages_searchable_and_goal_disarmed() -> Result<()> {
    let f = fixture()?;
    peer(
        &f,
        r#"
session(True)
start("Remember the first decision")
for n in range(650):
    item("cmd-"+str(n),"commandExecution",command="check "+str(n),status="completed",exitCode=0,aggregatedOutput="ok")
answer("Latest result",1000)
"#,
    );
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
r=read("thread/compact/start")
assert r["params"]==dict(threadId="main")
mark("compact")
send(id=r["id"],result={})
send(method="turn/started",params=dict(threadId="main",turn=dict(id="first")))
event("item/started",item=dict(type="contextCompaction",id="shorten"))
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=1200),last=dict(totalTokens=200),modelContextWindow=32000))
for _ in range(2): item("shorten","contextCompaction",status="completed")
event("thread/compacted")
done()
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let p = ready(&rx).await;
            assert!(!p.timeline.iter().any(|l| l.text.contains("first decision")));
            let id = goal(&tx, &rx, false, 3).await;
            send(&tx, Action::Compact);
            let compacted = ready(&rx).await;
            assert_eq!(compacted.goal.unwrap().id, id);
            let m = compacted.metrics.unwrap();
            assert_eq!(m.total.total, Some(1200));
            assert_eq!(m.total.compactions, Some(1));
            assert_eq!(m.total.context_used, Some(200));
            tx.send(Request::Quit).unwrap();
        });
    }
    peer(
        &f,
        r#"
session()
start("Continue after compaction")
answer("Reviewed the decision",1500)
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let p = ready(&rx).await;
        assert_eq!(p.goal.unwrap().turns, 0);
        let token = Uuid::new_v4();
        tx.send(Request::Search(1, token, "first decision".into(), i64::MAX))
            .unwrap();
        loop {
            if let Event::Results(id, page) = next(&rx).await {
                assert_eq!(id, token);
                let lines = page.unwrap().entries;
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].text, "Remember the first decision");
                break;
            }
        }
        assert_eq!(log(&f).len(), 2);
        send(&tx, Action::Resume("Continue after compaction".into()));
        let p = ready(&rx).await;
        assert_eq!(p.metrics.unwrap().total.total, Some(1500));
        assert_eq!(p.goal.unwrap().state, State::Paused);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "compact",
            "send Continue after compaction"
        ]
    );
    Ok(())
}

// A native goal must be the only thing starting the next turn. Receiving
// turn/start here would duplicate the provider's own idle continuation.
fn maintenance_peer(f: &Fixture, script: &str) {
    // Cleanup must work with a retired model. It must not load a model,
    // start a thread, resume a session or send input.
    let auth = LOCAL
        .lines()
        .filter(|l| !l.contains("reply(\"model/list\""))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(f.dir.path().join("peer.py"), format!("{auth}\n{script}")).unwrap();
}

const NATIVE: &str = r#"
state=root/"native.json"
def save(g):
    state.write_text(json.dumps(g))
def get():
    obj=json.loads(state.read_text()) if state.exists() else None
    r=reply("thread/goal/get",goal=obj)
    assert r["params"]["threadId"]=="main"
    return obj
def activate(fresh=True):
    old=get()
    session()
    assert get()==old
    if fresh and old:
        assert old["status"]=="complete" and get()==old
        r=reply("thread/goal/clear",cleared=True)
        assert r["params"]==dict(threadId="main",origin="automatic")
        mark("retire")
        state.unlink()
        assert get() is None
    r=read("thread/goal/set")
    p=r["params"]
    assert p["status"]=="active" and p["threadId"]=="main" and p["origin"]=="user"
    if fresh:
        assert p["tokenBudget"]==25000 and "Verify keyboard support" in p["objective"]
        g=dict(threadId="main",objective=p["objective"],tokenBudget=p["tokenBudget"],status="active",tokensUsed=0,timeUsedSeconds=0)
        mark("activate")
    else:
        assert set(p)=={"threadId","status","origin"}
        g=dict(old,status="active")
        mark("resume goal")
    save(g)
    send(id=r["id"],result=dict(goal=g))
    send(method="turn/started",params=dict(threadId="main",turn=dict(id="first")))
    return g
def end(g):
    r=read("thread/goal/set")
    assert r["params"]==dict(threadId="main",status="paused",origin="automatic")
    mark("pause")
    paused=dict(g,status="paused",tokensUsed=g["tokensUsed"]+300,timeUsedSeconds=g["timeUsedSeconds"]+1)
    save(paused)
    send(id=r["id"],result=dict(goal=paused))
    item("report","agentMessage",phase="final_answer",text="Verified the requested controls")
    done()
"#;

#[tokio::test]
async fn native_goal_one_turn_resume_explicit_completion_replacement_and_conversion() -> Result<()>
{
    let f = fixture()?;
    seed(&f).await?;
    peer(&f, &format!("{NATIVE}\nend(activate())"));
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            let id = goal(&tx, &rx, true, 1).await;
            send(&tx, Action::Goal(Some(id), Edit::Run));
            let g = ready(&rx).await.goal.unwrap();
            assert!(g.native && g.linked() && !g.reconcile);
            assert_eq!(g.state, State::Paused);
            assert_eq!(g.turns, 1);
            assert_eq!(g.spent(), 300);
            assert!(g.evidence[0].contains("Verified"));
            send(&tx, Action::New);
            assert!(wait(&rx, |p| p.problem).await.status.contains("Codex goal"));
            send(&tx, Action::Continue(Provider::Codex, "new".into()));
            assert!(wait(&rx, |p| p.problem).await.status.contains("Codex goal"));
            tx.send(Request::Quit).unwrap();
        });
    }
    peer(&f, &format!("{NATIVE}\nend(activate(False))"));
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let g = ready(&rx).await.goal.unwrap();
            assert_eq!(g.turns, 1);
            assert_eq!(
                log(&f),
                ["send Remember the first decision", "activate", "pause"]
            );
            let id = Some(g.id);
            send(&tx, Action::Goal(id.clone(), Edit::Run));
            let g = ready(&rx).await.goal.unwrap();
            assert_eq!(g.turns, 2);
            assert_eq!(g.spent(), 600);
            maintenance_peer(
                &f,
                &format!(
                    "{NATIVE}\n{}",
                    r#"
old=get()
r=read("thread/goal/set")
assert r["params"]==dict(threadId="main",origin="user",status="complete")
g=dict(old,status="complete")
save(g)
mark("complete")
send(id=r["id"],result=dict(goal=g))
"#
                ),
            );
            send(&tx, Action::Goal(id.clone(), Edit::Complete));
            let old = ready(&rx).await.goal.unwrap();
            assert_eq!(old.state, State::Complete);
            let Action::Goal(_, edit) = create(true, 1) else {
                unreachable!()
            };
            send(&tx, Action::Goal(id, edit));
            let panel = ready(&rx).await;
            assert!(panel.replaces_goal);
            assert_ne!(panel.goal.unwrap().id, old.id);
            tx.send(Request::Quit).unwrap();
        });
    }
    let db = rusqlite::Connection::open(f.dir.path().join("state/tasks.sqlite3"))?;
    let data: String = db.query_row("SELECT body FROM goal_history", [], |row| row.get(0))?;
    let previous: crate::engine::goals::Goal = serde_json::from_str(&data)?;
    assert_eq!(previous.spent(), 600);
    assert_eq!(previous.evidence.len(), 2);
    drop(db);
    peer(&f, &format!("{NATIVE}\nend(activate())"));
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let panel = ready(&rx).await;
            assert!(panel.replaces_goal);
            let id = Some(panel.goal.unwrap().id);
            send(&tx, Action::Goal(id.clone(), Edit::Run));
            let g = ready(&rx).await.goal.unwrap();
            assert_eq!(g.turns, 1);
            assert_eq!(g.spent(), 300);
            maintenance_peer(
                &f,
                &format!(
                    "{NATIVE}\n{}",
                    r#"
assert get()["status"]=="paused"
r=reply("thread/goal/clear",cleared=True)
assert r["params"]==dict(threadId="main",origin="user")
state.unlink()
mark("clear")
"#
                ),
            );
            send(&tx, Action::Goal(id, Edit::Checklist));
            let panel = ready(&rx).await;
            let g = panel.goal.unwrap();
            assert!(!g.native && g.session.is_none() && !panel.replaces_goal);
            assert_eq!(g.state, State::Paused);
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "activate",
            "pause",
            "resume goal",
            "pause",
            "complete",
            "retire",
            "activate",
            "pause",
            "clear"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn stale_steering_returns_to_the_editor_while_the_client_exits() -> Result<()> {
    let f = fixture()?;
    peer(
        &f,
        r#"
import time
session(True)
start("Finish the turn")
answer("All done")
assert sys.stdin.readline()==""
# Leave the process alive until the UI has handled a stale frame.
while not (root/"release").exists(): time.sleep(0.005)
mark("exit")
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    let late = "Keep this next instruction";
    tokio::join!(worker.run(), async {
        send(&tx, Action::Chat(Provider::Codex, "Finish the turn".into()));
        let sealed = wait(&rx, |p| p.can_queue && p.meter_at.is_none()).await;
        assert!(!sealed.can_steer && sealed.phase == Phase::Running);
        send(&tx, Action::Steer(late.into()));
        loop {
            if let Event::Unsent(1, _, body) = next(&rx).await {
                assert_eq!(body, late);
                break;
            }
        }
        fs::write(f.dir.path().join("release"), "").unwrap();
        let complete = ready(&rx).await;
        assert!(complete.timeline.iter().all(|l| l.text != late));
        tx.send(Request::Quit).unwrap();
    });
    let slug = &f.project.items[1].slug;
    let saved = worker.journal.workspace(["toggle", slug].into_iter())?;
    assert_eq!(saved.replies[&1], late);
    assert_eq!(log(&f), ["send Finish the turn", "exit"]);
    Ok(())
}

#[tokio::test]
async fn approval_denial_disarms_an_existing_queue_even_if_provider_finishes_successfully()
-> Result<()> {
    let f = fixture()?;
    peer(
        &f,
        r#"
session(True)
start("Permission test")
send(method="item/commandExecution/requestApproval",id="only",params=dict(threadId="main",turnId="first",itemId="cmd",cwd=os.getcwd(),command="check test"))
assert read()==dict(id="only",result=dict(decision="decline"))
mark("declined once")
answer("Skipping the check")
"#,
    );
    let next_message = "Follow up after success";
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            send(&tx, Action::Chat(Provider::Codex, "Permission test".into()));
            let request = wait(&rx, |p| p.approval.is_some()).await;
            send(&tx, Action::Enqueue(next_message.into()));
            wait(&rx, |p| p.scheduled).await;
            send(&tx, Action::Decide(request.approval.unwrap().0, false));
            let complete = ready(&rx).await;
            assert!(complete.approval.is_none() && !complete.scheduled);
            assert_eq!(complete.pending.as_deref(), Some(next_message));
            tx.send(Request::Quit).unwrap();
        });
    }
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let restored = ready(&rx).await;
        assert_eq!(restored.pending.as_deref(), Some(next_message));
        assert!(!restored.scheduled && restored.tickets.is_empty());
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f), ["send Permission test", "declined once"]);
    Ok(())
}

#[tokio::test]
async fn checklist_budget_interrupts_a_running_step_and_never_renews_on_reopen() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
start("milestone 1")
send(method="item/commandExecution/requestApproval",id="request",
     params=dict(threadId="main",turnId="first",itemId="cmd",cwd=os.getcwd(),command="test fixture"))
for _ in range(2): event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=2000)))
r=read("turn/interrupt")
mark("interrupt")
send(id=r["id"],result={})
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            send(
                &tx,
                Action::Goal(
                    None,
                    Edit::Create {
                        outline: "Verify the release\nPrepare\nCheck".into(),
                        max_turns: 3,
                        token_budget: 1000,
                        native: false,
                    },
                ),
            );
            let id = ready(&rx).await.goal.unwrap().id;
            send(&tx, Action::Goal(Some(id), Edit::Run));
            let stopped = wait(&rx, |p| p.phase == Phase::Paused).await;
            assert_eq!(stopped.goal.as_ref().unwrap().spent(), 1000);
            assert!(stopped.status.contains("budget"));
            assert!(stopped.tickets.is_empty() && stopped.approval.is_none());
            assert_eq!(log(&f).last().unwrap(), "interrupt");
            tx.send(Request::Quit).unwrap();
        });
    }
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let p = wait(&rx, |p| p.phase == Phase::Paused).await;
        let g = p.goal.unwrap();
        assert_eq!(g.turns, 1);
        assert_eq!(g.tokens, Some(1000));
        assert_eq!(g.state, State::Blocked);
        assert!(g.blocker.as_deref().is_some_and(|s| s.contains("budget")));
        send(&tx, Action::Goal(Some(g.id), Edit::Run));
        let p = wait(&rx, |p| p.problem).await;
        assert!(p.status.contains("uncertain") || p.status.contains("budget"));
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "send milestone 1",
            "interrupt"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn unidentified_sessions_require_fresh_single_turn_confirmation_in_the_worker() -> Result<()>
{
    let f = fixture()?;
    let unsigned = |script: &str| {
        fs::write(
            f.dir.path().join("peer.py"),
            format!("{LOCAL}\n{script}").replace(",email=\"offline@example.invalid\"", ""),
        )
    };
    unsigned(START)?;
    let confirm = |nonce, action| Action::ConfirmSession(nonce, Box::new(action));
    let prior;
    {
        let (mut worker, tx, rx) = f.start()?;
        let (_, nonce) = tokio::join!(worker.run(), async {
            send(
                &tx,
                Action::Chat(Provider::Codex, "Remember the first decision".into()),
            );
            let nonce = ready(&rx).await.unknown_owner.unwrap();
            send(&tx, Action::Resume("Not authorized".into()));
            let rejected = wait(&rx, |p| p.problem).await;
            assert!(rejected.status.contains("session’s account is unknown"));
            tx.send(Request::Quit).unwrap();
            nonce
        });
        prior = nonce;
    }
    assert_eq!(log(&f).len(), 1);
    unsigned(
        r#"
session()
start("milestone 1")
answer("MARK_EVIDENCE: successful local test",2000)
"#,
    )?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let now = ready(&rx).await.unknown_owner.unwrap();
        assert_ne!(prior, now);
        let id = goal(&tx, &rx, false, 3).await;
        let run = || Action::Goal(Some(id.clone()), Edit::Run);
        send(&tx, confirm(prior, run()));
        assert!(
            wait(&rx, |p| p.problem)
                .await
                .status
                .contains("account is unknown")
        );
        send(&tx, confirm(now, run()));
        let p = ready(&rx).await;
        let g = p.goal.unwrap();
        assert_eq!(g.state, State::Paused);
        assert_eq!(g.turns, 1);
        assert_eq!(g.next_step(), Some(1));
        assert_ne!(p.unknown_owner.unwrap(), now);
        send(&tx, confirm(now, run()));
        assert!(
            wait(&rx, |p| p.problem)
                .await
                .status
                .contains("account is unknown")
        );
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        ["send Remember the first decision", "send milestone 1"]
    );
    Ok(())
}

#[tokio::test]
async fn missing_root_reports_stop_work_but_do_not_lock_out_an_explicit_retry() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
n=len((root/"effects").read_text().splitlines())
start("milestone 1")
child("worker")
item("child-finish","agentMessage","worker","task",text="MARK_EVIDENCE: child only",phase="final_answer")
done("worker","task")
answer("MARK_EVIDENCE:   " if n==1 else "Working on it",1000*(n+1))
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            let id = goal(&tx, &rx, false, 3).await;
            for attempts in 1..=2 {
                send(&tx, Action::Goal(Some(id.clone()), Edit::Run));
                let g = ready(&rx).await.goal.unwrap();
                assert_eq!(g.state, State::Blocked);
                assert_eq!(g.failures, attempts);
                assert_eq!(g.next_step(), Some(0));
                assert!(g.evidence.is_empty());
            }
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(log(&f).len(), 3);
    peer(
        &f,
        r#"
session()
start("milestone 1")
answer("MARK_BLOCKED: need a decision",4000)
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let id = ready(&rx).await.goal.unwrap().id;
        let edit = |op| send(&tx, Action::Goal(Some(id.clone()), op));
        assert_eq!(log(&f).len(), 3);
        edit(Edit::Run);
        let g = ready(&rx).await.goal.unwrap();
        assert_eq!(g.state, State::Blocked);
        assert_eq!(g.failures, 3);
        assert_eq!(g.blocker.as_deref(), Some("need a decision"));
        assert_eq!(g.spent(), 3000);
        edit(Edit::Evidence("Updated the test setup".into()));
        let p = ready(&rx).await;
        assert_eq!(p.goal.unwrap().failures, 0);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f).len(), 4);
    Ok(())
}

#[tokio::test]
async fn a_disconnected_delivery_keeps_the_entire_unicode_message_without_replay() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    // The full JSON representation exceeds the two-megabyte render window.
    let message = format!(
        "Beginning of the long request · {}{}\nEND ✅",
        "😃漢字".repeat(14500),
        "\u{1e}".repeat(350_000)
    );
    peer(
        &f,
        r#"
session()
start("Beginning of the long request")
mark("accepted once")
os._exit(5)
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            send(&tx, Action::Resume(message.clone()));
            let p = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(p.uncertain && p.pending.is_none());
            assert!(
                p.timeline
                    .iter()
                    .any(|line| line.kind == "user" && line.text == message)
            );
            tx.send(Request::Quit).unwrap();
        });
    }
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let p = wait(&rx, |p| p.phase == Phase::Failed).await;
        assert!(p.uncertain && !p.scheduled && p.pending.is_none());
        assert!(
            p.timeline
                .iter()
                .any(|line| line.kind == "user" && line.text == message)
        );
        let token = Uuid::new_v4();
        tx.send(Request::Search(
            1,
            token,
            "Beginning of the long request".into(),
            i64::MAX,
        ))
        .unwrap();
        loop {
            if let Event::Results(id, page) = next(&rx).await {
                assert_eq!(id, token);
                let found = page.unwrap().entries;
                assert_eq!(found.len(), 1);
                assert_eq!(found[0].text, message);
                break;
            }
        }
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "send Beginning of the long request",
            "accepted once"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_component_baseline_is_retryable_only_after_explicit_resume() -> Result<()> {
    let f = Fixture::new()?;
    let link = f.dir.path().join("repo/invalid-link");
    std::os::unix::fs::symlink("toggle.html", &link)?;
    peer(
        &f,
        r#"
session(True)
start("Repair the control")
answer("Verified fixture locally")
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            tx.send(Request::Flow(
                0,
                Action::Create(Provider::Codex, "Repair the control".into()),
            ))
            .unwrap();
            let p = phase(&rx, Phase::Paused).await;
            assert!(p.status.contains("baseline") && p.can_resume);
            assert!(log(&f).is_empty());
            tx.send(Request::Quit).unwrap();
        });
    }
    fs::remove_file(link)?;
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let p = phase(&rx, Phase::Paused).await;
        assert!(p.can_resume && !p.scheduled && p.workspace.is_none());
        assert!(log(&f).is_empty());
        tx.send(Request::Flow(0, Action::Resume(String::new())))
            .unwrap();
        let p = phase(&rx, Phase::Ready).await;
        assert!(p.can_resume && p.workspace.is_some());
        assert_eq!(p.text, "Verified fixture locally");
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f), ["send Repair the control"]);
    Ok(())
}

#[tokio::test]
async fn new_chat_and_component_work_are_pinned_to_the_login_at_submission() -> Result<()> {
    for index in [0, 1] {
        let f = fixture()?;
        peer(
            &f,
            r#"
if sys.stdin.readline():mark("unexpected start")
"#,
        );
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let text = "Do this on my selected plan";
            let action = if index == 1 {
                Action::Chat(Provider::Codex, text.into())
            } else {
                Action::Create(Provider::Codex, text.into())
            };
            tx.send(Request::ModelFlow(
                index,
                crate::flow::Choice {
                    login: Some("different-workspace".into()),
                    provider: Provider::Codex,
                    model: "fixture".into(),
                    effort: "high".into(),
                },
                action,
            ))
            .unwrap();
            let failed = if index == 1 {
                wait(&rx, |p| p.phase == Phase::Failed).await
            } else {
                phase(&rx, Phase::Failed).await
            };
            assert!(failed.status.contains("account changed"));
            assert!(failed.can_resume && !failed.uncertain && !failed.scheduled);
            assert!(
                failed
                    .timeline
                    .iter()
                    .any(|line| line.kind == "user" && line.text == text)
            );
            tx.send(Request::Quit).unwrap();
        });
        assert!(log(&f).is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_crash_before_retiring_an_identical_goal_never_adopts_or_clears_the_predecessor()
-> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(&f, &format!("{NATIVE}\nend(activate())"));
    let path = f.dir.path().join("native.json");
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            ready(&rx).await;
            let id = Some(goal(&tx, &rx, true, 1).await);
            send(&tx, Action::Goal(id.clone(), Edit::Run));
            let original = ready(&rx).await.goal.unwrap();
            assert!(original.linked());
            maintenance_peer(
                &f,
                &format!(
                    "{NATIVE}\n{}",
                    r#"
old=get()
r=read("thread/goal/set")
g=dict(old,status="complete")
save(g)
mark("completed first")
send(id=r["id"],result=dict(goal=g))
"#
                ),
            );
            send(&tx, Action::Goal(id.clone(), Edit::Complete));
            assert_eq!(ready(&rx).await.goal.unwrap().state, State::Complete);
            let Action::Goal(_, edit) = create(true, 1) else {
                unreachable!()
            };
            send(&tx, Action::Goal(id, edit));
            let replacement = ready(&rx).await.goal.unwrap();
            assert_ne!(replacement.id, original.id);
            assert_eq!(replacement.outcome, original.outcome);
            peer(
                &f,
                &format!(
                    "{NATIVE}\n{}",
                    r#"
old=get()
session()
assert get()==old
read("thread/goal/get")
mark("before retire")
os._exit(22)
"#
                ),
            );
            send(&tx, Action::Goal(Some(replacement.id), Edit::Run));
            let failed = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert_eq!(failed.goal.unwrap().state, State::Blocked);
            tx.send(Request::Quit).unwrap();
        });
    }
    let bytes = fs::read(&path)?;
    assert_eq!(log(&f).last().unwrap(), "before retire");
    let inspect = format!("{NATIVE}\nget()\nif sys.stdin.readline():mark('unexpected mutation')");
    peer(&f, &inspect);
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let id = Some(
            wait(&rx, |p| p.phase == Phase::Failed)
                .await
                .goal
                .unwrap()
                .id,
        );
        send(&tx, Action::Goal(id.clone(), Edit::Run));
        let blocked = wait(&rx, |p| p.phase == Phase::Failed).await;
        assert!(blocked.status.contains("before activation"));
        assert_eq!(blocked.goal.unwrap().state, State::Blocked);
        maintenance_peer(&f, &inspect);
        send(&tx, Action::Goal(id, Edit::Cancel));
        assert_eq!(ready(&rx).await.goal.unwrap().state, State::Cancelled);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "activate",
            "pause",
            "completed first",
            "before retire"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn removed_component_disarms_preparation_until_explicit_resume() -> Result<()> {
    let f = Fixture::new()?;
    peer(&f, "raise AssertionError('No launch authorized')");
    let (mut worker, _, rx) = f.start()?;
    let engine = worker.engine.as_mut().unwrap();
    engine.action(
        0,
        Action::Create(Provider::Codex, "Test local files".into()),
        None,
    )?;
    engine.refresh_catalog(Vec::new())?;
    let paused = phase(&rx, Phase::Paused).await;
    assert!(!paused.can_resume && !paused.scheduled && paused.status.contains("removed"));
    assert!(
        engine
            .action(0, Action::Resume(String::new()), None)
            .is_err()
    );
    engine.refresh_catalog(f.project.items.clone())?;
    let recovered = phase(&rx, Phase::Paused).await;
    assert!(recovered.can_resume && !recovered.scheduled);
    assert!(
        recovered
            .timeline
            .iter()
            .any(|line| line.text == "Test local files")
    );
    engine.pump(&worker.journal)?;
    assert!(!engine.working());
    assert!(log(&f).is_empty());
    Ok(())
}

#[tokio::test]
async fn removed_component_interrupts_live_work_drops_authorization_and_keeps_followup()
-> Result<()> {
    let f = Fixture::new()?;
    peer(
        &f,
        r#"
session(True)
start("Inspect this toggle")
item("msg","agentMessage",text="Working")
r=read("turn/interrupt")
mark("interrupt")
send(id=r["id"],result={})
done(status="interrupted")
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        tx.send(Request::Flow(
            0,
            Action::Create(Provider::Codex, "Inspect this toggle".into()),
        ))
        .unwrap();
        until(&rx, |p| p.can_queue && p.text.contains("Working")).await;
        tx.send(Request::Flow(0, Action::Enqueue("Follow up once".into())))
            .unwrap();
        until(&rx, |p| p.scheduled).await;
        tx.send(Request::Catalog(Vec::new())).unwrap();
        let stopping = until(&rx, |p| p.status.contains("removed")).await;
        assert!(!stopping.scheduled && !stopping.can_queue && stopping.approval.is_none());
        let paused = phase(&rx, Phase::Paused).await;
        assert!(!paused.can_resume && !paused.scheduled);
        tx.send(Request::Catalog(f.project.items.clone())).unwrap();
        let ready = until(&rx, |p| p.phase == Phase::Paused && p.can_resume).await;
        assert_eq!(ready.pending.as_deref(), Some("Follow up once"));
        assert!(!ready.scheduled);
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f), ["send Inspect this toggle", "interrupt"]);
    Ok(())
}

#[tokio::test]
async fn replacement_checkout_blocks_saved_session_and_pending_dispatch() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    let (mut worker, _, rx) = f.start()?;
    let engine = worker.engine.as_mut().unwrap();
    engine.action(1, Action::Resume("Must stay here".into()), None)?;
    let root = f.dir.path().join("repo");
    fs::rename(&root, f.dir.path().join("old"))?;
    fs::create_dir(&root)?;
    crate::tests::init(&root)?;
    fs::write(root.join("owner"), "untouched")?;
    engine.pump(&worker.journal)?;
    let paused = wait(&rx, |p| p.phase == Phase::Paused).await;
    assert!(
        paused.status.contains("checkout changed"),
        "{}",
        paused.status
    );
    assert_eq!(paused.pending.as_deref(), Some("Must stay here"));
    assert!(!engine.working());
    assert!(
        engine
            .action(1, Action::Resume("Another".into()), None)
            .is_err()
    );
    assert!(
        engine
            .checkout(1, Uuid::new_v4(), Query::Overview, false)
            .await
            .is_err()
    );
    assert_eq!(log(&f), ["send Remember the first decision"]);
    assert_eq!(fs::read_to_string(root.join("owner"))?, "untouched");
    Ok(())
}

#[tokio::test]
async fn reply_only_draft_reopens_in_first_message_without_attach_or_send() -> Result<()> {
    let mut f = fixture()?;
    seed(&f).await?;
    let blank = format!("@chat-{}", Uuid::new_v4());
    let both = format!("@chat-{}", Uuid::new_v4());
    let live = f.project.items[1].slug.clone();
    f.project.push_chat(blank.clone())?;
    f.project.push_chat(both.clone())?;
    let (mut worker, tx, rx) = f.start()?;
    for (name, value) in [
        (&blank, "Unsent before the crash"),
        (&both, "Keep second"),
        (&live, "Follow up"),
    ] {
        worker
            .journal
            .save_brief(&format!("@reply/{name}"), value)?;
    }
    worker.journal.save_brief(&both, "Keep first")?;
    worker.journal.pin(&blank, true)?;
    tx.send(Request::Workspace).unwrap();
    tx.send(Request::Quit).unwrap();
    worker.run().await;
    let (mut drafts, mut replies) = (None, None);
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::Replies(r) => replies = Some(r),
            Event::Workspace { briefs, pinned } => {
                assert!(pinned.contains(&2));
                drafts = Some(briefs);
            }
            Event::SaveFailed(e) | Event::Failed(e) => panic!("{e}"),
            _ => {}
        }
    }
    let drafts = drafts.unwrap();
    let replies = replies.unwrap();
    assert_eq!(drafts[&2], "Unsent before the crash");
    assert_eq!(drafts[&3], "Keep first");
    assert!(!drafts.contains_key(&1) && !replies.contains_key(&2));
    assert_eq!(replies[&1], "Follow up");
    assert_eq!(replies[&3], "Keep second");
    let stored = worker
        .journal
        .workspace(f.project.items.iter().map(|item| item.slug.as_str()))?;
    assert_eq!(stored.briefs, drafts);
    assert_eq!(stored.replies, replies);
    assert_eq!(log(&f), ["send Remember the first decision"]);
    Ok(())
}

#[tokio::test]
async fn archiving_and_immediately_quitting_cannot_restore_an_old_prompt_as_a_new_draft()
-> Result<()> {
    let f = fixture()?;
    let (mut worker, tx, rx) = f.start()?;
    let slug = f.project.items[1].slug.clone();
    tokio::join!(worker.run(), async {
        tx.send(Request::Brief(1, "Remember the first decision".into()))
            .unwrap();
        begin(&tx, &rx).await;
        tx.send(Request::Rename(1, "Custom name".into())).unwrap();
        tx.send(Request::Reply(1, "A follow-up".into())).unwrap();
        tx.send(Request::GoalDraft(1, "An outline".into())).unwrap();
        tx.send(Request::Brief(0, "Owner's component brief".into()))
            .unwrap();
        send(&tx, Action::New);
        tx.send(Request::Quit).unwrap();
        // Intentionally do not let the view acknowledge the empty panel.
    });
    let state = worker
        .journal
        .workspace(["toggle", slug.as_str()].into_iter())?;
    assert_eq!(state.briefs.len(), 1);
    assert_eq!(state.briefs[&0], "Owner's component brief");
    assert!(state.replies.is_empty() && state.names.is_empty() && state.goals.is_empty());
    assert!(worker.journal.unsent_chats()?.is_empty());
    assert_eq!(log(&f), ["send Remember the first decision"]);
    Ok(())
}

#[tokio::test]
async fn a_submitted_chat_no_longer_appears_in_the_unsent_draft_index() -> Result<()> {
    let f = fixture()?;
    let (mut worker, tx, rx) = f.start()?;
    let slug = &f.project.items[1].slug;
    worker
        .journal
        .save_brief(slug, "Remember the first decision")?;
    tokio::join!(worker.run(), async {
        begin(&tx, &rx).await;
        tx.send(Request::Quit).unwrap();
    });
    assert!(worker.journal.unsent_chats()?.is_empty());
    assert_eq!(log(&f), ["send Remember the first decision"]);
    Ok(())
}

#[tokio::test]
async fn selected_mcp_instructions_and_callbacks_follow_the_same_profile() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for interactive in [false, true] {
        let mut f = Fixture::new()?;
        let path = f.dir.path().join("studio.toml");
        let command = f.dir.path().join("local-tool");
        fs::write(&command, "#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(&command, fs::Permissions::from_mode(0o700))?;
        let mut profile = fs::read_to_string(&path)?;
        if !interactive {
            profile = profile.replace("ask_for_permissions=true", "");
        }
        fs::write(
            &path,
            format!(
                "{profile}\n[[extensions.mcp]]\nname='local'\ncommand='{}'\ntools=['check']\n",
                command.display()
            ),
        )?;
        f.project = Project::load(&path)?;
        f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
        let profile = f.project.profile.as_ref().unwrap();
        let selection =
            crate::extensions::discover(&profile.root, Provider::Codex, &profile.extensions)?
                .pop()
                .unwrap()
                .selection
                .unwrap();
        peer(
            &f,
            r#"
full="ask_for_permissions=true" not in (root/"studio.toml").read_text()
session(True, full=full, mcp=True)
reply("mcpServerStatus/list",data=[dict(name="local", runtimeStatus="connected", tools=dict(check=dict(name="check")))])
text=start("Check the dialog", full=full, mcp=True)
assert text.endswith("One call is authorized." if full else "One call is available with explicit approval."),text
send(id="check",method="mcpServer/elicitation/request",params=dict(threadId="main",turnId="first",serverName="local",
    mode="form",requestedSchema=dict(type="object",properties={}),_meta=dict(codex_approval_kind="mcp_tool_call",tool_name="check")))
assert read()==dict(id="check",result=dict(action="accept",content={},_meta=None))
mark("authorized")
answer("Verified")
"#,
        );
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            send(
                &tx,
                Action::WithExtension(Box::new((
                    Action::Chat(Provider::Codex, "Check the dialog".into()),
                    selection,
                ))),
            );
            let panel = wait(&rx, |p| p.approval.is_some() || p.phase == Phase::Ready).await;
            assert_eq!(panel.approval.is_some(), interactive);
            if let Some((id, _)) = panel.approval {
                send(&tx, Action::Decide(id, true));
                ready(&rx).await;
            }
            tx.send(Request::Quit).unwrap();
        });
        assert_eq!(log(&f), ["send Check the dialog", "authorized"]);
    }
    Ok(())
}

fn selected_skill() -> Result<(Fixture, crate::extensions::Selection, PathBuf, String)> {
    let mut f = Fixture::new()?;
    let path = f.dir.path().join("studio.toml");
    let clean = fs::read_to_string(&path)?;
    let skill = f.dir.path().join("notes/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap())?;
    fs::write(
        &skill,
        "---\nname: notes\ndescription: Check\n---\nRead only",
    )?;
    fs::write(
        &path,
        format!("{clean}\n[extensions]\nskills=[\"{}\"]\n", skill.display()),
    )?;
    f.project = Project::load(&path)?;
    f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    let profile = f.project.profile.as_ref().unwrap();
    let mut found =
        crate::extensions::discover(&profile.root, Provider::Codex, &profile.extensions)?;
    let selected = found.pop().unwrap().selection.unwrap();
    Ok((f, selected, path, clean))
}

#[tokio::test]
async fn revoking_a_selected_extension_in_the_profile_blocks_even_the_first_send() -> Result<()> {
    let (f, selected, path, clean) = selected_skill()?;
    let (mut worker, tx, rx) = f.start()?;
    fs::write(
        f.dir.path().join("peer.py"),
        "from pathlib import Path\nPath('unexpected-provider').touch()\n",
    )?;
    fs::write(&path, clean)?;
    tokio::join!(worker.run(), async {
        send(
            &tx,
            Action::WithExtension(Box::new((
                Action::Chat(Provider::Codex, "Check notes".into()),
                selected,
            ))),
        );
        let p = wait(&rx, |p| p.phase == Phase::Failed || p.problem).await;
        assert!(p.status.contains("trusted profile changed"), "{}", p.status);
        assert!(!p.uncertain && !p.scheduled);
        tx.send(Request::Quit).unwrap();
    });
    assert!(!f.dir.path().join("repo/unexpected-provider").exists());
    Ok(())
}

#[tokio::test]
async fn a_thread_allocated_before_failed_delivery_is_not_a_resumable_rollout() -> Result<()> {
    let (mut f, selected, path, clean) = selected_skill()?;
    // The client allocated a thread, but the verified profile disappeared
    // before the delivery barrier. It never received a billable message.
    peer(
        &f,
        r#"
request=read("skills/extraRoots/set")
skill=str(Path(request["params"]["extraRoots"][0])/"SKILL.md")
send(id=request["id"],result={})
reply("skills/list",data=[dict(cwd=os.getcwd(),skills=[dict(name="notes",path=skill,enabled=True,scope="user")],errors=[])])
(root/"studio.toml").write_text("revoked")
session(True)
if sys.stdin.readline(): mark("unexpected send")
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            send(
                &tx,
                Action::WithExtension(Box::new((
                    Action::Chat(Provider::Codex, "Remember the first decision".into()),
                    selected,
                ))),
            );
            let p = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(p.status.contains("trusted profile changed"), "{}", p.status);
            assert!(p.can_resume && !p.can_compact && !p.uncertain && p.unknown_owner.is_none());
            tx.send(Request::Quit).unwrap();
        });
    }
    assert!(log(&f).is_empty());
    let slug = f.project.items[1].slug.clone();
    fs::write(&path, clean)?;
    f.project = Project::load(&path)?;
    f.project.push_chat(slug)?;
    peer(&f, START);
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            let p = wait(&rx, |p| p.can_resume).await;
            assert!(!p.can_compact && !p.uncertain);
            assert!(log(&f).is_empty());
            send(&tx, Action::Resume(String::new()));
            assert!(ready(&rx).await.can_compact);
            tx.send(Request::Quit).unwrap();
        });
    }
    assert_eq!(log(&f), ["send Remember the first decision"]);
    Ok(())
}

#[tokio::test]
async fn default_profile_grants_coding_permissions_and_preserves_automatic_compaction() -> Result<()>
{
    let mut f = Fixture::new()?;
    let profile = f.dir.path().join("studio.toml");
    fs::write(
        &profile,
        fs::read_to_string(&profile)?.replace("ask_for_permissions=true", ""),
    )?;
    f.project = Project::load(&profile)?;
    f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    peer(
        &f,
        r#"
session(True,full=True)
start("Remember the first decision",full=True)
child("writer")
for who,turn in [("main","first"),("writer","task")]:
    msg=dict(method="item/commandExecution/requestApproval",id=who,
        params=dict(threadId=who,turnId=turn,itemId="cmd",cwd=os.getcwd(),command="test "+"x"*1800))
    for _ in range(2): send(**msg)
    assert read()==dict(id=who,result=dict(decision="accept"))
    mark("allowed "+who)
done("writer","task")
item("answer","agentMessage",text="Original answer",phase="final_answer")
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=28000),last=dict(totalTokens=28000),modelContextWindow=32000))
for _ in range(2): item("summary","contextCompaction",status="completed")
event("thread/compacted")
event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(totalTokens=29000),last=dict(totalTokens=2000),modelContextWindow=32000))
done()
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            send(
                &tx,
                Action::Chat(Provider::Codex, "Remember the first decision".into()),
            );
            let end = wait(&rx, |p| {
                assert!(p.tickets.is_empty());
                p.phase == Phase::Ready
            })
            .await;
            assert_eq!(end.metrics.unwrap().total.compactions, Some(1));
            assert_eq!(
                end.timeline
                    .iter()
                    .filter(|row| row.kind == "compaction")
                    .count(),
                1
            );
            tx.send(Request::Quit).unwrap();
        });
    }
    peer(
        &f,
        r#"
session(full=True)
start("Continue from the summary",full=True)
answer("Second answer",30000)
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let reopened = ready(&rx).await;
        assert_eq!(reopened.metrics.unwrap().total.compactions, Some(1));
        assert!(
            reopened
                .timeline
                .iter()
                .any(|row| row.text == "Original answer")
        );
        assert_eq!(log(&f).len(), 3);
        send(&tx, Action::Resume("Continue from the summary".into()));
        let panel = ready(&rx).await;
        assert!(panel.tickets.is_empty() && !panel.uncertain);
        assert_eq!(panel.metrics.unwrap().total.compactions, Some(1));
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "allowed main",
            "allowed writer",
            "send Continue from the summary"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn full_context_can_be_compacted_after_an_idle_check_without_replaying_the_message()
-> Result<()> {
    let f = fixture()?;
    peer(
        &f,
        r#"
session(True)
start("Remember the first decision")
done(status="failed",error=dict(codexErrorInfo="contextWindowExceeded",message="sensitive data"))
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            send(
                &tx,
                Action::Chat(Provider::Codex, "Remember the first decision".into()),
            );
            let end = wait(&rx, |p| p.phase == Phase::Failed).await;
            assert!(
                end.uncertain
                    && end.can_compact
                    && end.status.contains("context is full")
                    && !end.status.contains("sensitive"),
                "{}",
                end.status
            );
            tx.send(Request::Quit).unwrap();
        });
    }
    // A provider with an unfinished turn must refuse compaction.
    peer(
        &f,
        r#"
session()
reply("thread/turns/list",data=[dict(id="first",status="inProgress",items=[])])
mark("unsettled")
if sys.stdin.readline(): mark("unexpected send")
"#,
    );
    {
        let (mut worker, tx, rx) = f.start()?;
        tokio::join!(worker.run(), async {
            assert!(wait(&rx, |p| p.phase == Phase::Failed).await.can_compact);
            send(&tx, Action::Compact);
            let refused = wait(&rx, |p| {
                p.phase == Phase::Failed && p.status.contains("unsettled")
            })
            .await;
            assert!(refused.uncertain && refused.can_compact);
            tx.send(Request::Quit).unwrap();
        });
    }
    peer(
        &f,
        r#"
session()
old=(root/"dispatch").read_text()
r=read("thread/turns/list")
assert r["params"]["threadId"]=="main" and r["params"]["itemsView"]=="full"
mark("checked")
send(id=r["id"],result=dict(data=[dict(id="first",status="failed",items=[dict(type="userMessage",clientId=old)])]))
r=read("thread/compact/start")
assert r["params"]==dict(threadId="main")
mark("compact")
send(id=r["id"],result={})
send(method="turn/started",params=dict(threadId="main",turn=dict(id="summary")))
item("shorten","contextCompaction",turn="summary",status="completed")
done(turn="summary")
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        assert!(wait(&rx, |p| p.phase == Phase::Failed).await.can_compact);
        send(&tx, Action::Compact);
        let end = ready(&rx).await;
        assert!(end.uncertain && !end.scheduled && end.pending.is_none());
        assert_eq!(end.metrics.unwrap().total.compactions, Some(1));
        send(&tx, Action::Resume(String::new()));
        assert!(wait(&rx, |p| p.problem).await.status.contains("uncertain"));
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(
        log(&f),
        [
            "send Remember the first decision",
            "unsettled",
            "checked",
            "compact"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn continuous_checklist_advances_on_evidence_without_usage_or_manual_resume() -> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        r#"
session()
n=len((root/"effects").read_text().splitlines())
assert 1<=n<=34
start("milestone "+str(n)+":")
item("msg","agentMessage",text="MARK_EVIDENCE: verified section "+str(n),phase="final_answer")
done()
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        ready(&rx).await;
        let mut outline = "Check all pages".to_owned();
        for n in 1..=34 {
            outline.push_str(&format!("\nTest section {n}"));
        }
        send(
            &tx,
            Action::Goal(
                None,
                Edit::Create {
                    outline,
                    max_turns: 0,
                    token_budget: 0,
                    native: false,
                },
            ),
        );
        let g = wait(&rx, |p| p.goal.is_some()).await.goal.unwrap();
        send(&tx, Action::Goal(Some(g.id), Edit::Run));
        let g = ready(&rx).await.goal.unwrap();
        assert_eq!(g.state, State::Complete);
        assert_eq!(g.turns, 34);
        assert!(g.milestones.iter().all(|m| m.reported && !m.checked));
        tx.send(Request::Quit).unwrap();
    });
    assert_eq!(log(&f).len(), 35);
    Ok(())
}

#[tokio::test]
async fn native_goal_delivers_live_steering_then_one_combined_followup_after_completion()
-> Result<()> {
    let f = fixture()?;
    seed(&f).await?;
    peer(
        &f,
        &format!(
            "{NATIVE}\n{}",
            r#"
if not state.exists():
    g=activate()
    r=read("turn/steer")
    p=r["params"]
    assert p["threadId"]=="main" and p["expectedTurnId"]=="first"
    assert p["input"][0]["text"]=="Review focus now"
    mark("steered")
    send(id=r["id"],result=dict(turnId="first"))
    g=dict(g,status="complete",tokensUsed=321,timeUsedSeconds=2)
    save(g)
    event("thread/goal/updated",goal=g)
    item("verified","agentMessage",phase="final_answer",text="Verified focus")
    done()
else:
    assert json.loads(state.read_text())["status"]=="complete"
    session()
    content=start("Report results")
    assert "Report results\n\nInclude screenshots" in content
    answer("Follow-up complete")
"#
        ),
    );
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        ready(&rx).await;
        let id = goal(&tx, &rx, true, 3).await;
        send(&tx, Action::Goal(Some(id), Edit::Run));
        let p = wait(&rx, |p| p.goal_running && p.can_steer && p.can_queue).await;
        send(&tx, Action::Enqueue("Report results".into()));
        wait(&rx, |p| p.scheduled && p.can_steer).await;
        send(&tx, Action::Enqueue("Include screenshots".into()));
        wait(&rx, |p| {
            p.pending.as_deref() == Some("Report results\n\nInclude screenshots")
        })
        .await;
        send(
            &tx,
            Action::SteerGoal {
                turn: p.goal_turn.unwrap(),
                text: "Review focus now".into(),
            },
        );
        let panel = wait(&rx, |p| {
            p.phase == Phase::Ready
                && p.timeline
                    .iter()
                    .any(|e| e.text.contains("Follow-up complete"))
        })
        .await;
        assert!(panel.pending.is_none() && !panel.scheduled);
        assert_eq!(panel.goal.unwrap().state, State::Complete);
        assert_eq!(
            log(&f),
            [
                "send Remember the first decision",
                "activate",
                "steered",
                "send Report results"
            ]
        );
        tx.send(Request::Quit).unwrap();
    });
    Ok(())
}
