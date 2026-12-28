//! Real upload staging and worker delivery. Only the provider pipes are simulated.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::os::unix::fs::DirBuilderExt;

fn stage(f: &Fixture, slug: &str) -> Result<String> {
    let dir = f.dir.path();
    let state = dir.join("state");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&state)?;
    let notes = dir.join("design notes.md");
    let picture = dir.join("sample.png");
    fs::write(&notes, "Use a visible focus ring")?;
    fs::write(&picture, STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAACAAAAAQCAIAAAD4YuoOAAAAHUlEQVR4nGOQm7aFpohh1IJRC0YtGLVg1IKhYAEA2dvQH602rJwAAAAASUVORK5CYII=")?)?;
    crate::uploads::Scope::in_root(&state, &f.project.id(), slug, "placeholder")?
        .stage(&[notes, picture])
}

#[tokio::test]
async fn lead_and_both_specialists_receive_the_referenced_uploads_without_views() -> Result<()> {
    let f = fixture("uploads")?;
    let references = stage(&f, &f.project.items[CHAT].slug)?;
    assert_eq!(references.split_whitespace().count(), 2);
    fs::write(f.dir.path().join("references"), &references)?;
    let script = f.dir.path().join("peer.py");
    let source = fs::read_to_string(&script)?;
    let (setup, run) = source
        .split_once("\ntry:\n")
        .context("Missing peer entry point")?;
    let setup = setup
        .replace(
            r#"assert len(p["input"]) == 1"#,
            r#"check_uploads(p["input"])"#,
        )
        .replace("len(blocks) == 1", "check_uploads(blocks)")
        .replace(r#"meet("testing")"#, "pass");
    let checks = r#"
import base64, struct
refs = (ROOT / "references").read_text()

def check_uploads(blocks):
    assert [b["type"] for b in blocks] == ["text", "image"]
    text = blocks[0]["text"]
    assert all(path in text and path.startswith("/tmp/mark-uploads/") for path in refs.split())
    assert str(ROOT) not in text
    if ROLE == "design_review":
        image = blocks[1]["source"]
        assert image["type"] == "base64" and image["media_type"] == "image/png"
        data = image["data"]
    else:
        prefix, data = blocks[1]["url"].split(",", 1)
        assert prefix == "data:image/png;base64"
    png = base64.b64decode(data, validate=True)
    assert png[:8] == b"\x89PNG\r\n\x1a\n" and struct.unpack(">II", png[16:24]) == (32, 16)
    record((ROLE or "lead") + " received uploads")
    return True

def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation " + refs)
    call(102, role="design_review", task="Critique the toggle " + refs)
    reports = dict([result(), result()])
    assert reports[101]["answer"] == CHECK and reports[102]["answer"] == REVIEW
    finish("Both specialists checked the attachments")
"#;
    fs::write(script, format!("{setup}\n{checks}\ntry:\n{run}"))?;
    let prompt = format!("/team Check this toggle {references}");
    let panel = conversation(&f, Some(&prompt)).await?;
    assert_eq!(panel.text, "Both specialists checked the attachments");
    assert_eq!(panel.participants.len(), 2);
    let log = events(&f);
    for role in ["lead", "testing", "design_review"] {
        assert_eq!(
            log.matches(&format!("{role} received uploads")).count(),
            1,
            "{log}"
        );
    }
    assert!(
        !panel
            .timeline
            .iter()
            .any(|row| row.text.contains("iVBORw0KGgo"))
    );
    Ok(())
}

#[tokio::test]
async fn a_reference_from_another_chat_stops_before_delivery() -> Result<()> {
    let mut f = fixture("uploads")?;
    let other = f.project.push_chat(format!("@chat-{}", Uuid::new_v4()))?;
    let references = stage(&f, &f.project.items[other].slug)?;
    // Both chats have the same basenames, only the other chat owns these IDs.
    let ours = stage(&f, &f.project.items[CHAT].slug)?;
    assert_ne!(references, ours);
    let (mut worker, tx, rx) = f.start()?;
    tokio::join!(worker.run(), async {
        let prompt = format!("/team Check this toggle {references}");
        tx.send(Request::Flow(CHAT, Action::Chat(Provider::Codex, prompt)))
            .unwrap();
        let refused = wait(&f, &rx, |p| p.problem || p.phase == Phase::Failed).await;
        assert!(refused.participants.is_empty() && !refused.uncertain);
        tx.send(Request::Quit).unwrap();
    });
    assert!(events(&f).is_empty(), "{}", events(&f));
    Ok(())
}

#[tokio::test]
async fn native_goal_preserves_upload_references_without_sending_a_second_prompt() -> Result<()> {
    let f = fixture("goal")?;
    let slug = &f.project.items[CHAT].slug;
    let refs = stage(&f, slug)?;
    fs::write(f.dir.path().join("references"), &refs)?;
    let script = f.dir.path().join("peer.py");
    let source = fs::read_to_string(&script)?.replace(
        r#"        record("goal")"#,
        r#"        assert (ROOT / "references").read_text() in p["objective"]
        assert "Owner attachments" in p["objective"]
        record("goal")"#,
    );
    fs::write(script, source)?;
    let message = format!("/goal /team My outcome\nRun tests and review {refs}");
    let result = conversation(&f, Some(&message)).await?;
    assert_eq!(result.goal.as_ref().unwrap().state, State::Complete);
    let restored = conversation(&f, None).await?;
    assert!(
        restored.goal.as_ref().unwrap().milestones[0]
            .title
            .ends_with(&refs)
    );
    assert_eq!(events(&f).lines().filter(|v| *v == "goal").count(), 1);
    let db = rusqlite::Connection::open(f.dir.path().join("state/tasks.sqlite3"))?;
    let body: String = db.query_row("SELECT body FROM tasks WHERE slug=?", [slug], |r| r.get(0))?;
    let saved: Value = serde_json::from_str(&body)?;
    let scope = crate::uploads::Scope::in_root(
        &f.dir.path().join("state"),
        &f.project.id(),
        slug,
        saved["key"].as_str().context("missing conversation")?,
    )?;
    assert_eq!(scope.published(&refs)?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn long_native_goal_uses_one_readable_objective_and_the_exact_private_brief() -> Result<()> {
    let f = fixture("goal")?;
    let slug = &f.project.items[CHAT].slug;
    let refs = stage(&f, slug)?;
    let owner = format!(
        "My outcome\nRun tests and review\n\n## Work\n{}   {refs}\nLast line 🐈",
        "  • Preserve spacing, whitespace and Unicode. ✓\r\n".repeat(280)
    );
    let path = crate::uploads::goal_path(&owner);
    let script = f.dir.path().join("peer.py");
    let source = fs::read_to_string(&script)?.replace(
        r#"        assert "My outcome" in p["objective"] and "Run tests and review" in p["objective"]"#,
        &format!(r#"        assert p["objective"].startswith("My outcome\n") and len(p["objective"]) <= 4000
        assert "{path}" in p["objective"] and "Owner attachments" in p["objective"]
        assert "Component screenshots are authorized" in p["objective"]
        assert "Last line" not in p["objective"] and "design_review" in p["objective"]"#)
    );
    fs::write(script, source)?;
    let prompt = format!("/goal /team /views {owner}");
    let result = conversation(&f, Some(&prompt)).await?;
    check_team(&result);
    let restored = conversation(&f, None).await?;
    check_team(&restored);
    assert_eq!(events(&f).lines().filter(|v| *v == "goal").count(), 1);
    let db = rusqlite::Connection::open(f.dir.path().join("state/tasks.sqlite3"))?;
    let body: String = db.query_row("SELECT body FROM tasks WHERE slug=?", [slug], |r| r.get(0))?;
    let saved: Value = serde_json::from_str(&body)?;
    let scope = crate::uploads::Scope::in_root(
        &f.dir.path().join("state"),
        &f.project.id(),
        slug,
        saved["key"].as_str().unwrap(),
    )?;
    assert_eq!(scope.published(&refs)?.len(), 2);
    assert_eq!(
        fs::read_to_string(
            scope
                .sent()
                .join(path.strip_prefix("/tmp/mark-uploads/").unwrap())
        )?,
        owner
    );
    assert_eq!(saved["goal"]["brief"], owner);
    Ok(())
}
