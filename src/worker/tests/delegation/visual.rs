//! Chromium renders standalone HTML from the trusted disposable checkout.
//! Only the provider pipes are scripted, including the final Claude input.
use super::*;
use crate::snapshot;

const GOAL: &str = "/goal /team /views My outcome\nRun tests and review";

fn visual_fixture(scenario: &str) -> Result<Fixture> {
    let f = fixture("goal")?;
    let path = f.dir.path().join("peer.py");
    let source = fs::read_to_string(&path)?;
    let (setup, run) = source
        .split_once("\ntry:\n")
        .context("Missing peer entry point")?;
    // Keep the existing reviewer's model, effort, session and coding tool checks.
    // Chromium can take longer than the ordinary text-only concurrency barrier.
    let setup = setup
        .replace("time.monotonic() + 10", "time.monotonic() + 90")
        .replace("len(blocks) == 1", "valid_views(blocks)");
    fs::write(path, format!("{setup}\n{scenario}\ntry:\n{run}"))?;
    Ok(f)
}

async fn run_goal(f: &Fixture) -> Result<Panel> {
    let (mut worker, tx, rx) = f.start()?;
    let (_, done) = tokio::join!(worker.run(), async {
        tx.send(Request::Flow(
            CHAT,
            Action::Chat(Provider::Codex, GOAL.into()),
        ))
        .unwrap();
        let panel = timeout(Duration::from_secs(180), async {
            loop {
                match rx.recv().await.unwrap() {
                    Event::Flow(CHAT, p) if p.phase == Phase::Ready => break *p,
                    Event::Flow(CHAT, p) => assert!(
                        !p.problem
                            && !matches!(p.phase, Phase::Conflict | Phase::Failed)
                            && p.approval.is_none(),
                        "{p:?}\n{}",
                        events(f)
                    ),
                    Event::Failed(s) | Event::SaveFailed(s) => panic!("{s}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("No visual goal result\n{}", events(f)));
        tx.send(Request::Quit).unwrap();
        panel
    });
    Ok(done)
}

#[tokio::test]
async fn opus_receives_two_current_views_and_fresh_views_after_the_lead_edits() -> Result<()> {
    let f = visual_fixture(
        r#"
import base64, hashlib, re, struct

def valid_views(blocks):
    assert [b["type"] for b in blocks] == ["text", "image", "image"]
    prompt = blocks[0]["text"]
    revision, = re.findall(r"Mark captured toggle at local revision ([a-f0-9]{64})\.", prompt)
    assert f"Chromium · A {revision[:10]} on the left · B {revision[:10]} on the right" in prompt
    assert "Desktop · 1280 × 800" in prompt and "Mobile width · 375 × 812" in prompt
    assert "same current revision" in prompt and ":focus-visible" in prompt
    assert "delegate-views-" not in prompt
    # Each PNG contains the two equal viewports and Mark's comparison frame.
    hashes = []
    for block, size in zip(blocks[1:], [(2608, 854), (798, 866)]):
        source = block["source"]
        assert source["type"] == "base64" and source["media_type"] == "image/png"
        data = base64.b64decode(source["data"], validate=True)
        assert data.startswith(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        assert struct.unpack(">II", data[16:24]) == size
        assert data.endswith(b"IEND\xaeB\x60\x82")
        hashes.append(hashlib.sha256(data).hexdigest())
    record("views " + " ".join([revision, *hashes]))
    return True

# Preserve the full two-specialist exchange, including text-only Astra input.
original_call = call
def call(number, *args, **arguments):
    if number == 103:
        page = Path("toggle.html")
        page.write_text(page.read_text().replace("Before", "After the focus fix")
                        + "<style>button { padding: 18px; background: skyblue }</style>")
    if number in (102, 104):
        arguments["component"] = "toggle"
    original_call(number, *args, **arguments)
"#,
    )?;
    let root = f.dir.path().join("repo");
    let revision = || -> Result<String> { Ok(snapshot::digest(&snapshot::stable(&root, &root)?)) };
    let before = revision()?;
    let done = run_goal(&f).await?;
    check_team(&done);
    assert!(done.goal.as_ref().unwrap().team.views());
    let after = revision()?;
    assert_ne!(before, after);
    let log = events(&f);
    let captures: Vec<_> = log
        .lines()
        .filter_map(|line| line.strip_prefix("views "))
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    assert_eq!(captures.len(), 2, "{log}");
    assert_eq!(captures[0][0], before);
    assert_eq!(captures[1][0], after);
    assert_ne!(captures[0][1], captures[1][1], "reused desktop view");
    assert_ne!(captures[0][2], captures[1][2], "reused mobile view");
    assert_eq!(
        fs::read_to_string(root.join("owner.txt"))?,
        "unsaved by Git"
    );
    assert!(
        !done
            .timeline
            .iter()
            .any(|line| line.text.contains("iVBORw0KGgo"))
    );
    Ok(())
}

#[tokio::test]
async fn a_save_during_reviewer_discovery_withholds_the_stale_images_and_brief() -> Result<()> {
    let f = visual_fixture(
        r#"
original_send = send
def send(**msg):
    if ROLE == "design_review" and msg.get("type") == "control_response":
        # Discovery follows Chromium and precedes the delivery receipt. Hold
        # this handshake until the lead has saved a different local revision.
        meet("saved")
        original_send(**msg)
        assert not sys.stdin.read()
        record("no stale input")
        raise SystemExit
    original_send(**msg)

def lead(goal=None):
    assert "component screenshots are authorized" in goal["objective"].casefold()
    call(101, role="design_review", task="Critique the toggle", component="toggle")
    deadline = time.monotonic() + 90
    while not (ROOT / "design_review").exists():
        assert time.monotonic() < deadline
        time.sleep(0.01)
    page = Path("toggle.html")
    page.write_text(page.read_text().replace("Before", "Changed during discovery"))
    (ROOT / "saved").touch()
    number, body = result(False)
    assert number == 101 and "capture" in body["error"].lower()
    finish("No current views reached Opus", goal)
"#,
    )?;
    let done = run_goal(&f).await?;
    assert_eq!(events(&f), "goal\nno stale input\n");
    assert_eq!(done.text, "No current views reached Opus");
    assert_eq!(done.participants.len(), 1);
    assert_eq!(done.participants[0].status, "failed");
    assert!(done.metrics.unwrap().delegated.is_none());
    assert_eq!(done.goal.unwrap().extra_tokens, 0);
    assert!(fs::read_to_string(f.original())?.contains("Changed during discovery"));
    Ok(())
}
