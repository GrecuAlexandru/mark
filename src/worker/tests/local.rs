//! Exercise the full worker and protocol around an intentionally dirty local
//! checkout. The peer is offline. Its child processes and Git edits are real.
use super::*;

#[cfg(feature = "ui-tests")]
mod pressure;
mod recovery;
use crate::{
    checkout::Scope,
    engine::{
        changes::{Query, Response},
        goals::{Edit, State},
    },
    flow::Action,
};

const LOCAL: &str = r#"
from pathlib import Path
import json,os,sys,subprocess
root=Path(__file__).parent
assert Path.cwd()==root/"repo"
def mark(data):
    with (root/"effects").open("a") as out: print(data,file=out,flush=True)
def read(method=None):
    value=json.loads(input())
    if method: assert value["method"]==method,(value,method)
    return value
def send(**msg): print(json.dumps(msg),flush=True)
def reply(method,**result):
    r=read(method); send(id=r["id"],result=result); return r
def event(method,thread="main",turn="first",**data):
    if turn: data["turnId"]=turn
    send(method=method,params=dict(threadId=thread,**data))
def item(id,kind,thread="main",turn="first",**data):
    event("item/completed",thread,turn,item=dict(id=id,type=kind,**data))
def done(thread="main",turn="first",status="completed",**data):
    send(method="turn/completed",params=dict(threadId=thread,turn=dict(id=turn,status=status,**data)))
def child(id, parent="main"):
    spawn=dict(parent_thread_id=parent,agent_nickname="Sam",depth=1 if parent=="main" else 2)
    send(method="thread/started",params=dict(thread=dict(id=id,source=dict(subagent=dict(thread_spawn=spawn)),
        cwd=os.getcwd(),modelProvider="openai")))
    send(method="turn/started",params=dict(threadId=id,turn=dict(id="task",rootTurnId="first")))
def hello():
    reply("initialize",userAgent="mark-offline")
    read("initialized")
    reply("account/read",account=dict(type="chatgpt",email="offline@example.invalid",planType="plus"))
    reply("model/list",data=[dict(model="fixture",supportedReasoningEfforts=[dict(reasoningEffort="high")],inputModalities=["image"])])
def session(first=False,full=False,mcp=False):
    r=read("thread/start" if first else "thread/resume")
    assert r["params"]["cwd"]==os.getcwd()
    if not first: assert r["params"]["threadId"]=="main" and r["params"]["excludeTurns"] is True
    policy="never" if full and not mcp else "on-request"
    assert r["params"]["approvalPolicy"]==policy
    assert r["params"]["sandbox"]==("danger-full-access" if full else "workspace-write")
    assert r["params"]["config"]["model_post_turn_compact_threshold_percent"]==80
    sandbox=dict(type="dangerFullAccess") if full else dict(type="workspaceWrite",writableRoots=[],
        networkAccess=False,excludeSlashTmp=True,excludeTmpdirEnvVar=True)
    send(id=r["id"],result=dict(thread=dict(id="main",cwd=os.getcwd(),modelProvider="openai",status=dict(type="idle")),
        sandbox=sandbox,model="fixture",modelProvider="openai",reasoningEffort="high",cwd=os.getcwd(),
        approvalPolicy=policy,approvalsReviewer="user"))
def start(message,full=False,mcp=False):
    r=read()
    if r.get("method")=="thread/turns/list":
        old=(root/"dispatch").read_text()
        assert r["params"]["itemsView"]=="full"
        send(id=r["id"],result=dict(data=[dict(id="first",status="interrupted",items=[
            dict(type="userMessage",clientId=old,content=[]),dict(type="commandExecution",command="DONT-RERUN")])]))
        mark("reconciled")
        r=read()
    assert r["method"]=="turn/start",r
    p=r["params"]
    assert p["threadId"]=="main" and message in p["input"][0]["text"]
    assert p["cwd"]==os.getcwd()
    assert p["approvalPolicy"]==("never" if full and not mcp else "on-request")
    assert p["sandboxPolicy"]["type"]==("dangerFullAccess" if full else "workspaceWrite")
    dispatch=root/"dispatch"
    if dispatch.exists(): assert dispatch.read_text()!=p["clientUserMessageId"]
    dispatch.write_text(p["clientUserMessageId"])
    mark("send "+message)
    send(id=r["id"],result=dict(turn=dict(id="first")))
    return p["input"][0]["text"]
def answer(message,total=1000):
    for _ in range(2):
        event("thread/tokenUsage/updated",tokenUsage=dict(total=dict(inputTokens=total-100,outputTokens=100,totalTokens=total),
            last=dict(totalTokens=400),modelContextWindow=32000))
        item("msg","agentMessage",text=message,phase="final_answer")
    done()
hello()
"#;

const CHILDREN: &str = r#"
session(True)
start("Delegate both edits")
assert Path("owner.txt").read_text()=="private"
for who in ["left","right"]:
    item("spawn-"+who,"collabAgentToolCall",senderThreadId="main",receiverThreadIds=[who],
        tool="spawnAgent",prompt="Edit "+who,status="completed",agentsStates={who:{"status":"running"}})
    child(who)
child("nested","right")
for who in ["left","right"]:
    send(method="item/commandExecution/requestApproval",id=who,
        params=dict(threadId=who,turnId="task",itemId="cmd",cwd=os.getcwd(),command="check "+who))
for who in ["left","right"]:
    assert read()==dict(id=who,result=dict(decision="accept"))
    mark("approved "+who)
for who,previous in [("left","owner"),("right","old")]:
    path=who+".txt"
    assert Path(path).read_text()==previous+"\n"
    subprocess.run([sys.executable,"-I","-c","from pathlib import Path; import sys; Path(sys.argv[1]).write_text(sys.argv[2]+'\\n')",path,who],check=True)
    mark("edit "+who)
    item("cmd","commandExecution",who,"task",command="check "+who,status="completed",exitCode=0,aggregatedOutput=who+" checked")
    for _ in range(2):
        item("edit","fileChange",who,"task",status="completed",changes=[
            dict(path=path,kind=dict(type="update"),diff="@@ -1 +1 @@\n-"+previous+"\n+"+who+"\n")])
        item("answer","agentMessage",who,"task",text=who+" complete")
item("cmd","commandExecution","nested","task",command="false",status="failed",exitCode=1,aggregatedOutput="fixture failure")
done("nested","task","failed",error=dict(message="nested check failed"))
done("right","task")
done("left","task")
event("item/agentMessage/delta","right","task",itemId="late",delta="STALE")
proc=subprocess.Popen(["sleep","120"],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
(root/"descendant").write_text(str(proc.pid))
item("msg","agentMessage",text="Two edits on disk")
r=read("turn/steer")
assert r["params"]["expectedTurnId"]=="first" and r["params"]["threadId"]=="main"
assert r["params"]["input"][0]["text"]=="Review now"
mark("steer")
send(id=r["id"],result=dict(turnId="first"))
r=read("turn/interrupt")
assert r["params"]==dict(threadId="main",turnId="first")
mark("interrupt")
"#;

fn peer(f: &Fixture, script: &str) {
    fs::write(f.dir.path().join("peer.py"), format!("{LOCAL}\n{script}")).unwrap();
}

fn log(f: &Fixture) -> Vec<String> {
    fs::read_to_string(f.dir.path().join("effects"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn create(native: bool, turns: u32) -> Action {
    Action::Goal(
        None,
        Edit::Create {
            outline:
                "Verify keyboard support\nExercise the control\nCheck the result\nRecord evidence"
                    .into(),
            max_turns: turns,
            token_budget: 25000,
            native,
        },
    )
}

async fn changes(tx: &Handle, rx: &Events, query: Query) -> Result<Response, String> {
    let id = Uuid::new_v4();
    tx.send(Request::Checkout(0, id, query)).unwrap();
    loop {
        if let Event::Checkout(token, result) = next(rx).await
            && token == id
        {
            return result;
        }
    }
}

async fn gone(pid: &str) {
    for _ in 0..50 {
        if fs::read_to_string(format!("/proc/{pid}/status"))
            .map_or(true, |s| s.contains("State:\tZ"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("Provider descendant {pid} survived cancellation");
}

#[tokio::test]
async fn dirty_checkout_goal_delegation_interrupt_reopen_review_and_browser() -> Result<()> {
    let f = Fixture::new()?;
    let root = f.dir.path().join("repo");
    fs::write(root.join("owner.txt"), "private")?;
    fs::write(root.join("left.txt"), "stage\n")?;
    fs::write(root.join("right.txt"), "old\n")?;
    git_text(&root, &["add", "left.txt", "right.txt"])?;
    fs::write(root.join("left.txt"), "owner\n")?;
    let index = git_text(&root, &["ls-files", "--stage"])?;
    peer(&f, CHILDREN);
    let goal;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            let action = |a| tx.send(Request::Flow(0, a)).unwrap();
            action(create(false, 2));
            let saved = until(&rx, |p| p.goal.is_some()).await;
            let id = saved.goal.unwrap().id;
            assert!(log(&f).is_empty());
            action(Action::Create(
                Provider::Codex,
                "Delegate both edits".into(),
            ));
            let waiting = until(&rx, |p| p.approval.is_some() && p.tickets.len() == 2).await;
            assert_eq!(waiting.participants.len(), 3);
            let one = waiting.approval.unwrap().0;
            action(Action::Decide(one.clone(), true));
            let two = until(&rx, |p| {
                p.approval.as_ref().is_some_and(|(key, _)| key != &one)
            })
            .await
            .approval
            .unwrap()
            .0;
            action(Action::Decide(one, true));
            action(Action::Decide(two, true));
            let progress = until(&rx, |p| {
                p.can_steer && p.timeline.iter().any(|l| l.text == "Two edits on disk")
            })
            .await;
            assert_eq!(fs::read_to_string(root.join("left.txt")).unwrap(), "left\n");
            assert_eq!(
                fs::read_to_string(root.join("right.txt")).unwrap(),
                "right\n"
            );
            assert_eq!(
                progress
                    .timeline
                    .iter()
                    .filter(|l| l.text == "left complete")
                    .count(),
                1
            );
            let people = &progress.participants;
            let nested = people.iter().find(|p| !p.parent.is_empty()).unwrap();
            assert!(people.iter().any(|p| p.id == nested.parent));
            assert!(
                progress
                    .timeline
                    .iter()
                    .any(|l| l.actor == nested.id && l.text.contains("fixture failure"))
            );
            assert!(!progress.timeline.iter().any(|l| l.text.contains("STALE")));
            action(Action::Steer("Review now".into()));
            until(&rx, |p| p.status.contains("Steering delivered")).await;
            action(Action::Stop);
            let paused = phase(&rx, Phase::Paused).await;
            assert!(paused.approval.is_none() && paused.tickets.is_empty());
            assert!(paused.participants.iter().all(|p| p.target.is_none()));
            gone(&fs::read_to_string(f.dir.path().join("descendant")).unwrap()).await;
            let Response::Overview(view) = changes(&tx, &rx, Query::Overview).await.unwrap() else {
                panic!()
            };
            assert!(
                view.files.iter().any(|v| v.path == "left.txt"
                    && v.staged
                    && v.unstaged
                    && v.since_turn
                    && v.agent.is_some()),
                "{view:?}"
            );
            let Response::Diff(diff) =
                changes(&tx, &rx, Query::Diff("left.txt".into(), Scope::Turn))
                    .await
                    .unwrap()
            else {
                panic!()
            };
            assert!(
                diff.text.contains("-owner") && diff.undo.is_some(),
                "{diff:?}"
            );
            tx.send(Request::Quit).unwrap();
            id
        };
        goal = tokio::join!(worker.run(), run).1;
    }
    assert_eq!(
        log(&f),
        [
            "send Delegate both edits",
            "approved left",
            "approved right",
            "edit left",
            "edit right",
            "steer",
            "interrupt"
        ]
    );
    peer(
        &f,
        r#"
session()
start("Recover explicitly")
assert Path("owner.txt").read_text()=="private"
assert Path("left.txt").read_text()=="left\n"
assert Path("right.txt").read_text()=="right\n"
Path("right.txt").write_text("revised\n")
item("edit","fileChange",status="completed",changes=[dict(path="right.txt",kind=dict(type="update"),diff="@@ -1 +1 @@\n-right\n+revised\n")])
toggle=Path("toggle.html")
toggle.write_text(toggle.read_text().replace("Before","After"))
answer("Recovered once")
"#,
    );
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let action = |a| tx.send(Request::Flow(0, a)).unwrap();
        let recovered = phase(&rx, Phase::Paused).await;
        assert_eq!(recovered.goal.unwrap().id, goal);
        assert!(
            recovered.can_resume
                && recovered.participants.len() == 3
                && recovered.participants.iter().all(|p| p.target.is_none())
        );
        assert_eq!(log(&f).len(), 7);
        action(Action::Resume("Recover explicitly".into()));
        let result = phase(&rx, Phase::Ready).await;
        assert!(result.timeline.iter().any(|l| l.text == "Recovered once"));
        assert_eq!(log(&f).iter().filter(|e| e.starts_with("send ")).count(), 2);
        let Response::Diff(preview) =
            changes(&tx, &rx, Query::Diff("right.txt".into(), Scope::Turn))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert!(preview.text.contains("+revised"), "{preview:?}");
        let undo = preview.undo.expect("no verified edit");
        assert!(matches!(
            changes(&tx, &rx, Query::Confirm(undo.clone())).await,
            Ok(Response::Restored)
        ));
        assert!(changes(&tx, &rx, Query::Confirm(undo)).await.is_err());
        assert_eq!(
            fs::read_to_string(root.join("right.txt")).unwrap(),
            "right\n"
        );
        assert_eq!(fs::read_to_string(root.join("left.txt")).unwrap(), "left\n");
        assert_eq!(
            fs::read_to_string(root.join("owner.txt")).unwrap(),
            "private"
        );
        assert_eq!(git_text(&root, &["ls-files", "--stage"]).unwrap(), index);
        action(Action::Freeze);
        let saved = until(&rx, |p| p.phase == Phase::Ready && p.revisions.len() == 2).await;
        let revision = saved.revisions[1].id.clone();
        action(Action::Visual(revision.clone()));
        let check = until(&rx, |p| p.visual.is_some()).await;
        let report = check.visual.unwrap();
        report.verify(&report.ids).unwrap();
        assert_eq!(report.ids[1], revision);
        assert!(!report.historical() && !check.revisions[1].reviewed);
        assert!(
            check
                .timeline
                .iter()
                .any(|l| l.kind == "visual" && l.key.ends_with(&report.key()))
        );
        action(Action::Goal(
            Some(goal.clone()),
            Edit::Evidence("Checked both browser sizes".into()),
        ));
        until(&rx, |p| {
            p.goal.as_ref().is_some_and(|g| !g.evidence.is_empty())
        })
        .await;
        action(Action::Goal(Some(goal.clone()), Edit::Complete));
        until(&rx, |p| {
            p.goal.as_ref().is_some_and(|g| g.state == State::Complete)
        })
        .await;
        // An open viewer should turn historical without another explicit
        // read when an editor writes outside Mark.
        tx.send(Request::History(0)).unwrap();
        let first_view = Uuid::new_v4();
        tx.send(Request::Evidence(0, report.key(), first_view))
            .unwrap();
        loop {
            if let Event::Evidence(id, view) = next(&rx).await
                && id == first_view
            {
                assert!(!view.unwrap().historical());
                break;
            }
        }
        fs::write(root.join("owner.txt"), "changed outside Mark").unwrap();
        timeout(
            Duration::from_secs(8),
            until(&rx, |p| p.visual.as_ref().is_some_and(|r| r.historical())),
        )
        .await
        .expect("The open visual report was not invalidated");
        let token = Uuid::new_v4();
        tx.send(Request::Evidence(0, report.key(), token)).unwrap();
        loop {
            if let Event::Evidence(id, res) = next(&rx).await
                && id == token
            {
                assert!(res.unwrap().historical());
                break;
            }
        }
        action(Action::AnalyzeVisual(revision, Provider::Codex));
        until(&rx, |p| p.status.contains("Run the visual agent first")).await;
        assert_eq!(log(&f).iter().filter(|e| e.starts_with("send ")).count(), 2);
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    Ok(())
}
