use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn turn(root: &Path) -> Turn {
    Turn {
        provider: Provider::Codex,
        cwd: root.to_owned(),
        prompt: "Check".into(),
        session: None,
        model: "test".into(),
        effort: "high".into(),
        images: vec![],
        options: Default::default(),
    }
}

fn skill(base: &Path, name: &str) -> PathBuf {
    let path = base.join(name).join("SKILL.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        format!("---\nname: '{name}'\ndescription: Check\n---\nRead only"),
    )
    .unwrap();
    path
}

fn executable(root: &Path) -> PathBuf {
    let path = root.join("check");
    fs::write(&path, "#!/usr/bin/python3 -I\nprint('ok')\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn selected(root: &Path, config: &Config) -> Selection {
    let mut list = discover(root, Provider::Codex, config).unwrap();
    assert_eq!(list.len(), 1);
    list.pop().unwrap().selection.unwrap()
}

#[test]
fn no_repo_autoload_and_unsupported_providers_are_explicit() {
    let work = tempfile::tempdir().unwrap();
    let path = skill(&work.path().join(".agents/skills"), "check");
    let empty = discover(work.path(), Provider::Codex, &Config::default()).unwrap();
    assert_eq!(empty.len(), 1);
    assert!(empty[0].selection.is_none() && empty[0].detail.contains("profile"));
    let config = Config {
        skills: vec![path],
        ..Default::default()
    };
    for provider in [Provider::Claude, Provider::OpenCode] {
        let list = discover(work.path(), provider, &config).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].selection.is_none() && list[0].detail.contains("Disabled"));
    }
    assert_eq!(selected(work.path(), &config).title(), "$check");
}

#[test]
fn selection_binds_project_provider_contents_and_profile_for_one_message() {
    let work = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let path = skill(work.path(), "notes");
    let data = path.with_file_name("data.txt");
    fs::write(&data, b"old").unwrap();
    let config = Config {
        skills: vec![path.clone()],
        ..Default::default()
    };
    let choice = selected(work.path(), &config);
    let mut message = turn(work.path());
    assert!(prepare(&mut message, &choice, &Config::default()).is_err());
    assert!(prepare(&mut turn(other.path()), &choice, &config).is_err());
    message.provider = Provider::Claude;
    assert!(prepare(&mut message, &choice, &config).is_err());
    message.provider = Provider::Codex;
    message.options.operation = NativeOperation::Compact;
    assert!(prepare(&mut message, &choice, &config).is_err());
    message.options.operation = NativeOperation::Message;
    fs::write(&data, b"new").unwrap();
    assert!(prepare(&mut message, &choice, &config).is_err());
    let fresh = selected(work.path(), &config);
    prepare(&mut message, &fresh, &config).unwrap();
    assert!(prepare(&mut message, &fresh, &config).is_err());
    let (name, snapshot) = message.options.skill.clone().unwrap();
    assert_eq!(name, "notes");
    assert_ne!(snapshot, path);
    fs::write(&data, b"changed after confirmation").unwrap();
    assert_eq!(
        fs::read(snapshot.with_file_name("data.txt")).unwrap(),
        b"new"
    );
    let mut cmd = Command::new("codex");
    configure(&mut cmd, &message).unwrap();
    assert!(
        cmd.as_std()
            .get_args()
            .eq(["-c", "skills.include_instructions=true"])
    );
    drop(message);
    assert!(!snapshot.exists());
}

#[test]
fn unavailable_links_nested_skills_and_ambiguous_names_leave_other_entries_usable() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let available = skill(root, "safe");
    let linked = skill(root, "linked");
    symlink(&available, linked.with_file_name("other")).unwrap();
    let nested = skill(root, "nested");
    skill(nested.parent().unwrap(), "another");
    let duplicate = skill(root, "double");
    let config = Config {
        skills: vec![available, linked, nested, duplicate.clone(), duplicate],
        ..Default::default()
    };
    let list = discover(root, Provider::Codex, &config).unwrap();
    assert_eq!(list.len(), 5);
    assert_eq!(list.iter().filter(|e| e.selection.is_some()).count(), 1);
    assert_eq!(list[0].title, "$safe");
    assert!(list[4].detail.contains("Ambiguous"));
}

#[test]
fn mcp_requires_a_single_validated_tool_and_an_isolated_stdio_command() {
    let work = tempfile::tempdir().unwrap();
    let command = executable(work.path());
    let profile = format!(
        "[[mcp]]\nname='local'\ncommand='{}'\ntools=['check']\n",
        command.display()
    );
    let config: Config = toml::from_str(&profile).unwrap();
    assert!(toml::from_str::<Config>(&format!("{profile}env={{SECRET='no'}}")).is_err());
    let choice = selected(work.path(), &config);
    let mut message = turn(work.path());
    prepare(&mut message, &choice, &config).unwrap();
    assert!(message.prompt.contains("check") && message.prompt.contains("local"));
    assert!(message.prompt.ends_with("One call is authorized."));
    let entry = discover(work.path(), Provider::Codex, &config)
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        entry
            .description(true)
            .starts_with("One offline call with your approval · ")
    );
    let mut interactive = turn(work.path());
    interactive.options.interactive = true;
    prepare(&mut interactive, &choice, &config).unwrap();
    assert!(
        interactive
            .prompt
            .ends_with("One call is available with explicit approval.")
    );
    let mut cmd = Command::new("codex");
    configure(&mut cmd, &message).unwrap();
    let args = cmd.as_std().get_args().collect::<Vec<_>>();
    assert_eq!(args[0], "-c");
    let table = toml::from_str::<toml::Value>(args[1].to_str().unwrap()).unwrap();
    let server = &table["mcp_servers"]["local"];
    assert_eq!(server["command"].as_str(), Some("/usr/bin/bwrap"));
    assert_eq!(
        server["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(server["enabled_tools"].as_array().unwrap().len(), 1);
    let args = server["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(toml::Value::as_str)
        .collect::<Vec<_>>();
    for flag in ["--unshare-all", "--clearenv", "--die-with-parent"] {
        assert!(args.contains(&flag));
    }
    assert!(!args.contains(&command.to_str().unwrap()));
    assert!(!args.contains(&work.path().to_str().unwrap()));
    message.options.mcp = Some(("local".into(), "other".into()));
    assert!(configure(&mut cmd, &message).is_err());
    message.options.extension = None;
    assert!(configure(&mut cmd, &message).is_err());
}

#[test]
fn a_plugin_contributes_only_separately_selected_local_capabilities() {
    let work = tempfile::tempdir().unwrap();
    let plugin = work.path().join("plugin");
    let folder = plugin.join(".codex-plugin");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("plugin.json"),
        r#"{"name":"sample","skills":"./skills/","mcpServers":"./.mcp.json","hooks":{}}"#,
    )
    .unwrap();
    skill(&plugin.join("skills"), "notes");
    executable(&plugin);
    fs::write(
        plugin.join(".mcp.json"),
        r#"{"mcpServers":{
        "local":{"type":"stdio","command":"./check","enabled_tools":["check"]},
        "remote":{"url":"https://example.invalid","env":{"SECRET":"HIDDEN"}},
        "escape":{"command":"./../check","enabled_tools":["bad"]}
    }}"#,
    )
    .unwrap();
    executable(work.path());
    let config = Config {
        plugins: vec![plugin],
        ..Default::default()
    };
    let entries = discover(work.path(), Provider::Codex, &config).unwrap();
    let names = entries
        .iter()
        .filter_map(|e| e.selection.as_ref().map(Selection::title))
        .collect::<Vec<_>>();
    assert_eq!(names, ["sample / $notes", "sample / local · check"]);
    assert_eq!(entries.iter().filter(|e| e.selection.is_none()).count(), 3);
    assert!(!format!("{entries:?}").contains("HIDDEN"));
    let mut message = turn(work.path());
    prepare(
        &mut message,
        entries[0].selection.as_ref().unwrap(),
        &config,
    )
    .unwrap();
    assert!(message.options.skill.is_some() && message.options.mcp.is_none());
}

#[test]
fn unsupported_server_settings_and_changed_payload_fail_closed() {
    let work = tempfile::tempdir().unwrap();
    let command = executable(work.path());
    let mut config = Config {
        mcp: vec![Server {
            name: "local".into(),
            command: command.clone(),
            tools: vec!["check".into()],
        }],
        ..Default::default()
    };
    let choice = selected(work.path(), &config);
    fs::write(&command, "#!/usr/bin/python3 -I\nraise SystemExit(1)\n").unwrap();
    assert!(prepare(&mut turn(work.path()), &choice, &config).is_err());
    for name in ["codex_apps", "bad.name", "a=b", "tool \"name\"", "", "-bad"] {
        config.mcp[0].name = name.into();
        assert!(
            discover(work.path(), Provider::Codex, &config).unwrap()[0]
                .selection
                .is_none()
        );
    }
    config.mcp[0].name = "local".into();
    fs::set_permissions(&command, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        discover(work.path(), Provider::Codex, &config).unwrap()[0]
            .selection
            .is_none()
    );
}

#[test]
fn credential_files_are_excluded_before_a_skill_or_plugin_can_be_copied() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join("plugin");
    let file = skill(&plugin.join("skills"), "check");
    fs::write(plugin.join("plugin.json"), r#"{"name":"fixture"}"#).unwrap();
    let config = Config {
        skills: vec![file.clone()],
        plugins: vec![plugin],
        ..Default::default()
    };
    let entries = discover(root.path(), Provider::Codex, &config).unwrap();
    assert_eq!(entries.len(), 2);
    for name in [
        "secrets.toml",
        "auth.json",
        "service-account.json",
        "tls.pem",
        ".env",
        "id_ed25519",
    ] {
        let path = file.with_file_name(name);
        fs::write(&path, "SENTINEL").unwrap();
        let hidden = discover(root.path(), Provider::Codex, &config).unwrap();
        assert!(
            hidden.iter().all(|entry| entry.selection.is_none()),
            "{name}"
        );
        assert!(!format!("{hidden:?}").contains("SENTINEL"));
        for entry in &entries {
            assert!(
                prepare(
                    &mut turn(root.path()),
                    entry.selection.as_ref().unwrap(),
                    &config
                )
                .is_err()
            );
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn machine_mcp_registration_blocks_inheritance_without_disclosing_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let profile = dir.path().join("config.toml");
    check_system_servers(&profile)?;
    fs::write(&profile, "model='example'\n[mcp_servers]\n")?;
    check_system_servers(&profile)?;
    for contents in [
        "[mcp_servers.personal]\ncommand='private-command'\n",
        "[profiles.work.mcp_servers.personal]\ncommand='private-command'\n",
        "model=private-command\n",
    ] {
        fs::write(&profile, contents)?;
        let error = check_system_servers(&profile).unwrap_err();
        assert!(!format!("{error:#}").contains("private-command"));
        assert_eq!(fs::read_to_string(&profile)?, contents);
    }
    Ok(())
}
