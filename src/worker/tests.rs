//! Exercise the real protocol reader, Chromium, file journal, checks, and
//! restart logic together without contacting a model or loading a real project.
use super::*;
use crate::{flow::Phase, harness::Provider, project::git_text};
use std::fs;

const PEER: &str = r#"
import os, json
from pathlib import Path
def read():return json.loads(input())
def send(**msg):print(json.dumps(msg),flush=True)
def reply(**data):send(id=read()["id"],result=data)
reply(userAgent="fixture")
assert read()["method"]=="initialized"
reply(account=dict(type="chatgpt",email="project-test@example.invalid"))
reply(data=[dict(model="fixture",supportedReasoningEfforts=[dict(reasoningEffort="high")],inputModalities=["image"])])
request=read()
sandbox=dict(type="workspaceWrite",writableRoots=[],networkAccess=False,excludeSlashTmp=True,excludeTmpdirEnvVar=True)
send(id=request["id"],result=dict(thread=dict(id="local-test"),sandbox=sandbox,model="fixture",modelProvider="openai",reasoningEffort="high",cwd=os.getcwd(),approvalPolicy="on-request",approvalsReviewer="user"))
p=read()["params"]
assert p["threadId"]=="local-test" and "Try keyboard" in p["input"][0]["text"]
send(id=31,result=dict(turn=dict(id="t")))
if request["method"]=="thread/start":
    send(id="consent",method="item/commandExecution/requestApproval",params=dict(threadId="local-test",turnId="t",command="test fixture",cwd=os.getcwd()))
    msg=read()
    assert msg["id"]=="consent" and msg["result"]["decision"]=="accept"
    f=Path("toggle.html")
    f.write_text(f.read_text().replace("Before","After"))
else:
    assert request["method"]=="thread/resume"
    assert request["params"]["threadId"]=="local-test"
    assert p["input"][1]["url"].startswith("data:image/png;base64,")
    assert "After switching sides" in p["input"][0]["text"]
factor=1 if request["method"]=="thread/start" else 2
if factor==2:
    send(method="item/completed",params=dict(threadId="local-test",turnId="t",item=dict(type="contextCompaction",id="compact",status="completed")))
for _ in range(2):
    send(method="thread/tokenUsage/updated",params=dict(threadId="local-test",turnId="t",tokenUsage=dict(total=dict(inputTokens=factor*1000,cachedInputTokens=500*factor,outputTokens=80*factor,totalTokens=1080*factor),last=dict(totalTokens=950),modelContextWindow=32000)))
send(method="item/agentMessage/delta",params=dict(threadId="local-test",turnId="t",delta="Draft tested"))
send(method="turn/completed",params=dict(threadId="local-test",turn=dict(id="t",status="completed")))
"#;

const PROBE: &str = r##"
import assert from "node:assert/strict";
export default async function({page,frames}) {
  assert.equal(await page.locator(".logo svg title").textContent(), "Mark");
  assert.equal(await frames[0].locator("button").innerText(), "Before");
  assert.equal(await frames[1].locator("button").innerText(), "After");
  await frames[1].locator("button").press("Enter");
  assert.equal(await frames[1].locator("output").innerText(), "1");
  assert.equal(await frames[0].locator("output").innerText(), "0");
  await page.locator("#swap").click();
  if (await page.locator("#attach").getAttribute("aria-pressed") === "true") {
    assert.equal(await page.locator("#attach").innerText(), "Detach view");
    await page.locator("#attach").click();
    await page.locator("#attach[aria-pressed=false]").waitFor({timeout:4000});
  }
  await page.locator("#attach").click();
  await page.locator("#attach[aria-pressed=true]").waitFor({timeout:4000});
  assert.equal((await page.evaluate(() => window.markConfig())).attached, true);
}
"##;

struct Fixture {
    dir: tempfile::TempDir,
    project: Project,
}
impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("repo");
        fs::create_dir(&root)?;
        crate::tests::init(&root)?;
        fs::write(
            root.join("toggle.html"),
            r#"<!doctype html><h1>Toggle</h1><button onclick='document.querySelector("output").value++'>Before</button><output>0</output>"#,
        )?;
        git_text(&root, &["add", "toggle.html"])?;
        git_text(
            &root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "HTML",
            ],
        )?;
        let profile = dir.path().join("studio.toml");
        fs::write(
            &profile,
            format!(
                r#"
name="Studio"
root="{}"
inventory="catalog.json"
preview="/{{slug}}.html"
standalone_html=true
initial="toggle"
heading="h1"
ready="button"
[agents]
ask_for_permissions=true
codex_model="fixture"
[checks]
focused=[["grep","-q","After","{{slug}}.html"]]
full=[["grep","-q","After","toggle.html"]]
"#,
                root.display()
            ),
        )?;
        fs::write(dir.path().join("peer.py"), PEER)?;
        fs::write(dir.path().join("probe.mjs"), PROBE)?;
        Ok(Self {
            dir,
            project: Project::load(&profile)?,
        })
    }
    fn start(&self) -> Result<(Worker, Handle, Events)> {
        let (tx, requests) = unbounded_channel();
        let (events, rx) = async_channel::unbounded();
        let project = self.project.clone();
        let mut engine = Engine::at(
            project.clone(),
            tx.clone(),
            events.clone(),
            self.dir.path().join("state"),
        )?;
        engine.fixture = Some(self.dir.path().join("peer.py"));
        Ok((
            Worker {
                logins: Default::default(),
                project,
                engine: Some(engine),
                reviewing: false,
                journal: Journal::open("test".into(), true)?,
                requests,
                events,
                smoke: true,
                probe: Some(self.dir.path().join("probe.mjs")),
                pending: HashMap::new(),
                replies: HashMap::new(),
                unseen: HashMap::new(),
                goal_drafts: HashMap::new(),
                flush_at: None,
            },
            tx,
            rx,
        ))
    }
    fn original(&self) -> PathBuf {
        self.dir.path().join("repo/toggle.html")
    }
}
async fn next(rx: &Events) -> Event {
    let event = timeout(Duration::from_secs(30), rx.recv())
        .await
        .expect("Missing event")
        .unwrap();
    if let Event::Failed(s) | Event::SaveFailed(s) = &event {
        panic!("{s}")
    }
    event
}
async fn until(rx: &Events, accept: impl Fn(&Panel) -> bool) -> Panel {
    loop {
        if let Event::Flow(0, p) = next(rx).await {
            if accept(&p) {
                return *p;
            }
            assert!(!matches!(p.phase, Phase::Conflict | Phase::Failed), "{p:?}");
        }
    }
}
async fn phase(rx: &Events, expected: Phase) -> Panel {
    until(rx, |p| p.phase == expected).await
}

#[tokio::test]
async fn one_writer_per_project_and_immediate_reopen() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.start()?;
    assert!(f.start().is_err());
    drop(first);
    let _next = f.start()?;
    Ok(())
}

#[tokio::test]
async fn local_review_resume_checks_restart_and_archive() -> Result<()> {
    let f = Fixture::new()?;
    let original = f.original();
    let before = fs::read(&original)?;
    let index = original.parent().unwrap().join(".git/index");
    let staged = fs::read(&index)?;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            let action = |a| tx.send(Request::Flow(0, a)).unwrap();
            action(Action::Create(Provider::Codex, "Try keyboard".into()));
            let p = until(&rx, |p| p.approval.is_some()).await;
            let key = p.approval.unwrap().0;
            action(Action::Decide("expired".into(), true));
            action(Action::Decide(key, true));
            let p = phase(&rx, Phase::Ready).await;
            assert_eq!(p.text, "Draft tested");
            assert!(p.can_resume);
            let metrics = p.metrics.as_ref().unwrap();
            assert_eq!(metrics.total.total, Some(1080));
            assert_eq!(metrics.total.context_used, Some(950));
            assert_eq!(metrics.total.context_limit, Some(32000));
            let id = p.revisions[0].id.clone();
            assert!(!p.revisions[0].reviewed);
            action(Action::Check(id.clone()));
            until(&rx, |p| p.status.contains("Review this exact change")).await;
            let path = PathBuf::from(p.workspace.unwrap()).join("toggle.html");
            let saved = fs::read(&path).unwrap();
            fs::write(&path, "Changed after freeze").unwrap();
            let key = uuid::Uuid::new_v4();
            tx.send(Request::Diff(0, id.clone(), "toggle.html".into(), key))
                .unwrap();
            loop {
                if let Event::Diff(token, patch) = next(&rx).await {
                    assert_eq!(token, key);
                    let patch = patch.unwrap();
                    assert!(patch.contains("After") && !patch.contains("Changed after freeze"));
                    break;
                }
            }
            action(Action::Review(id.clone()));
            let mut saw_live = false;
            loop {
                match next(&rx).await {
                    Event::Live(ids) => {
                        assert_eq!(ids[1], id);
                        saw_live = true
                    }
                    Event::Stopped => break,
                    _ => {}
                }
            }
            assert!(saw_live);
            // Reopen the same revision with an unconsumed attachment. The
            // browser must let the owner detach it before sending a turn.
            let repeat = PROBE.replace(
                "  if (await page.locator",
                r##"  assert.equal(await page.locator("#attach").getAttribute("aria-pressed"), "true");
  if (await page.locator"##,
            );
            fs::write(f.dir.path().join("probe.mjs"), repeat).unwrap();
            action(Action::Review(id.clone()));
            let mut passed = false;
            loop {
                match next(&rx).await {
                    Event::Passed => passed = true,
                    Event::Stopped => break,
                    _ => {}
                }
            }
            assert!(passed);
            assert_eq!(path, original);
            assert_eq!(fs::read(&original).unwrap(), b"Changed after freeze");
            action(Action::Resume("Try to send a stale attachment".into()));
            let blocked = phase(&rx, Phase::Failed).await;
            assert!(
                blocked
                    .status
                    .contains("Local files changed after the attached view")
            );
            assert!(blocked.can_resume);
            fs::write(&path, &saved).unwrap();
            action(Action::Resume("Review the attached view".into()));
            let p = phase(&rx, Phase::Ready).await;
            assert!(p.revisions[0].reviewed && p.can_check);
            let metrics = p.metrics.as_ref().unwrap();
            assert_eq!(metrics.total.total, Some(2160));
            assert_eq!(metrics.last.total, Some(1080));
            assert_eq!(metrics.total.compactions, Some(1));
            assert_eq!(
                p.timeline.iter().filter(|l| l.kind == "compaction").count(),
                1
            );
            assert_eq!(p.revisions.len(), 1);
            // A stale saved version must never be written over a newer edit.
            fs::write(&path, "An unselected edit").unwrap();
            action(Action::Check(id.clone()));
            let blocked = phase(&rx, Phase::Failed).await;
            assert!(blocked.status.contains("Local files changed"));
            assert_eq!(fs::read(&original).unwrap(), b"An unselected edit");
            fs::write(&path, &saved).unwrap();
            action(Action::Check(id));
            let p = phase(&rx, Phase::Ready).await;
            assert!(p.status.contains("passed"), "{p:?}");
            assert!(!p.can_undo && !p.needs_check);
            assert_eq!(fs::read(&original).unwrap(), saved);
            assert_eq!(fs::read(&index).unwrap(), staged);
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let restored = phase(&rx, Phase::Ready).await;
        assert!(!restored.can_undo && restored.can_resume);
        let metrics = restored.metrics.unwrap();
        assert_eq!(metrics.total.total, Some(2160));
        assert_eq!(metrics.total.cached_input, Some(1000));
        assert_eq!(metrics.turns, 2);
        tx.send(Request::Brief(0, "Original component brief".into()))
            .unwrap();
        tx.send(Request::Pin(0, true)).unwrap();
        tx.send(Request::Reply(0, "Reply from previous review".into()))
            .unwrap();
        tx.send(Request::GoalDraft(0, "Old outline".into()))
            .unwrap();
        tx.send(Request::Flow(0, Action::New)).unwrap();
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    let restored = worker.journal.workspace(["toggle"].into_iter())?;
    assert_eq!(restored.briefs[&0], "Original component brief");
    assert!(restored.pinned.contains(&0));
    assert!(restored.replies.is_empty() && restored.goals.is_empty());
    assert_ne!(fs::read(&original)?, before);
    assert_eq!(fs::read(index)?, staged);
    Ok(())
}

#[tokio::test]
async fn unsent_replies_are_private_and_not_dispatched() -> Result<()> {
    let f = Fixture::new()?;
    let (mut worker, tx, _rx) = f.start()?;
    tx.send(Request::Reply(0, "initial".into())).unwrap();
    tx.send(Request::Reply(0, "latest".into())).unwrap();
    tx.send(Request::Quit).unwrap();
    worker.run().await;
    let stored = worker
        .journal
        .workspace(["@reply/toggle", "toggle"].into_iter())?;
    assert_eq!(stored.briefs.len(), 1);
    assert_eq!(stored.briefs[&0], "latest");
    assert!(!worker.engine.as_ref().unwrap().working());
    Ok(())
}

#[tokio::test]
async fn stop_on_close_keeps_partial_files_and_never_redispatches() -> Result<()> {
    let f = Fixture::new()?;
    let draft = {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            tx.send(Request::Flow(
                0,
                Action::Create(Provider::Codex, "Try keyboard".into()),
            ))
            .unwrap();
            let p = until(&rx, |p| p.approval.is_some()).await;
            let dir = PathBuf::from(p.workspace.unwrap());
            fs::write(dir.join("keep.txt"), "unfinished").unwrap();
            tx.send(Request::Flow(0, Action::Enqueue("Follow up".into())))
                .unwrap();
            tx.send(Request::Quit).unwrap();
            dir
        };
        tokio::join!(worker.run(), run).1
    };
    let (mut reopened, _tx, rx) = f.start()?;
    let panel = phase(&rx, Phase::Paused).await;
    assert!(panel.can_resume && panel.approval.is_none());
    assert_eq!(panel.pending.as_deref(), Some("Follow up"));
    let error = reopened
        .engine
        .as_mut()
        .unwrap()
        .action(0, Action::Continue(Provider::Claude, "review".into()), None)
        .unwrap_err();
    assert!(error.to_string().contains("queued message"));
    assert_eq!(fs::read_to_string(draft.join("keep.txt"))?, "unfinished");
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn five_local_tasks_share_one_checkout_obey_limit_and_dont_restart_after_close() -> Result<()>
{
    let mut f = Fixture::new()?;
    f.project.profile.as_mut().unwrap().agents.max_workers = 3;
    for n in 1..5 {
        let mut item = f.project.items[0].clone();
        item.slug = format!("item-{n}");
        f.project.items.push(item);
    }
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            for i in 0..5 {
                tx.send(Request::Flow(
                    i,
                    Action::Create(Provider::Codex, "Try keyboard".into()),
                ))
                .unwrap();
            }
            let mut active = HashSet::new();
            let mut waiting = HashSet::new();
            let mut paths = HashSet::new();
            while waiting.len() < 3 {
                if let Event::Flow(i, p) = next(&rx).await {
                    assert_ne!(p.phase, Phase::Failed, "{p:?}");
                    if p.phase == Phase::Running {
                        active.insert(i);
                    } else {
                        active.remove(&i);
                    }
                    assert!(active.len() <= 3);
                    if p.approval.is_some() {
                        waiting.insert(i);
                        paths.insert(p.workspace.unwrap());
                    }
                }
            }
            assert_eq!(paths.len(), 1);
            assert_eq!(
                PathBuf::from(paths.into_iter().next().unwrap()),
                f.dir.path().join("repo")
            );
            // Free one slot. A different queued request should now reach its permission.
            let first = *waiting.iter().next().unwrap();
            tx.send(Request::Flow(first, Action::Stop)).unwrap();
            while waiting.len() < 4 {
                if let Event::Flow(i, p) = next(&rx).await
                    && p.approval.is_some()
                {
                    waiting.insert(i);
                }
            }
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    let (_w, _tx, rx) = f.start()?;
    let mut restored = HashSet::new();
    for _ in 0..5 {
        let Event::Flow(i, p) = next(&rx).await else {
            panic!("missing interrupted draft")
        };
        assert_eq!(p.phase, Phase::Paused);
        assert!(p.can_resume);
        restored.insert(i);
    }
    assert_eq!(restored.len(), 5);
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn focused_and_full_check_failures_keep_all_local_edits() -> Result<()> {
    for full in [false, true] {
        let mut f = Fixture::new()?;
        let checks = &mut f.project.profile.as_mut().unwrap().checks;
        let failure = vec![vec!["/usr/bin/false".to_owned()]];
        if full {
            checks.full = failure;
        } else {
            checks.focused = failure;
        }
        let original = f.original();
        let before = fs::read_to_string(&original)?;
        let after = before.replace("Before", "After");
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            let action = |a| tx.send(Request::Flow(0, a)).unwrap();
            action(Action::Manual);
            let dir = PathBuf::from(phase(&rx, Phase::Ready).await.workspace.unwrap());
            fs::write(dir.join("toggle.html"), &after).unwrap();
            action(Action::Freeze);
            let id = phase(&rx, Phase::Ready).await.revisions[0].id.clone();
            action(Action::Review(id.clone()));
            while !matches!(next(&rx).await, Event::Stopped) {}
            action(Action::Check(id));
            let p = phase(&rx, Phase::Failed).await;
            assert!(p.status.starts_with("Checks failed") && !p.can_undo && p.can_check);
            assert_eq!(fs::read_to_string(&original).unwrap(), after);
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    Ok(())
}

const REVIEWER: &str = r#"
import json, os, sys
from pathlib import Path
def read():return json.loads(input())
def send(**msg):print(json.dumps(msg),flush=True)
msg=read()
assert msg["request"]["subtype"]=="initialize"
hello=dict(claude_code_version="2.1.358",current_permission_mode="manual",
    account=dict(subscriptionType="Claude Pro",apiProvider="firstParty",email="project-test@example.invalid"),
    models=[dict(resolvedModel="fixture",supportedEffortLevels=["high"])])
send(type="control_response",response=dict(request_id=msg["request_id"],subtype="success",response=hello))
content=read()["message"]["content"]
prompt=content[0]["text"]
assert "Independently review" in prompt and "Try keyboard" in prompt
assert "toggle.html" in prompt
f=Path("toggle.html")
assert "After" in f.read_text()
send(type="system",subtype="init",session_id="reviewer",model="fixture",cwd=os.getcwd(),permissionMode="manual")
if "--resume" in sys.argv:
    assert sys.argv[sys.argv.index("--resume")+1]=="reviewer"
    assert "Add focus" in prompt and len(content)==1
    f.write_text(f.read_text()+'<style>button:focus { outline: 2px solid teal }</style>')
    result="Added focus"
else:
    assert content[1]["source"]["media_type"]=="image/png"
    assert "After switching sides" in prompt
    result="Keep this version"
send(type="result",subtype="success",is_error=False,result=result,session_id="reviewer")
"#;

#[tokio::test]
async fn claude_reviewer_and_codex_edit_the_same_local_file() -> Result<()> {
    let mut f = Fixture::new()?;
    f.project.profile.as_mut().unwrap().agents.claude_model = "fixture".into();
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let action = |a| tx.send(Request::Flow(0, a)).unwrap();
        action(Action::Create(Provider::Codex, "Try keyboard".into()));
        let p = until(&rx, |p| p.approval.is_some()).await;
        assert!(p.can_steer);
        action(Action::Decide(p.approval.unwrap().0, true));
        let p = phase(&rx, Phase::Ready).await;
        let id = p.revisions[0].id.clone();
        action(Action::Review(id.clone()));
        while !matches!(next(&rx).await, Event::Stopped) {}
        fs::write(f.dir.path().join("peer.py"), REVIEWER).unwrap();
        action(Action::Continue(
            Provider::Claude,
            "Check the change".into(),
        ));
        let kept = phase(&rx, Phase::Ready).await;
        assert_eq!(kept.text, "Keep this version");
        assert!(kept.can_resume && !kept.can_steer);
        assert!(kept.agent.starts_with("Claude"));
        assert_eq!(kept.revisions.len(), 1);
        assert_eq!(kept.revisions[0].id, id);
        action(Action::Resume("Add focus".into()));
        let changed = phase(&rx, Phase::Ready).await;
        assert_eq!(changed.text, "Added focus");
        assert_eq!(changed.revisions.len(), 2);
        assert!(changed.revisions[0].reviewed && !changed.revisions[1].reviewed);
        assert_ne!(changed.revisions[1].id, id);
        assert!(
            fs::read_to_string(f.original())
                .unwrap()
                .contains("button:focus")
        );
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    Ok(())
}

#[tokio::test]
async fn close_while_connecting_preserves_the_request_without_sending_on_reopen() -> Result<()> {
    let f = Fixture::new()?;
    let peer = f.dir.path().join("peer.py");
    fs::write(&peer, "import time\ntime.sleep(10)\n")?;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            tx.send(Request::Flow(
                0,
                Action::Create(Provider::Codex, "Try keyboard".into()),
            ))
            .unwrap();
            let connecting = until(&rx, |p| p.status == "Connecting").await;
            assert!(!connecting.can_steer);
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    fs::write(&peer, PEER)?;
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let p = phase(&rx, Phase::Paused).await;
        assert!(p.can_resume && p.approval.is_none());
        assert!(rx.try_recv().is_err());
        tx.send(Request::Flow(0, Action::Resume(String::new())))
            .unwrap();
        let p = until(&rx, |p| p.approval.is_some()).await;
        tx.send(Request::Flow(
            0,
            Action::Decide(p.approval.unwrap().0, true),
        ))
        .unwrap();
        assert_eq!(phase(&rx, Phase::Ready).await.revisions.len(), 1);
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    Ok(())
}

#[tokio::test]
async fn changing_the_checkout_during_full_checks_cannot_mark_it_verified() -> Result<()> {
    let mut f = Fixture::new()?;
    f.project.profile.as_mut().unwrap().checks.full = vec![vec!["sleep".into(), "0.3".into()]];
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let action = |a| tx.send(Request::Flow(0, a)).unwrap();
        action(Action::Manual);
        let draft = PathBuf::from(phase(&rx, Phase::Ready).await.workspace.unwrap());
        let original = f.original();
        let after = fs::read_to_string(&original)
            .unwrap()
            .replace("Before", "After");
        fs::write(draft.join("toggle.html"), &after).unwrap();
        action(Action::Freeze);
        let id = phase(&rx, Phase::Ready).await.revisions[0].id.clone();
        action(Action::Review(id.clone()));
        while !matches!(next(&rx).await, Event::Stopped) {}
        action(Action::Check(id.clone()));
        until(&rx, |p| p.status.contains("Full 1/1")).await;
        fs::write(&original, "owner edit").unwrap();
        let p = phase(&rx, Phase::Failed).await;
        assert!(p.status.contains("changed during full checks"));
        assert_eq!(fs::read_to_string(&original).unwrap(), "owner edit");
        fs::write(&original, &after).unwrap();
        action(Action::Check(id));
        phase(&rx, Phase::Checking).await;
        let p = phase(&rx, Phase::Ready).await;
        assert!(p.status.contains("passed") && !p.can_undo);
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    Ok(())
}

async fn chat_until(rx: &Events, accept: impl Fn(&Panel) -> bool) -> Panel {
    loop {
        if let Event::Flow(1, p) = next(rx).await {
            if accept(&p) {
                return *p;
            }
            assert!(!matches!(p.phase, Phase::Conflict | Phase::Failed), "{p:?}");
        }
    }
}

#[tokio::test]
async fn project_chat_and_child_share_local_cwd_across_queued_turns_and_restart() -> Result<()> {
    let mut f = Fixture::new()?;
    let slug = format!("@chat-{}", uuid::Uuid::new_v4());
    let peer = PEER
        .replace("and \"Try keyboard\" in p[\"input\"][0][\"text\"]","and \"You are a coding agent talking directly\" in p[\"input\"][0][\"text\"]")
        .replace("    f=Path(\"toggle.html\")",r#"
    assert "Try keyboard" in p["input"][0]["text"]
    assert os.getcwd()==str(Path(__file__).parent/"repo")==p["cwd"]==request["params"]["cwd"]
    assert Path(".git").is_dir() and Path("owner.txt").read_text()=="uncommitted"
    assert "local Git checkout" in p["input"][0]["text"]
    import subprocess,sys
    subprocess.run([sys.executable,"-c","open('child.txt','w').write('shared')"],check=True)
    def item(phase,entry):
        send(method="item/"+phase,params=dict(threadId="local-test",turnId="t",item=entry))
    item("started",dict(id="cmd",type="commandExecution",command="check toggle",status="inProgress"))
    send(method="item/commandExecution/outputDelta",params=dict(threadId="local-test",turnId="t",itemId="cmd",delta="one"))
    item("completed",dict(id="cmd",type="commandExecution",command="check toggle",aggregatedOutput="one\ntwo",exitCode=0,status="completed"))
    item("completed",dict(id="sub",type="collabAgentToolCall",senderThreadId="local-test",receiverThreadIds=["child"],tool="spawnAgent",prompt="Review tests",status="completed",agentsStates={"child":{"status":"running"}}))
    send(method="thread/started",params=dict(thread=dict(id="child",parentThreadId="local-test",agentNickname="Ada",cwd=os.getcwd())))
    send(method="turn/started",params=dict(threadId="child",turn=dict(id="nested")))
    send(method="item/completed",params=dict(threadId="child",turnId="nested",item=dict(id="msg",type="agentMessage",text="Verified keyboard")))
    send(method="turn/completed",params=dict(threadId="child",turn=dict(id="nested",status="completed")))
    f=Path("toggle.html")"#)
        .replace("    assert p[\"input\"][1][\"url\"].startswith(\"data:image/png;base64,\")","    assert len(p['input'])==1")
        .replace("After switching sides","Follow up now")
        .replace("delta=\"Draft tested\"","itemId=\"answer\",delta=\"Draft tested\"");
    fs::write(f.dir.path().join("peer.py"), peer)?;
    let before = fs::read(f.original())?;
    fs::write(f.dir.path().join("repo/owner.txt"), "uncommitted")?;
    // A symlink blocks the snapshot workflow. Local chat must not depend on it.
    std::os::unix::fs::symlink("owner.txt", f.dir.path().join("repo/alias"))?;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            tx.send(Request::AddChat(1, slug.clone())).unwrap();
            let action = |a| tx.send(Request::Flow(1, a)).unwrap();
            action(Action::Chat(Provider::Codex, "Try keyboard".into()));
            let waiting = chat_until(&rx, |p| p.approval.is_some()).await;
            assert!(waiting.can_queue);
            action(Action::Enqueue("Remove this".into()));
            chat_until(&rx, |p| p.pending.is_some()).await;
            action(Action::Dequeue);
            chat_until(&rx, |p| p.pending.is_none()).await;
            action(Action::Enqueue("Follow up now".into()));
            action(Action::Decide(waiting.approval.unwrap().0, true));
            let finished = chat_until(&rx, |p| p.phase == Phase::Ready).await;
            assert!(!finished.can_check && finished.pending.is_none());
            let lines = &finished.timeline;
            assert_eq!(
                lines
                    .iter()
                    .filter(|l| l.kind == "user")
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>(),
                ["Try keyboard", "Follow up now"]
            );
            assert_eq!(
                lines
                    .iter()
                    .filter(|l| l.kind == "command" && l.text.contains("one\ntwo"))
                    .count(),
                1,
                "{lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .any(|l| !l.agent.is_empty() && l.text == "Verified keyboard"),
                "{lines:?}"
            );
            assert!(lines.iter().any(|l| l.kind == "subagent"));
            assert_eq!(
                lines
                    .iter()
                    .filter(|l| l.kind == "assistant"
                        && l.agent.is_empty()
                        && l.text == "Draft tested")
                    .count(),
                2
            );
            assert!(finished.revisions.is_empty());
            assert_eq!(
                PathBuf::from(finished.workspace.unwrap()),
                f.dir.path().join("repo")
            );
            assert_eq!(
                fs::read_to_string(f.dir.path().join("repo/child.txt")).unwrap(),
                "shared"
            );
            assert!(fs::read_to_string(f.original()).unwrap().contains("After"));
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    f.project.push_chat(slug)?;
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let restored = chat_until(&rx, |p| p.can_resume).await;
        assert!(
            restored
                .timeline
                .iter()
                .any(|l| l.kind == "command" && l.text.contains("one\ntwo"))
        );
        assert_eq!(restored.chat_title.as_deref(), Some("Try keyboard"));
        let token = uuid::Uuid::new_v4();
        tx.send(Request::Search(1, token, "CHECK TOGGLE".into(), i64::MAX))
            .unwrap();
        loop {
            if let Event::Results(id, page) = next(&rx).await {
                assert_eq!(id, token);
                let page = page.unwrap();
                assert_eq!(page.entries.len(), 1);
                assert!(page.entries[0].text.contains("one\ntwo"));
                break;
            }
        }
        assert!(restored.revisions.is_empty() && !restored.legacy);
        assert!(!f.dir.path().join("state/drafts").exists());
        assert_eq!(
            fs::read_to_string(f.dir.path().join("repo/owner.txt")).unwrap(),
            "uncommitted"
        );
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    assert_ne!(fs::read(f.original())?, before);
    Ok(())
}

#[tokio::test]
async fn catalog_and_new_chat_keep_journal_and_engine_slots_in_sync() -> Result<()> {
    let f = Fixture::new()?;
    let (mut worker, tx, rx) = f.start()?;
    let chat = format!("@chat-{}", uuid::Uuid::new_v4());
    let mut renamed = worker.project.items[0].clone();
    renamed.title = "Toggle choice".into();
    let mut audio = renamed.clone();
    audio.slug = "audio".into();
    audio.title = "Audio".into();
    worker.journal.pin("audio", true)?;
    worker.journal.save_brief("audio", "A draft from earlier")?;
    worker.journal.save_brief("@reply/audio", "A follow-up")?;
    worker.journal.save_brief("@goal/audio", "Keyboard goal")?;
    tx.send(Request::Catalog(vec![audio.clone()])).unwrap();
    tx.send(Request::AddChat(2, chat.clone())).unwrap();
    tx.send(Request::Brief(2, "A project message".into()))
        .unwrap();
    tx.send(Request::Catalog(vec![audio, renamed])).unwrap();
    tx.send(Request::Brief(0, "Original toggle".into()))
        .unwrap();
    tx.send(Request::Quit).unwrap();
    worker.run().await;
    let mut restored = false;
    let mut recovered_goal = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::SaveFailed(e) | Event::Failed(e) => panic!("{e}"),
            Event::GoalDrafts(goals) => {
                assert_eq!(goals[&1], "Keyboard goal");
                recovered_goal = true;
            }
            Event::Restored(1, Some(brief), Some(reply), true) => {
                assert_eq!(brief, "A draft from earlier");
                assert_eq!(reply, "A follow-up");
                restored = true;
            }
            _ => {}
        }
    }
    assert!(restored && recovered_goal);
    assert_eq!(worker.project.components().collect::<Vec<_>>(), [1, 0]);
    assert_eq!(worker.project.items[0].title, "Toggle choice");
    assert_eq!(worker.project.items[2].slug, chat);
    let state = worker
        .journal
        .workspace(["toggle", "audio", chat.as_str()].into_iter())?;
    assert_eq!(state.briefs[&0], "Original toggle");
    assert_eq!(state.briefs[&1], "A draft from earlier");
    assert_eq!(state.briefs[&2], "A project message");
    assert!(state.pinned.contains(&1));
    Ok(())
}

#[tokio::test]
async fn burst_is_coalesced_and_last_output_reaches_ui_before_the_next_update() -> Result<()> {
    let f = Fixture::new()?;
    let peer=PEER.replace("if request[\"method\"]==\"thread/start\":",r#"
import time
send(method="account/rateLimits/updated",params=dict(rateLimits=dict(primary=dict(usedPercent=37,windowDurationMins=300))))
send(method="thread/tokenUsage/updated",params=dict(threadId="local-test",turnId="t",tokenUsage=dict(total=dict(inputTokens=230,outputTokens=15,totalTokens=245),last=dict(totalTokens=235),modelContextWindow=32000)))
for i in range(400):
    send(method="item/agentMessage/delta",params=dict(threadId="local-test",turnId="t",itemId="stream",delta="x"))
time.sleep(20)
if request["method"]=="thread/start":"#);
    fs::write(f.dir.path().join("peer.py"), peer)?;
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        tx.send(Request::Flow(
            0,
            Action::Create(Provider::Codex, "Try keyboard".into()),
        ))
        .unwrap();
        let mut frames = 0;
        let mut quota = false;
        loop {
            let event = timeout(Duration::from_secs(5), next(&rx))
                .await
                .expect("Missing trailing stream frame");
            if let Event::Subscriptions(values, None) = &event {
                quota = values
                    .iter()
                    .any(|r| r.provider == Provider::Codex && r.used_percent == Some(37.));
            }
            if let Event::Flow(0, p) = event
                && let Some(message) = p.timeline.iter().find(|line| line.kind == "assistant")
            {
                frames += 1;
                if message.text.len() == 400 {
                    assert!(
                        quota,
                        "Subscription updates must arrive during a running turn"
                    );
                    assert!(p.meter_at.is_some());
                    assert_eq!(p.phase, Phase::Running);
                    let metrics = p.metrics.unwrap();
                    assert_eq!(metrics.visible_chars, 400);
                    assert_eq!(metrics.total.context_used, Some(235));
                    assert_eq!(metrics.total.total, Some(245));
                    assert_eq!(metrics.last.output, Some(15));
                    break;
                }
            }
        }
        assert!(frames < 20, "Uncoalesced stream: {frames} frames");
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    Ok(())
}

// A deliberately narrow app-server peer. Advertising only the selected model
// makes an unintended fallback to the profile default fail before turn/start.
fn expect_codex_turn(f: &Fixture, checks: &str) -> Result<()> {
    let peer = r#"
import base64, json, os
from pathlib import Path
def read(method):
    message = json.loads(input())
    assert message["method"] == method, message["method"]
    return message
def send(**message): print(json.dumps(message), flush=True)
def reply(request, **result): send(id=request["id"], result=result)
def turn(model, effort, resume=False, review=False):
    reply(read("initialize"), userAgent="fixture")
    read("initialized")
    reply(read("account/read"), account=dict(type="chatgpt",email="project-test@example.invalid"))
    reply(read("model/list"), data=[dict(model=model,
        supportedReasoningEfforts=[dict(reasoningEffort=effort)], inputModalities=["image"])])
    request = read("thread/resume" if resume else "thread/start")
    cfg = request["params"]
    assert cfg.get("threadId") == ("fixture-thread" if resume else None)
    assert cfg["model"] == model and cfg["config"]["model_reasoning_effort"] == effort
    sandbox = dict(type="workspaceWrite", writableRoots=[], networkAccess=False,
        excludeSlashTmp=True, excludeTmpdirEnvVar=True)
    if review:
        assert not resume and cfg["sandbox"] == "read-only" and cfg["approvalPolicy"] == "never"
        assert cfg["environments"] == []
        sandbox = dict(type="readOnly", networkAccess=False)
    else:
        assert cfg["approvalPolicy"] == "on-request" and cfg["sandbox"] == "workspace-write"
    reply(request, thread=dict(id="fixture-thread", environments=[] if review else None), sandbox=sandbox, model=model,
        modelProvider="openai", reasoningEffort=effort, cwd=os.getcwd(),
        approvalPolicy=cfg["approvalPolicy"], approvalsReviewer="user")
    start = read("turn/start")
    params = start["params"]
    assert params["threadId"] == "fixture-thread"
    assert params["model"] == model and params["effort"] == effort
    assert params["sandboxPolicy"] == sandbox
    if review:
        assert params["approvalPolicy"] == "never" and params["environments"] == []
    reply(start, turn=dict(id="turn"))
    return params["input"]
def finish(text):
    send(method="item/completed", params=dict(threadId="fixture-thread", turnId="turn",
        item=dict(type="agentMessage", id="answer", text=text)))
    send(method="turn/completed", params=dict(threadId="fixture-thread",turn=dict(id="turn",status="completed")))
with Path(__file__).with_suffix(".calls").open("a") as log:
    log.write("started\n")
"#;
    fs::write(f.dir.path().join("peer.py"), format!("{peer}\n{checks}\n"))?;
    Ok(())
}

#[tokio::test]
async fn model_choice_routes_start_and_resume_on_the_same_saved_thread() -> Result<()> {
    use crate::flow::Choice;
    let f = Fixture::new()?;
    let first = Choice {
        login: None,
        provider: Provider::Codex,
        model: "fixture-fast".into(),
        effort: "low".into(),
    };
    let second = Choice {
        login: None,
        provider: Provider::Codex,
        model: "fixture-deep".into(),
        effort: "xhigh".into(),
    };
    expect_codex_turn(
        &f,
        r#"
items = turn("fixture-fast", "low")
assert len(items) == 1 and "Trace keyboard focus" in items[0]["text"]
finish("Initial trace")
"#,
    )?;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            tx.send(Request::ModelFlow(
                0,
                first.clone(),
                Action::Create(Provider::Codex, "Trace keyboard focus".into()),
            ))
            .unwrap();
            let ready = phase(&rx, Phase::Ready).await;
            assert_eq!(ready.choice.as_ref(), Some(&first));
            assert_eq!(ready.text, "Initial trace");
            assert!(ready.can_resume);
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    expect_codex_turn(
        &f,
        r#"
items = turn("fixture-deep", "xhigh", resume=True)
assert len(items) == 1 and "Check the dialog too" in items[0]["text"]
finish("Resumed trace")
"#,
    )?;
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let restored = phase(&rx, Phase::Ready).await;
        assert_eq!(restored.choice.as_ref(), Some(&first));
        assert!(restored.can_resume);
        let wrong = Choice {
            provider: Provider::Claude,
            ..second.clone()
        };
        tx.send(Request::ModelFlow(
            0,
            wrong,
            Action::Resume("Wrong provider".into()),
        ))
        .unwrap();
        let rejected = until(&rx, |p| p.status.contains("Invalid model for this session")).await;
        assert_eq!(rejected.choice.as_ref(), Some(&first));
        assert!(
            !rejected
                .timeline
                .iter()
                .any(|l| l.text.contains("Wrong provider"))
        );
        tx.send(Request::ModelFlow(
            0,
            second.clone(),
            Action::Resume("Check the dialog too".into()),
        ))
        .unwrap();
        let resumed = phase(&rx, Phase::Ready).await;
        assert_eq!(resumed.choice.as_ref(), Some(&second));
        assert_eq!(resumed.text, "Resumed trace");
        assert!(resumed.can_resume);
        assert!(resumed.timeline.iter().any(|l| l.text == "Initial trace"));
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    assert_eq!(
        fs::read_to_string(f.dir.path().join("peer.calls"))?,
        "started\nstarted\n"
    );
    Ok(())
}

#[tokio::test]
async fn visual_inspection_and_optional_analysis_preserve_proof_without_owner_review() -> Result<()>
{
    let f = Fixture::new()?;
    let original = fs::read_to_string(f.original())?;
    let calls = f.dir.path().join("peer.calls");
    expect_codex_turn(
        &f,
        "raise AssertionError('Local inspection must not invoke a model')",
    )?;
    let report = {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            let action = |a| tx.send(Request::Flow(0, a)).unwrap();
            action(Action::Manual);
            let draft = PathBuf::from(phase(&rx, Phase::Ready).await.workspace.unwrap());
            let changed = original.replace("Before", "After");
            fs::write(draft.join("toggle.html"), &changed).unwrap();
            action(Action::Freeze);
            let saved = phase(&rx, Phase::Ready).await;
            let id = saved.revisions[0].id.clone();
            assert!(saved.visual.is_none() && !saved.revisions[0].reviewed);

            action(Action::AnalyzeVisual(id.clone(), Provider::Codex));
            until(&rx, |p| p.status.contains("Run the visual agent first")).await;
            action(Action::Visual(id.clone()));
            let inspected = phase(&rx, Phase::Ready).await;
            assert!(!calls.exists(), "Local inspection started an agent");
            assert!(!inspected.revisions[0].reviewed);
            let report = inspected
                .visual
                .expect("Missing desktop and mobile evidence");
            assert_eq!(report.ids[1], id);
            assert_ne!(report.ids[0], id);
            report.verify(&report.ids).unwrap();
            let before = report.images.each_ref().map(|path| {
                assert!(!path.starts_with(&draft));
                fs::read(path).unwrap()
            });
            assert_ne!(before[0], before[1]);
            let paths = serde_json::to_string(&report.images).unwrap();
            let summary = serde_json::to_string(&report.summary).unwrap();
            expect_codex_turn(
                &f,
                &format!(
                    r#"
items = turn("fixture", "high", review=True)
assert len(items) == 3 and items[0]["type"] == "text"
prompt = items[0]["text"]
assert "read-only visual review of Toggle for Studio" in prompt
assert "Do not edit any files" in prompt and "Never grant design approval" in prompt
assert "A (previous) to B (latest)" in prompt and "desktop and mobile" in prompt
assert {summary} in prompt
for image, path in zip(items[1:], {paths}):
    prefix = "data:image/png;base64,"
    assert image["type"] == "image" and image["url"].startswith(prefix)
    data = base64.b64decode(image["url"][len(prefix):], validate=True)
    assert data.startswith(b"\x89PNG\r\n\x1a\n") and data == Path(path).read_bytes()
finish("Both viewports checked")
"#
                ),
            )
            .unwrap();
            action(Action::AnalyzeVisual(id.clone(), Provider::Codex));
            let analyzed = phase(&rx, Phase::Ready).await;
            assert_eq!(analyzed.text, "Both viewports checked");
            assert!(analyzed.timeline.iter().any(|l| l.kind == "assistant"
                && l.agent == "Visual · Codex"
                && l.text == "Both viewports checked"));
            assert!(analyzed.timeline.iter().any(|l| l.kind == "subagent"
                && l.status == "done"
                && l.agent == "Visual · Codex"));
            assert!(
                !analyzed.can_resume,
                "The review thread cannot take over a manual draft"
            );
            assert_eq!(analyzed.revisions.len(), 1);
            assert!(!analyzed.revisions[0].reviewed);
            assert_eq!(analyzed.visual.as_ref(), Some(&report));
            assert_eq!(
                report.images.each_ref().map(|p| fs::read(p).unwrap()),
                before
            );
            assert_eq!(
                fs::read_to_string(draft.join("toggle.html")).unwrap(),
                changed
            );
            action(Action::Check(id));
            until(&rx, |p| p.status.contains("Review this exact change")).await;
            tx.send(Request::Quit).unwrap();
            report
        };
        tokio::join!(worker.run(), run).1
    };

    // The verified report survives restart, but it cannot stand in for
    // captures of a newer pair. A stale analysis request must stay local.
    let (mut worker, tx, rx) = f.start()?;
    let run = async {
        let restored = phase(&rx, Phase::Ready).await;
        assert_eq!(restored.visual.as_ref(), Some(&report));
        assert!(!restored.revisions[0].reviewed);
        let draft = PathBuf::from(restored.workspace.unwrap());
        let next = |action| tx.send(Request::Flow(0, action)).unwrap();
        expect_codex_turn(
            &f,
            r#"
turn("fixture","high")
finish("Parent working")
"#,
        )
        .unwrap();
        next(Action::Continue(
            Provider::Codex,
            "Inspect the draft".into(),
        ));
        let parent = phase(&rx, Phase::Ready).await;
        assert!(parent.can_resume);
        expect_codex_turn(
            &f,
            r#"
assert len(turn("fixture","high",review=True))==3
finish("A separate opinion")
"#,
        )
        .unwrap();
        let script = f.dir.path().join("peer.py");
        fs::write(
            &script,
            fs::read_to_string(&script)
                .unwrap()
                .replace("fixture-thread", "review-thread"),
        )
        .unwrap();
        next(Action::AnalyzeVisual(
            report.ids[1].clone(),
            Provider::Codex,
        ));
        let done = phase(&rx, Phase::Ready).await;
        assert!(done.can_resume);
        assert_eq!(done.choice, parent.choice);
        expect_codex_turn(
            &f,
            r#"
assert len(turn("fixture","high",True))==1
finish("Parent resumed")
"#,
        )
        .unwrap();
        next(Action::Resume(
            "Continue without attaching screenshots".into(),
        ));
        let back = phase(&rx, Phase::Ready).await;
        assert_eq!(back.text, "Parent resumed");
        fs::write(
            draft.join("toggle.html"),
            original.replace("Before", "Later"),
        )
        .unwrap();
        tx.send(Request::Flow(0, Action::Freeze)).unwrap();
        let latest = until(&rx, |p| p.phase == Phase::Ready && p.revisions.len() == 2).await;
        assert!(latest.visual.is_none());
        assert!(latest.revisions.iter().all(|v| !v.reviewed));
        tx.send(Request::Flow(
            0,
            Action::AnalyzeVisual(report.ids[1].clone(), Provider::Codex),
        ))
        .unwrap();
        until(&rx, |p| {
            p.status.contains("Select the latest component revision")
        })
        .await;
        tx.send(Request::Quit).unwrap();
    };
    tokio::join!(worker.run(), run);
    report.verify(&report.ids)?;
    assert_eq!(fs::read_to_string(calls)?, "started\n".repeat(4));
    assert_eq!(
        fs::read_to_string(f.original())?,
        original.replace("Before", "Later")
    );
    Ok(())
}

#[tokio::test]
async fn old_private_session_cannot_resume_or_write_into_local_project() -> Result<()> {
    let f = Fixture::new()?;
    let original = fs::read(f.original())?;
    {
        let (mut worker, tx, rx) = f.start()?;
        let run = async {
            tx.send(Request::Flow(0, Action::Manual)).unwrap();
            phase(&rx, Phase::Ready).await;
            tx.send(Request::Quit).unwrap();
        };
        tokio::join!(worker.run(), run);
    }
    let db = rusqlite::Connection::open(f.dir.path().join("state/tasks.sqlite3"))?;
    let mut body: serde_json::Value =
        serde_json::from_str(
            &db.query_row("SELECT body FROM tasks", [], |row| row.get::<_, String>(0))?,
        )?;
    body.as_object_mut().unwrap().remove("local");
    body["phase"] = "Paused".into();
    body["session"] = "old-session".into();
    body["provider"] = "Codex".into();
    body["queued"] = serde_json::json!({"Turn":["never replay",true]});
    let prior = f
        .dir
        .path()
        .join("state/drafts")
        .join(body["key"].as_str().unwrap())
        .join("source");
    fs::create_dir_all(&prior)?;
    fs::write(prior.join("toggle.html"), "previous private changes")?;
    db.execute("UPDATE tasks SET body=?", [body.to_string()])?;
    drop(db);
    let (mut worker, _, rx) = f.start()?;
    let p = phase(&rx, Phase::Paused).await;
    assert!(p.legacy && !p.can_resume && !p.can_check);
    assert_eq!(PathBuf::from(p.workspace.unwrap()), prior);
    let engine = worker.engine.as_mut().unwrap();
    for action in [
        Action::Resume(String::new()),
        Action::Continue(Provider::Codex, "edit".into()),
        Action::Freeze,
    ] {
        assert!(engine.action(0, action, None).is_err());
    }
    engine.action(0, Action::New, None)?;
    assert_eq!(fs::read(f.original())?, original);
    assert_eq!(
        fs::read_to_string(prior.join("toggle.html"))?,
        "previous private changes"
    );
    Ok(())
}

mod delegation;
mod local;
mod shutdown;

#[tokio::test]
async fn rejected_input_survives_new_typing_and_quit_until_the_editor_has_merged_it() -> Result<()>
{
    for ack in [false, true] {
        let f = Fixture::new()?;
        let (mut worker, tx, rx) = f.start()?;
        let earlier = "Keep my first answer\nverbatim  ";
        let later = "And the note I typed next";
        let merged = format!("{earlier}\n\n{later}");
        tokio::join!(worker.run(), async {
            tx.send(Request::Reply(0, earlier.into())).unwrap();
            tx.send(Request::Flow(0, Action::Steer(earlier.into())))
                .unwrap();
            tx.send(Request::Reply(0, later.into())).unwrap();
            if ack {
                loop {
                    if let Event::Unsent(0, receipt, body) = next(&rx).await {
                        assert_eq!(body, earlier);
                        tx.send(Request::RestoredReply(0, receipt, merged.clone()))
                            .unwrap();
                        tx.send(Request::Reply(0, format!("{merged}!"))).unwrap();
                        tx.send(Request::RestoredReply(0, receipt, "stale".into()))
                            .unwrap();
                        break;
                    }
                }
            }
            tx.send(Request::Quit).unwrap();
        });
        let saved = worker.journal.workspace(["toggle"].into_iter())?;
        assert_eq!(
            saved.replies[&0],
            if ack { format!("{merged}!") } else { merged }
        );
        assert!(!worker.engine.as_ref().unwrap().working());
    }
    Ok(())
}

#[tokio::test]
async fn default_profile_can_run_more_than_three_local_workers() -> Result<()> {
    let mut f = Fixture::new()?;
    for n in 1..5 {
        let mut item = f.project.items[0].clone();
        item.slug = format!("item-{n}");
        f.project.items.push(item);
    }
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        for i in 0..5 {
            tx.send(Request::Flow(
                i,
                Action::Create(Provider::Codex, "Try keyboard".into()),
            ))
            .unwrap();
        }
        let mut waiting = HashSet::new();
        while waiting.len() < 5 {
            if let Event::Flow(i, p) = next(&rx).await {
                assert_ne!(p.phase, Phase::Failed, "{p:?}");
                if p.approval.is_some() {
                    waiting.insert(i);
                }
            }
        }
        tx.send(Request::Quit).unwrap();
    });
    Ok(())
}
