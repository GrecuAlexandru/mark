use crate::{
    history::{Journal, Note},
    project::{Project, git_text},
    snapshot::capture,
};
use anyhow::Result;
use std::{fs, os::unix::fs::symlink, path::Path};

// Spawn the exact harness that owns these tests. A simultaneous incremental
// build can replace its filesystem path while a process fixture is running.
pub(crate) const TEST_BINARY: &str = "/proc/self/exe";

pub(crate) fn init(path: &Path) -> Result<String> {
    git_text(path, &["init", "--quiet", "--initial-branch=main"])?;
    fs::create_dir(path.join("styles"))?;
    fs::write(path.join("styles/theme.css"), "blue")?;
    fs::write(path.join("model.ts"), "export const step = 10")?;
    fs::write(path.join("obsolete.ts"), "old")?;
    fs::write(path.join("package.json"), "{}")?;
    fs::write(
        path.join("catalog.json"),
        r#"[{"slug":"toggle","title":"Toggle","group":"Inputs"}]"#,
    )?;
    git_text(path, &["add", "."])?;
    git_text(
        path,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "fixture",
        ],
    )?;
    git_text(path, &["rev-parse", "HEAD"])
}

#[test]
fn captures_effective_source_without_touching_index_or_private_files() -> Result<()> {
    let source = tempfile::tempdir()?;
    let dir = source.path();
    let sha = init(dir)?;
    let previews = tempfile::tempdir()?;
    let at = |s: &str| previews.path().join(s);
    let id = capture(dir, Some(&sha), &at("base"))?;
    fs::write(dir.join(".env.local"), "private")?;
    fs::create_dir(dir.join("briefs"))?;
    fs::write(dir.join("briefs/private.md"), "private")?;
    assert_eq!(id, capture(dir, None, &at("unchanged"))?);
    fs::write(dir.join("styles/theme.css"), "red")?;
    let css = capture(dir, None, &at("css"))?;
    assert_ne!(id, css);
    git_text(dir, &["add", "styles/theme.css"])?;
    fs::write(dir.join("model.ts"), "export const step = 11")?;
    let helper = capture(dir, None, &at("helper"))?;
    assert_ne!(css, helper);
    fs::write(dir.join("package.json"), r#"{"dependencies":{"demo":"1"}}"#)?;
    let dependency = capture(dir, None, &at("dependency"))?;
    assert_ne!(helper, dependency);
    fs::remove_file(dir.join("obsolete.ts"))?;
    let deleted = capture(dir, None, &at("deleted"))?;
    assert_ne!(deleted, dependency);
    fs::write(dir.join("local.ts"), "new")?;
    let index = fs::read(dir.join(".git/index"))?;
    let work = capture(dir, None, &at("work"))?;
    assert_ne!(deleted, work);
    assert_eq!(fs::read(dir.join(".git/index"))?, index);
    assert_eq!(fs::read_to_string(at("base/styles/theme.css"))?, "blue");
    assert_eq!(fs::read_to_string(at("work/styles/theme.css"))?, "red");
    assert_eq!(fs::read_to_string(at("work/local.ts"))?, "new");
    for key in [
        "work/.env.local",
        "work/.git",
        "work/briefs",
        "work/obsolete.ts",
    ] {
        assert!(!at(key).exists());
    }
    symlink("local.ts", dir.join("link.ts"))?;
    assert!(capture(dir, None, &at("unsafe")).is_err());
    Ok(())
}

#[test]
fn another_catalog_can_override_routes_and_titles() -> Result<()> {
    let source = tempfile::tempdir()?;
    let dir = source.path();
    init(dir)?;
    let file = dir.join("profile.toml");
    let profile = format!(
        r#"name="Example"
root="{}"
inventory="catalog.json"
preview="/preview/{{slug}}"
initial="toggle"
[routes.toggle]
path="/demos/switches"
title="Switches"
"#,
        dir.display()
    );
    fs::write(&file, &profile)?;
    let project = Project::load(&file)?;
    let p = project.profile.unwrap();
    assert_eq!(p.path(&project.items[0]), "/demos/switches");
    assert_eq!(p.title(&project.items[0]), "Switches");
    fs::write(&file, profile.replace("/demos/switches", "//other.test"))?;
    assert!(Project::load(&file).is_err());
    Ok(())
}

#[test]
fn notes_are_scoped_to_component_and_original_revision() -> Result<()> {
    let journal = Journal::open("example".into(), true)?;
    let mut ids = ["aaa".to_string(), "bbb".to_string()];
    let mut note = Note {
        side: "B".into(),
        element: "button".into(),
        text: "Change label".into(),
        x: 2,
        y: 5,
        width: 300,
        height: 200,
    };
    journal.record("slider", &ids, "B", Some(&note))?;
    ids.swap(0, 1);
    journal.record("slider", &ids, "B", None)?;
    let entries = journal.recent("slider")?;
    assert_eq!(entries[0].hash, "aaa");
    assert_eq!(entries[1].hash, "bbb");
    assert!(journal.recent("tabs")?.is_empty());
    assert!(journal.record("slider", &ids, "A", Some(&note)).is_err());
    note.x = 300;
    assert!(journal.record("slider", &ids, "B", Some(&note)).is_err());
    Ok(())
}

#[tokio::test]
async fn fixture_rejects_bad_host_method_and_path() -> Result<()> {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    let (server, _) = crate::http::Server::fixture(false).await?;
    let (host, path) = server
        .url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    for (method, authority, route, code) in [
        ("GET", host, path, "200"),
        ("POST", host, path, "404"),
        ("GET", "other.test", path, "404"),
        ("GET", host, "wrong", "404"),
    ] {
        let mut socket = TcpStream::connect(host).await?;
        socket
            .write_all(
                format!("{method} /{route} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
            )
            .await?;
        let mut response = String::new();
        socket.read_to_string(&mut response).await?;
        assert!(response.starts_with(&format!("HTTP/1.1 {code}")));
    }
    Ok(())
}

#[test]
fn closing_flushes_the_latest_brief_before_the_timer() -> Result<()> {
    use crate::worker::{self, Event, Request};
    let (tx, events, thread) = worker::start(Project::demo(), true, None)?;
    tx.send(Request::Brief(0, "initial".into())).unwrap();
    tx.send(Request::Brief(0, "revised".into())).unwrap();
    tx.send(Request::Quit).unwrap();
    thread.join().unwrap();
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if let Event::Saved(0, text) = event {
            last = Some(text)
        }
    }
    assert_eq!(last.as_deref(), Some("revised"));
    Ok(())
}
