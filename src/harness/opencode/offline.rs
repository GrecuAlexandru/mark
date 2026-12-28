//! Verify the real ACP client with only its anonymous, bundled catalog.
//! No session/prompt is permitted by this test. All state is in tmpfs.
use super::*;

fn isolated(binary: &Path, settings: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear()
        .args([
            "--unshare-all",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/home",
            "--dir",
            "/tmp/checkout",
            "--chdir",
            "/tmp/checkout",
            "--setenv",
            "HOME",
            "/home",
            "--setenv",
            "PATH",
            "/client:/usr/bin",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "TMPDIR",
            "/tmp",
            "--setenv",
            "OPENCODE_DISABLE_AUTOUPDATE",
            "1",
            "--setenv",
            "OPENCODE_DISABLE_PROJECT_CONFIG",
            "1",
        ])
        .arg("--ro-bind")
        .arg(binary)
        .arg("/client/opencode")
        .arg("--ro-bind")
        .arg(settings)
        .arg("/home/.config/opencode");
    cmd
}

#[tokio::test]
async fn installed_opencode_offline_validates_both_policies_and_empty_session_resume() -> Result<()>
{
    let Some(binary) = crate::harness::tests::standalone_client(Provider::OpenCode).await? else {
        return Ok(());
    };
    let settings = tempfile::tempdir()?;
    for full in [true, false] {
        let expected = config(full);
        fs::write(settings.path().join("opencode.json"), expected.to_string())?;
        let mut cmd = isolated(&binary, settings.path());
        let reply = timeout(
            Duration::from_secs(20),
            cmd.args(["--", "opencode", "--standalone", "debug", "config"])
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            reply.status.success(),
            "OpenCode rejected isolated settings"
        );
        let documents: Value = serde_json::from_slice(&reply.stdout)?;
        let parsed = &array(&documents)
            .iter()
            .find(|doc| doc["path"] == "/home/.config/opencode/opencode.json")
            .context("OpenCode did not load the isolated settings")?["info"];
        for key in ["compaction", "share", "permissions", "policies"] {
            assert_eq!(
                parsed[key], expected[key],
                "OpenCode did not preserve {key}"
            );
        }
        let mut cmd = isolated(&binary, settings.path());
        arguments(&mut cmd);
        let mut pipe = Pipe::spawn(&mut cmd)?;
        let result = timeout(Duration::from_secs(30), empty_session(&mut pipe)).await;
        pipe.close().await;
        result.context("OpenCode did not confirm the offline session")??;
    }
    Ok(())
}

async fn empty_session(pipe: &mut Pipe) -> Result<()> {
    greet(pipe).await?;
    let cwd = "/tmp/checkout";
    let created = call(pipe, 2, "session/new", json!({"cwd":cwd,"mcpServers":[]})).await?;
    let id = created["sessionId"]
        .as_str()
        .filter(|s| identifier(s))
        .context("Missing OpenCode session ID")?;
    let free = values(option(&created, "model"))
        .filter_map(|m| m["value"].as_str())
        .find(|m| m.starts_with("opencode/") && included(m))
        .context("The installed client has no free model in its offline catalog")?;
    let selected = set(pipe, 3, id, "model", free).await?;
    assert_eq!(
        option(&selected, "mode").context("Missing build mode")?["currentValue"],
        "build"
    );
    if efforts(&selected).iter().any(|e| e == "high") {
        set(pipe, 4, id, "effort", "high").await?;
    }
    call(pipe, 5, "session/close", json!({"sessionId":id})).await?;
    let reopened = call(
        pipe,
        6,
        "session/resume",
        json!({"sessionId":id,"cwd":cwd,"mcpServers":[]}),
    )
    .await?;
    assert_eq!(
        option(&reopened, "model").context("Missing resumed model")?["currentValue"],
        free
    );
    call(pipe, 7, "session/close", json!({"sessionId":id})).await?;
    call(pipe, 8, "session/delete", json!({"sessionId":id})).await?;
    Ok(())
}
