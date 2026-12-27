//! Discovery is limited to one explicitly selected extension on this pipe.
//! Do not enumerate unrelated servers, install dependencies, or persist roots.
use super::*;

pub(super) async fn skill(pipe: &mut Pipe, cwd: &Path, name: &str, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path.canonicalize().is_ok_and(|p| p == path)
            && path.file_name().is_some_and(|p| p == "SKILL.md")
            && path.is_file(),
        "Expected the selected skill's canonical SKILL.md path"
    );
    let base = path.parent().context("Expected a skill directory")?;
    ensure!(
        base != cwd && !cwd.starts_with(base),
        "Choose a dedicated skill directory"
    );
    if !path.starts_with(cwd) {
        // Extra roots are recursive user-scope discovery. Pass only the one
        // selected directory, never its parent or an entire plugin catalog.
        let root = base.to_owned();
        tokio::task::spawn_blocking(move || validate_root(root)).await??;
        call(
            pipe,
            22,
            "skills/extraRoots/set",
            json!({"extraRoots":[base]}),
        )
        .await?;
    }
    let list = call(
        pipe,
        23,
        "skills/list",
        json!({"cwds":[cwd], "forceReload":true}),
    )
    .await?;
    let matching = array(&list["data"])
        .iter()
        .filter(|entry| entry["cwd"] == json!(cwd))
        .flat_map(|entry| array(&entry["skills"]))
        .filter(|skill| {
            skill["path"].as_str().is_some_and(|s| Path::new(s) == path)
                && skill["name"] == name
                && skill["enabled"] == true
        })
        .count();
    ensure!(
        matching == 1,
        "The selected Codex skill is disabled, ambiguous or unavailable in this project."
    );
    Ok(())
}

fn validate_root(root: PathBuf) -> Result<()> {
    let mut dirs = vec![root.clone()];
    let mut visited = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            visited += 1;
            ensure!(
                visited <= 1024,
                "Choose a smaller dedicated skill directory"
            );
            let ty = entry.file_type()?;
            ensure!(
                !ty.is_symlink() && (ty.is_dir() || ty.is_file()),
                "A selected skill contains a link or special file"
            );
            if ty.is_dir() {
                dirs.push(entry.path());
            } else {
                ensure!(
                    dir == root || entry.file_name() != "SKILL.md",
                    "Choose a single skill without nested skills"
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn mcp(pipe: &mut Pipe, thread: &str, server: &str, tool: &str) -> Result<()> {
    let result = timeout(
        Duration::from_secs(10),
        call(
            pipe,
            24,
            "mcpServerStatus/list",
            json!({"threadId":thread, "serverName":server, "detail":"toolsAndAuthOnly"}),
        ),
    )
    .await
    .context("MCP startup timed out. Check the selected server before trying again.")?
    .map_err(|_| {
        anyhow::anyhow!(
            "Could not verify the selected MCP server. Check its configuration and sign-in."
        )
    })?;
    let [entry] = array(&result["data"]) else {
        bail!("The selected MCP server is missing or ambiguous.");
    };
    ensure!(
        entry["name"] == server
            && entry["runtimeStatus"] == "connected"
            && entry["toolsError"].is_null()
            && entry["httpOrigin"].is_null()
            && entry["pluginId"].is_null()
            && entry["environmentId"].is_null()
            && result["nextCursor"].is_null()
            && entry["tools"].as_object().is_some_and(
                |tools| tools.len() == 1 && tools.get(tool).is_some_and(|t| t["name"] == tool)
            ),
        "The selected MCP server or tool is unavailable. Check its configuration and sign-in."
    );
    Ok(())
}
