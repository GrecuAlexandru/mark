use crate::{
    engine::Engine,
    history::{Journal, private_dir},
    project::Project,
    worker::{Event, Events, Request, start, write_bridge},
};
use anyhow::{Context, Result, bail};
use std::{collections::HashMap, env, fs, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use uuid::Uuid;

#[tokio::test]
async fn stalled_bridge_write_is_bounded_and_never_replayed() -> Result<()> {
    let (mut input, mut browser) = tokio::io::duplex(1);
    let result = timeout(
        Duration::from_secs(2),
        write_bridge(&mut input, b"{}\n", Duration::from_millis(10)),
    )
    .await?;
    assert!(result.unwrap_err().to_string().contains("stopped reading"));
    drop(input);
    let mut partial = Vec::new();
    browser.read_to_end(&mut partial).await?;
    assert_eq!(partial, b"{");
    Ok(())
}

async fn event(events: &Events, expected: &'static str) -> Result<Event> {
    Ok(timeout(Duration::from_secs(5), events.recv())
        .await
        .context(expected)??)
}

async fn workspace(events: &Events) -> Result<HashMap<usize, String>> {
    loop {
        match event(events, "workspace did not load").await? {
            Event::Workspace { briefs, .. } => return Ok(briefs),
            Event::SaveFailed(e) | Event::Failed(e) => bail!("{e}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn signals_after_failed_restore_and_across_reopened_projects() -> Result<()> {
    // Neither XDG overrides nor process signals may touch the shared test runner.
    let key = "MARK_SIGNAL_TEST_CHILD";
    if env::var_os(key).is_none() {
        let dir = tempfile::tempdir()?;
        let status = timeout(
            Duration::from_secs(30),
            Command::new(crate::tests::TEST_BINARY)
                .args([
                    "--exact",
                    "worker::tests::shutdown::signals_after_failed_restore_and_across_reopened_projects",
                    "--nocapture",
                ])
                .env(key, "1")
                .env("XDG_STATE_HOME", dir.path().join("state"))
                .env("XDG_CACHE_HOME", dir.path().join("cache"))
                .kill_on_drop(true)
                .status(),
        )
        .await??;
        assert!(status.success());
        assert!(dir.path().join("state/mark/signal-test-complete").is_file());
        return Ok(());
    }

    let state = private_dir("XDG_STATE_HOME", ".local/state")?;
    let temp = tempfile::tempdir()?;
    let roots = ["first", "second"].map(|name| temp.path().join(name));
    for root in &roots {
        fs::create_dir(root)?;
        crate::tests::init(root)?;
    }
    // Let writer reservation succeed, then fail revision storage in load_reserved.
    let mut project = Project::folder(&roots[0])?;
    project.bind_checkout(&state)?;
    let index = project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    drop(Engine::reserve(&project)?);
    let obstacle = state.join(project.id()).join("revisions");
    fs::write(&obstacle, "not a directory")?;
    let (tx, events, worker) = start(project, false, None)?;
    assert!(
        matches!(event(&events, "missing restore failure").await?, Event::SaveFailed(e) if e.contains("restore"))
    );
    tx.send(Request::Brief(index, "must not save".into()))
        .unwrap();
    assert!(matches!(
        event(&events, "missing rejected edit").await?,
        Event::SaveFailed(_)
    ));
    // SAFETY: raise targets only this isolated test child.
    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
    assert!(matches!(
        event(&events, "SIGTERM missed after restore failure").await?,
        Event::Interrupted
    ));
    worker.join().unwrap();
    fs::rename(obstacle, state.join("removed-obstacle"))?;

    let mut desks = Vec::new();
    for root in &roots {
        let mut project = Project::folder(root)?;
        Engine::restore_chats(&mut project)?;
        assert!(project.items.is_empty());
        let slug = format!("@chat-{}", Uuid::new_v4());
        let index = project.push_chat(slug.clone())?;
        let (tx, events, worker) = start(project, false, None)?;
        tx.send(Request::Workspace).unwrap();
        assert!(workspace(&events).await?.is_empty());
        desks.push((root, slug, index, tx, events, worker));
    }
    for (_, slug, index, tx, _, _) in &desks {
        tx.send(Request::Brief(*index, format!("draft {slug}")))
            .unwrap();
        tx.send(Request::GoalDraft(*index, format!("goal {slug}")))
            .unwrap();
    }
    // SAFETY: identical scope to the SIGTERM above. One Ctrl+C must reach both desks.
    assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    for (root, slug, _, _tx, events, worker) in desks {
        while !matches!(
            event(&events, "SIGINT missed by an active worker").await?,
            Event::Interrupted
        ) {}
        worker.join().unwrap();
        let mut reopened = Project::folder(root)?;
        Engine::restore_chats(&mut reopened)?;
        assert_eq!(reopened.items.len(), 1);
        assert_eq!(reopened.items[0].slug, slug);
        let journal = Journal::open(reopened.id(), false)?;
        let saved = journal.workspace(std::iter::once(slug.as_str()))?;
        assert_eq!(saved.goals[&0], format!("goal {slug}"));
        let (tx, events, worker) = start(reopened, false, None)?;
        tx.send(Request::Workspace).unwrap();
        assert_eq!(workspace(&events).await?[&0], format!("draft {slug}"));
        tx.send(Request::Quit).unwrap();
        worker.join().unwrap();
    }
    fs::write(state.join("signal-test-complete"), "")?;
    Ok(())
}
