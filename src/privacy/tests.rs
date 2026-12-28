use super::*;
use std::{fs, os::unix::fs::symlink};

fn synthetic_home() -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    let home = root.path();
    for path in [
        ".codex",
        ".claude",
        ".local/share/opencode",
        ".local/state/opencode",
        ".config/opencode",
        ".cache/opencode",
        ".cache/mark",
        ".local/state/mark",
        "custom/mark",
        "custom/opencode",
    ] {
        let dir = home.join(path);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("sentinel"), "fixture")?;
    }
    fs::write(home.join(".claude.json"), "fixture")?;
    fs::write(home.join("tool"), "executable fixture")?;
    Ok(root)
}

fn paths(home: &Path, provider: Option<Provider>) -> BTreeSet<PathBuf> {
    private_paths(home, provider, |v| {
        (v == "XDG_CACHE_HOME").then(|| home.join("custom"))
    })
}

#[test]
fn discovery_and_execution_keep_only_the_selected_provider_store() -> Result<()> {
    let dir = synthetic_home()?;
    let home = dir.path();
    for provider in [
        None,
        Some(Provider::Claude),
        Some(Provider::OpenCode),
        Some(Provider::Codex),
    ] {
        let masks = paths(home, provider);
        assert_eq!(
            masks.contains(&home.join(".codex")),
            provider != Some(Provider::Codex)
        );
        for file in [".claude", ".claude.json"] {
            assert_eq!(
                masks.contains(&home.join(file)),
                provider != Some(Provider::Claude)
            );
        }
        for file in [
            ".local/share/opencode",
            ".local/state/opencode",
            ".config/opencode",
            ".cache/opencode",
            "custom/opencode",
        ] {
            assert_eq!(
                masks.contains(&home.join(file)),
                provider != Some(Provider::OpenCode)
            );
        }
        assert!(masks.contains(&home.join("custom/mark")));
        assert!(masks.contains(&home.join(".cache/mark")));
        assert_eq!(
            masks.contains(&home.join(".local/state/mark")),
            provider.is_none()
        );
        assert!(!masks.contains(&home.join("tool")));
        let shared = private_paths(home, provider, |_| Some(home.join("shared")));
        assert_eq!(
            shared.contains(&home.join("shared/mark")),
            provider.is_none()
        );
    }
    Ok(())
}

#[test]
fn linked_or_overlapping_storage_is_rejected_without_touching_its_target() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path();
    let private = home.join(".codex");
    let other = home.join("unrelated");
    fs::create_dir(&other)?;
    fs::write(other.join("owner"), "unchanged")?;
    symlink(&other, &private)?;
    let mut cmd = Command::new("/usr/bin/bwrap");
    assert!(mask(&mut cmd, paths(home, None), None).is_err());
    assert_eq!(cmd.as_std().get_args().count(), 0);
    assert_eq!(fs::read_to_string(other.join("owner"))?, "unchanged");
    let home = synthetic_home()?;
    assert!(mask(&mut cmd, paths(home.path(), None), Some(home.path())).is_err());
    assert_eq!(cmd.as_std().get_args().count(), 0);
    Ok(())
}

#[test]
fn browser_environment_drops_injected_credentials_and_node_options() {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env("OPENAI_API_KEY", "fake")
        .env("ANTHROPIC_API_KEY", "fake")
        .env("NODE_OPTIONS", "fake");
    browser_environment(&mut cmd);
    let variables: Vec<_> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(name, v)| v.map(|_| name.to_string_lossy()))
        .collect();
    assert!(variables.iter().any(|name| name == "PATH"));
    assert!(!variables.iter().any(|name| matches!(
        name.as_ref(),
        "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" | "NODE_OPTIONS"
    )));
}

#[test]
#[ignore = "requires Bubblewrap and Linux user namespaces"]
fn anonymous_checks_and_reviews_see_only_their_own_nested_tree() -> Result<()> {
    let root = synthetic_home()?;
    let home = root.path();
    for selected in [
        None,
        Some(Provider::Claude),
        Some(Provider::Codex),
        Some(Provider::OpenCode),
    ] {
        let base = if selected.is_some() {
            ".cache/mark"
        } else {
            ".local/state/mark"
        };
        let out = home.join(base).join("active/tree");
        fs::create_dir_all(&out)?;
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin")
            .args([
                "--die-with-parent",
                "--unshare-pid",
                "--unshare-net",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
            ]);
        if selected.is_some() {
            cmd.arg("--tmpfs").arg(home.join(".local/state/mark"));
        }
        mask(&mut cmd, paths(home, selected), Some(&out))?;
        cmd.arg("--bind").arg(&out).arg(&out)
            .args(["--","/bin/sh","-ec", r#"
                cd "$HOME"
                test -f tool
                for p in .cache/mark .local/state/mark custom/mark; do
                    test ! -f "$p/sentinel"
                done
                test ! -w .cache/mark
                for p in .codex .claude .config/opencode .cache/opencode .local/share/opencode .local/state/opencode custom/opencode; do
                    case "$1:$p" in
                      Codex:.codex|Claude:.claude|OpenCode:*/opencode) test -f "$p/sentinel";;
                      *) test ! -f "$p/sentinel"; test ! -w "$p";;
                    esac
                done
                if test "$1" = Claude; then test -s .claude.json; else test ! -s .claude.json; fi
                echo ok > "$2/result"
                test ! -w "$2/.."
            "#, "fixture"])
            .arg(selected.map(|p|format!("{p:?}")).unwrap_or_default())
            .arg(&out);
        let result = cmd.into_std().output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read_to_string(out.join("result"))?, "ok\n");
    }
    assert_eq!(fs::read_to_string(home.join(".claude.json"))?, "fixture");
    assert_eq!(
        fs::read_to_string(home.join(".cache/mark/sentinel"))?,
        "fixture"
    );
    Ok(())
}
