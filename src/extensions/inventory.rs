use super::{Config, Entry, Provider, Selection, Server, Target, payload};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

const MAX_SOURCES: usize = 64;
const MAX_ENTRIES: usize = 256;

/// Paths in the allowlist are absolute. Plugin manifests are the only source
/// allowed to contribute relative paths, always inside that plugin.
pub(super) fn read(root: &Path, config: &Config) -> Result<Vec<Entry>> {
    ensure!(
        config.skills.len() + config.plugins.len() + config.mcp.len() <= MAX_SOURCES,
        "Limit a profile to 64 extension sources"
    );
    let mut list = Inventory {
        root,
        entries: Vec::new(),
    };
    for path in &config.skills {
        list.skill(None, path);
    }
    for server in &config.mcp {
        list.server(None, server);
    }
    for path in &config.plugins {
        if let Err(error) = list.plugin(path) {
            list.unavailable("Plugin", path, error);
        }
    }
    ensure!(
        list.entries.len() <= MAX_ENTRIES,
        "Limit a profile to 256 extension entries"
    );
    let mut counts = HashMap::new();
    for entry in &list.entries {
        if entry.selection.is_some() {
            *counts
                .entry(entry.title.to_ascii_lowercase())
                .or_insert(0_u32) += 1;
        }
    }
    for entry in &mut list.entries {
        if entry.selection.is_some() && counts[&entry.title.to_ascii_lowercase()] > 1 {
            entry.detail = "Ambiguous extension name. Remove duplicates from this profile.".into();
            entry.selection = None;
        }
    }
    Ok(list.entries)
}

struct Inventory<'a> {
    root: &'a Path,
    entries: Vec<Entry>,
}

impl Inventory<'_> {
    fn available(
        &mut self,
        plugin: Option<&str>,
        target: Target,
        fingerprint: blake3::Hash,
        detail: String,
    ) {
        let kind = match (plugin, &target) {
            (None, Target::Skill { .. }) => "Skill",
            (None, Target::Mcp { .. }) => "MCP",
            (Some(_), Target::Skill { .. }) => "Plugin skill",
            (Some(_), Target::Mcp { .. }) => "Plugin MCP",
        };
        let selection = Selection {
            root: self.root.to_owned(),
            provider: Provider::Codex,
            source: plugin.map(String::from),
            target,
            fingerprint,
            snapshot: None,
        };
        self.entries.push(Entry {
            title: selection.title(),
            kind: kind.into(),
            detail,
            selection: Some(selection),
        });
    }

    fn unavailable(&mut self, kind: &str, path: &Path, error: anyhow::Error) {
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|s| valid_name(s))
            .unwrap_or("local extension");
        self.entries.push(Entry {
            title: format!("{kind} · {file}"),
            kind: "Unavailable".into(),
            detail: error.to_string(),
            selection: None,
        });
    }

    fn skill(&mut self, plugin: Option<&str>, path: &Path) {
        let result = (|| {
            let parent = path
                .parent()
                .context("Select a dedicated skill directory")?;
            ensure!(
                !self.root.starts_with(parent) && path.file_name().is_some_and(|s| s == "SKILL.md"),
                "Select a dedicated skill directory containing SKILL.md"
            );
            let data = payload::bytes(path, payload::MAX_TEXT)?;
            let name = skill_name(&data)?;
            let digest = payload::skill(path, None)?;
            self.available(
                plugin,
                Target::Skill {
                    name,
                    path: path.to_owned(),
                },
                digest,
                format!("Use this skill for one message · {}", path.display()),
            );
            Ok(())
        })();
        if let Err(error) = result {
            self.unavailable("Skill", path, error);
        }
    }

    fn server(&mut self, plugin: Option<&str>, server: &Server) {
        let result = (|| {
            ensure!(
                valid_name(&server.name)
                    && !server.name.starts_with("codex_")
                    && (1..=32).contains(&server.tools.len())
                    && server.tools.iter().all(|tool| valid_name(tool)),
                "Use one local server name and 1–32 explicit tool names"
            );
            let digest = payload::executable(&server.command, None)?;
            for tool in &server.tools {
                self.available(
                    plugin,
                    Target::Mcp {
                        server: server.name.clone(),
                        tool: tool.clone(),
                        command: server.command.clone(),
                    },
                    digest,
                    format!(
                        "Starts offline · Each call needs approval · {}",
                        server.command.display()
                    ),
                );
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.unavailable("MCP", &server.command, error);
        }
    }

    fn plugin(&mut self, root: &Path) -> Result<()> {
        payload::canonical(root)?;
        ensure!(
            root.is_dir() && !self.root.starts_with(root),
            "Choose a dedicated plugin directory"
        );
        let portable = root.join("plugin.json");
        let legacy = root.join(".codex-plugin/plugin.json");
        let manifest = if portable.try_exists()? {
            &portable
        } else {
            &legacy
        };
        let data = json(manifest)?;
        let name = data["name"]
            .as_str()
            .filter(|s| valid_name(s))
            .context("Invalid plugin name")?;
        let initial_count = self.entries.len();
        let openai = &data["extensions"]["com.openai"];
        let skills = data.get("skills").or_else(|| openai.get("skills"));
        if skills.is_some() || root.join("skills").try_exists()? {
            let result = (|| {
                let folder = match skills {
                    None => root.join("skills"),
                    Some(v) => inside(root, v.as_str().context("Use a local skills directory")?)?,
                };
                payload::canonical(&folder)?;
                let mut paths = Vec::new();
                for child in fs::read_dir(&folder)? {
                    ensure!(paths.len() < MAX_SOURCES, "Too many plugin skills");
                    let path = child?.path();
                    paths.push(path);
                }
                paths.sort();
                for dir in paths {
                    if dir.is_dir() {
                        self.skill(Some(name), &dir.join("SKILL.md"));
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.unavailable("Plugin skills", root, error);
            }
        }
        let mcp = data.get("mcpServers").or_else(|| openai.get("mcpServers"));
        let path = if manifest == &portable {
            "mcp.json"
        } else {
            ".mcp.json"
        };
        if mcp.is_some() || root.join(path).try_exists()? {
            let result = (|| {
                let config = match mcp {
                    None => json(&root.join(path))?,
                    Some(Value::String(path)) => json(&inside(root, path)?)?,
                    Some(v) => v.clone(),
                };
                let servers = config
                    .get("mcpServers")
                    .unwrap_or(&config)
                    .as_object()
                    .context("Expected local MCP server entries")?;
                ensure!(servers.len() <= 16, "Too many plugin servers");
                for (id, value) in servers {
                    match plugin_server(root, id, value) {
                        Ok(server) => self.server(Some(name), &server),
                        Err(error) => self.unavailable("Plugin MCP", root, error),
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.unavailable("Plugin MCP", root, error);
            }
        }
        if data.get("hooks").is_some()
            || data.get("apps").is_some()
            || openai.get("hooks").is_some()
            || openai.get("apps").is_some()
        {
            self.unavailable(
                "Plugin",
                root,
                anyhow::anyhow!("Plugin hooks and apps are disabled"),
            );
        }
        ensure!(
            self.entries.len() > initial_count,
            "This plugin has no supported local skills or MCP tools"
        );
        Ok(())
    }
}

fn inside(root: &Path, value: &str) -> Result<PathBuf> {
    let relative = value
        .strip_prefix("./")
        .context("Use ./ paths inside the plugin")?;
    let path = root.join(relative);
    ensure!(
        path.starts_with(root) && path != root,
        "Plugin paths must stay inside the plugin"
    );
    payload::canonical(&path)?;
    Ok(path)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginServer {
    command: String,
    #[serde(default, rename = "type")]
    transport: Option<String>,
    #[serde(alias = "enabledTools")]
    enabled_tools: Vec<String>,
}

fn plugin_server(root: &Path, name: &str, value: &Value) -> Result<Server> {
    let server: PluginServer = serde_json::from_value(value.clone())
        .context("Only standalone local stdio servers with an enabled_tools list are supported")?;
    ensure!(
        server.transport.as_deref().is_none_or(|t| t == "stdio"),
        "Only local stdio servers are supported"
    );
    Ok(Server {
        name: name.into(),
        command: inside(root, &server.command)?,
        tools: server.enabled_tools,
    })
}

fn json(path: &Path) -> Result<Value> {
    let bytes = payload::bytes(path, payload::MAX_TEXT)?;
    serde_json::from_slice(&bytes).context("Invalid local plugin manifest")
}

fn valid_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn skill_name(data: &[u8]) -> Result<String> {
    // Deliberately recognize a small frontmatter subset. The installed client
    // remains authoritative for parsing and enabling the selected skill.
    let mut lines = std::str::from_utf8(data)
        .context("Use a UTF-8 skill")?
        .lines();
    ensure!(lines.next() == Some("---"), "Expected skill frontmatter");
    let mut name = None;
    for line in lines {
        if line == "---" {
            return name.context("Missing skill name");
        }
        if let Some(value) = line.strip_prefix("name:") {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            ensure!(
                name.is_none() && valid_name(value),
                "Ambiguous or unsupported skill name"
            );
            name = Some(value.to_owned());
        }
    }
    bail!("Expected complete skill frontmatter")
}
