//! A substitute for the bridge forks a new session and shares its stdout.
//! EOF therefore requires every holder to exit, including an orphan created
//! before a parent dies. A second review stays live throughout.
use super::*;
use tokio::{io::AsyncBufReadExt, process::ChildStdout};

const PEER: &str = r#"
import os, subprocess, sys, time
assert os.getpid() == 1
subprocess.Popen([sys.executable, "-I", "-c",
    "import time; print('ready', flush=True); time.sleep(20)"],
    stdin=subprocess.DEVNULL, start_new_session=True)
action = sys.stdin.readline().strip()
if action == "crash":
    os._exit(37)
if action == "hang":
    print("hung", flush=True)
    time.sleep(20)
assert action == "close" and not sys.stdin.read()
print("clean", flush=True)
"#;

struct Review {
    child: Child,
    lines: tokio::io::Lines<tokio::io::BufReader<ChildStdout>>,
    pinned: Vec<OwnedFd>,
}

impl Review {
    async fn start() -> Result<Self> {
        let mut child = isolated_bridge(None)?
            .args(["/usr/bin/python3", "-I", "-c", PEER])
            .spawn()?;
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let ready = timeout(Duration::from_secs(5), lines.next_line()).await??;
        assert_eq!(ready.as_deref(), Some("ready"));
        let pinned = descendants(child.id().unwrap());
        assert!(pinned.len() >= 2 && pinned.iter().all(alive));
        Ok(Self {
            child,
            lines,
            pinned,
        })
    }

    async fn send(&mut self, line: &[u8]) -> Result<()> {
        self.child.stdin.as_mut().unwrap().write_all(line).await?;
        Ok(())
    }

    async fn exited(&mut self) -> Result<()> {
        assert!(self.child.id().is_none());
        timeout(Duration::from_secs(2), async {
            assert!(self.lines.next_line().await.unwrap().is_none());
            while self.pinned.iter().any(alive) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("A detached review child survived")
    }
}

#[tokio::test]
async fn bridge_crash_closes_inherited_stdout_and_keeps_other_reviews_alive() -> Result<()> {
    let mut other = Review::start().await?;
    let mut failed = Review::start().await?;
    failed.send(b"crash\n").await?;
    // Both production readers may have consumed the exit status already.
    let status = timeout(Duration::from_secs(2), failed.child.wait()).await??;
    assert_eq!(status.code(), Some(37));
    shutdown(&mut failed.child).await?;
    failed.exited().await?;

    assert!(other.pinned.iter().all(alive));
    other.send(b"close\n").await?;
    shutdown(&mut other.child).await?;
    assert_eq!(other.lines.next_line().await?.as_deref(), Some("clean"));
    other.exited().await
}

#[tokio::test]
async fn dropping_a_review_future_also_stops_the_detached_child() -> Result<()> {
    let Review {
        child,
        mut lines,
        pinned,
    } = Review::start().await?;
    // Keep stdin open so the test cannot pass because the child read EOF.
    let mut child = child;
    let _input = child.stdin.take().unwrap();
    drop(child);
    timeout(Duration::from_secs(2), async {
        assert!(lines.next_line().await.unwrap().is_none());
        while pinned.iter().any(alive) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("A detached review child survived drop")
}

#[tokio::test]
async fn bridge_private_profile_vanishes_and_output_cannot_escape_its_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let out = root.path().join("evidence");
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let scratch = uuid::Uuid::new_v4().to_string();
    let status = timeout(
        Duration::from_secs(5),
        isolated_bridge(Some(&out))?
            .args([
                "/usr/bin/python3",
                "-I",
                "-c",
                r#"
import os, pathlib, sys
out = pathlib.Path(sys.argv[1])
assert os.getenv("TMPDIR") == "/dev/shm"
(pathlib.Path(os.environ["TMPDIR"]) / sys.argv[2]).write_text("private profile")
(out / "pair.png").write_text("fixture")
try:
    (out.parent / "other").write_text("must fail")
except OSError:
    pass
else:
    raise RuntimeError("Host filesystem is writable")
"#,
            ])
            .arg(&out)
            .arg(&scratch)
            .status(),
    )
    .await??;
    assert!(status.success());
    assert_eq!(fs::read_to_string(out.join("pair.png"))?, "fixture");
    assert!(!root.path().join("other").try_exists()?);
    assert!(!Path::new("/dev/shm").join(&scratch).try_exists()?);
    Ok(())
}

#[tokio::test]
async fn unresponsive_bridge_and_detached_child_stop_after_grace_expires() -> Result<()> {
    let mut review = Review::start().await?;
    review.send(b"hang\n").await?;
    let state = timeout(Duration::from_secs(2), review.lines.next_line()).await??;
    assert_eq!(state.as_deref(), Some("hung"));
    close_with_grace(&mut review.child, Duration::from_millis(50)).await?;
    review.exited().await
}

#[test]
fn writable_browser_output_must_be_a_real_private_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let out = root.path().join("out");
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    assert!(isolated_bridge(Some(&out)).is_ok());
    let link = root.path().join("alias");
    std::os::unix::fs::symlink(&out, &link)?;
    assert!(isolated_bridge(Some(&link)).is_err());
    fs::set_permissions(&out, fs::Permissions::from_mode(0o755))?;
    assert!(isolated_bridge(Some(&out)).is_err());
    Ok(())
}
