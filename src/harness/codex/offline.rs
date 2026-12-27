//! Exercise the installed client with no account, checkout, model turn, or
//! network. Production arguments and registration are used unchanged.
use super::*;
use crate::extensions::{Config, Server};

const SERVER: &str = r#"#!/usr/bin/python3 -I
import json, os, sys
assert os.environ['HOME'] == '/tmp'
assert not os.path.exists('/home')
assert not os.path.exists('/state')
assert not os.path.exists('/work')
assert 'CODEX_HOME' not in os.environ
for line in sys.stdin:
    call = json.loads(line)
    if 'id' not in call: continue
    method = call.get('method')
    if method == 'initialize':
        result = {'protocolVersion':call['params']['protocolVersion'],'capabilities':{'tools':{}},
                  'serverInfo':{'name':'check','version':'1.0'}}
    elif method == 'tools/list':
        result = {'tools':[{'name':name,'description':'Return OK','inputSchema':{'type':'object','properties':{}}}
                  for name in ['check','ignored']]}
    elif method == 'tools/call':
        assert call['params']['name']=='check'
        result = {'content':[{'type':'text','text':'fixture ok'}]}
    else:
        result = {}
    print(json.dumps({'id':call['id'], 'jsonrpc':'2.0', 'result':result}),flush=True)
"#;

fn isolated_client(binary: &Path, home: &Path, state: &Path, turn: &Turn) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear()
        .args([
            "--die-with-parent",
            "--unshare-all",
            "--new-session",
            "--clearenv",
            "--setenv",
            "PATH",
            "/client:/usr/bin",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/lib",
            "/lib",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ])
        .arg("--ro-bind")
        .arg(binary)
        .arg("/client/codex");
    for name in ["codex-code-mode-host", "codex-exec-server"] {
        let path = binary.with_file_name(name);
        if path.is_file() {
            cmd.arg("--ro-bind")
                .arg(path)
                .arg(format!("/client/{name}"));
        }
    }
    for path in [&turn.cwd, home, state] {
        cmd.arg("--bind").arg(path).arg(path);
    }
    cmd.args(["--setenv", "HOME"])
        .arg(home)
        .args(["--setenv", "CODEX_HOME"])
        .arg(state)
        .arg("--chdir")
        .arg(&turn.cwd);
    crate::extensions::isolate(
        &mut cmd,
        &turn.cwd,
        home,
        state,
        turn.options.extension.as_ref(),
    )?;
    codex_arguments(&mut cmd);
    crate::extensions::configure(&mut cmd, turn)?;
    Ok(cmd)
}

async fn check_registration(pipe: &mut Pipe, turn: &Turn) -> Result<()> {
    call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
        }),
    )
    .await?;
    pipe.send(json!({"method":"initialized"})).await?;
    if let Some((name, path)) = &turn.options.skill {
        extensions::skill(pipe, &turn.cwd, name, path).await?;
    }
    let skills = call(
        pipe,
        3,
        "skills/list",
        json!({"cwds":[turn.cwd],"forceReload":true}),
    )
    .await?;
    let list = array(&skills["data"][0]["skills"]);
    assert_eq!(list.len(), usize::from(turn.options.skill.is_some()));
    if let Some((server, tool)) = &turn.options.mcp {
        let id = start_thread(pipe, turn).await?;
        extensions::mcp(pipe, &id, server, tool).await?;
        assert!(extensions::mcp(pipe, &id, "missing", tool).await.is_err());
        let reply = call(
            pipe,
            6,
            "mcpServer/tool/call",
            json!({
                "threadId":id, "server":server, "tool":tool, "arguments":{}
            }),
        )
        .await?;
        assert_eq!(reply["content"][0]["text"], "fixture ok");
    }
    Ok(())
}

#[tokio::test]
async fn installed_codex_offline_local_skill_and_isolated_stdio_tool() -> Result<()> {
    if !installed(Provider::Codex)
        || !Path::new("/usr/bin/bwrap").is_file()
        || !Path::new("/usr/bin/python3").is_file()
    {
        eprintln!("Offline client fixture requires Codex, Bubblewrap and Python 3");
        return Ok(());
    }
    if !Command::new("/usr/bin/bwrap")
        .env_clear()
        .args([
            "--unshare-all",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/lib",
            "/lib",
            "--",
            "/usr/bin/true",
        ])
        .stderr(Stdio::null())
        .status()
        .await?
        .success()
    {
        eprintln!("Offline client fixture requires Linux user and network namespaces");
        return Ok(());
    }
    let binary = find(Provider::Codex)?.canonicalize()?;
    let dir = tempfile::tempdir()?;
    let work = dir.path().join("work");
    let state = dir.path().join("state");
    let home = dir.path().join("home");
    for folder in [&home, &work, &state] {
        fs::create_dir(folder)?;
    }
    fs::create_dir(work.join(".git"))?;
    fs::create_dir(work.join(".codex"))?;
    fs::write(work.join(".codex/config.toml"), "invalid content is masked")?;
    for base in [&home, &work] {
        let folder = base.join(".agents/skills/ignored");
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("SKILL.md"),
            "---\nname: ignored\ndescription: hidden\n---\nDo nothing",
        )?;
    }
    let skill = work.join(".agents/skills/selected");
    fs::create_dir(&skill)?;
    let skill = skill.join("SKILL.md");
    fs::write(
        &skill,
        "---\nname: selected\ndescription: Check a fixture\n---\nDo nothing",
    )?;
    let command = work.join("check");
    fs::write(&command, SERVER)?;
    fs::set_permissions(&command, fs::Permissions::from_mode(0o700))?;
    let config = Config {
        skills: vec![skill],
        mcp: vec![Server {
            name: "local".into(),
            command,
            tools: vec!["check".into()],
        }],
        ..Default::default()
    };
    let entries = crate::extensions::discover(&work, Provider::Codex, &config)?;
    assert_eq!(entries.len(), 2);
    for entry in entries {
        let mut turn = Turn {
            provider: Provider::Codex,
            cwd: work.clone(),
            prompt: String::new(),
            session: None,
            model: "gpt-5.4".into(),
            effort: "high".into(),
            images: vec![],
            options: Default::default(),
        };
        let selection = entry.selection.context(entry.detail)?;
        crate::extensions::prepare(&mut turn, &selection, &config)?;
        let mut cmd = isolated_client(&binary, &home, &state, &turn)?;
        let mut pipe = Pipe::spawn(&mut cmd)?;
        let result = timeout(
            Duration::from_secs(20),
            check_registration(&mut pipe, &turn),
        )
        .await;
        pipe.close().await;
        result.context("Offline client stalled")??;
    }
    Ok(())
}
