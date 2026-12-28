//! Profile-specific discovery is kept out of the review engine.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
#[cfg(test)]
use std::fs;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

pub(crate) mod git;
mod identity;
pub(crate) use identity::Checkout;
mod inventory;
mod profile_source;
pub(crate) use profile_source::ProfileSource;
mod references;
mod sensitive;
pub(crate) use sensitive::sensitive;
pub(crate) mod source;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub path: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub inventory: PathBuf,
    #[serde(default)]
    pub references: Option<references::References>,
    #[serde(default = "default_preview")]
    pub preview: String,
    #[serde(default)]
    pub standalone_html: bool,
    #[serde(default)]
    pub initial: String,
    #[serde(default)]
    pub candidate: Option<PathBuf>,
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub ready: Option<String>,
    #[serde(default)]
    pub visual_target: Option<String>,
    #[serde(default)]
    pub routes: std::collections::BTreeMap<String, Route>,
    pub dark: Option<String>,
    pub light: Option<String>,
    #[serde(default)]
    pub checks: crate::checks::Checks,
    #[serde(default)]
    pub agents: Agents,
    #[serde(default)]
    pub extensions: crate::extensions::Config,
    #[serde(default)]
    pub ui: ProjectUi,
}

fn default_preview() -> String {
    "/{slug}".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectUi {
    pub components: bool,
    pub components_label: String,
    pub chat_placeholder: String,
    pub welcome: String,
}

impl Default for ProjectUi {
    fn default() -> Self {
        Self {
            components: false,
            components_label: "Components".into(),
            chat_placeholder: String::new(),
            welcome: String::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Agents {
    /// Opt in per trusted profile when a project needs interactive tool review.
    pub ask_for_permissions: bool,
    pub max_workers: usize,
    pub codex_model: String,
    pub codex_effort: String,
    pub claude_model: String,
    pub claude_effort: String,
    /// Empty until chosen: a Go plan has no model that is always included.
    pub opencode_model: String,
    pub opencode_effort: String,
    pub instructions: String,
}
impl Agents {
    /// Zero means no profile cap. Semaphore permits do not allocate per worker.
    pub(crate) fn worker_capacity(&self) -> usize {
        match self.max_workers {
            0 => tokio::sync::Semaphore::MAX_PERMITS,
            cap => cap,
        }
    }

    /// The model and effort a new session uses unless its owner picks others.
    pub fn default_for(&self, provider: crate::harness::Provider) -> (&str, &str) {
        use crate::harness::Provider;
        match provider {
            Provider::Codex => (&self.codex_model, &self.codex_effort),
            Provider::Claude => (&self.claude_model, &self.claude_effort),
            Provider::OpenCode => (&self.opencode_model, &self.opencode_effort),
        }
    }
}
impl Default for Agents {
    fn default() -> Self {
        Self {
            ask_for_permissions: false,
            max_workers: 0,
            codex_model: "gpt-6.2-astra".into(),
            codex_effort: "high".into(),
            claude_model: "claude-opus-5-6".into(),
            claude_effort: "high".into(),
            opencode_model: String::new(),
            opencode_effort: "default".into(),
            instructions: String::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub slug: String,
    pub title: String,
    pub group: String,
    #[serde(default)]
    pub description: String,
    /// Only a trusted profile can opt in to reading a reference map.
    #[serde(skip)]
    pub reference: Option<Reference>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reference {
    pub provider: String,
    pub title: String,
    pub href: String,
}

#[derive(Clone, Debug)]
pub struct Project {
    pub profile: Option<Profile>,
    pub items: Vec<Item>,
    pub bases: Vec<(String, String)>,
    checkout: Option<Checkout>,
    profile_source: Option<ProfileSource>,
    state_id: Option<String>,
    // Keep retired slots intact for active work, history and later restoration.
    removed: HashSet<usize>,
}

pub fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    git::list(root, args)
}
pub fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(root, args)?)?.trim().to_owned())
}
pub fn slug_ok(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 100
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains(['\\', '"', '<', '>', '&', '\n', '\r'])
}
impl Profile {
    pub fn path(&self, item: &Item) -> String {
        self.routes
            .get(&item.slug)
            .map(|r| &r.path)
            .unwrap_or(&self.preview)
            .replace("{slug}", &item.slug)
    }
    pub fn title<'a>(&'a self, item: &'a Item) -> &'a str {
        self.routes
            .get(&item.slug)
            .and_then(|r| r.title.as_deref())
            .unwrap_or(&item.title)
    }
}
impl Project {
    pub fn name(&self) -> &str {
        self.profile.as_ref().map_or("Sample project", |p| &p.name)
    }
    /// Path key used by the original checkout and by the identity marker.
    pub fn root_id(root: &Path) -> String {
        blake3::hash(root.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string()
    }
    pub fn id(&self) -> String {
        if let Some(id) = &self.state_id {
            return id.clone();
        }
        match &self.profile {
            Some(p) => Self::root_id(&p.root),
            None => "demo".into(),
        }
    }
    pub fn demo() -> Self {
        Self {
            profile: None,
            checkout: None,
            profile_source: None,
            state_id: None,
            items: vec![Item {
                reference: None,
                slug: "signal".into(),
                title: "Signal mixer".into(),
                group: "Fixture".into(),
                description: "Compare a stepped control with a fine control. Each preview runs its own source and keeps its own mix.".into(),
            }],
            bases: vec![("Original".into(), "demo".into())],
            removed: HashSet::new(),
        }
    }
    pub fn folder(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let name = root
            .file_name()
            .context("Select a Git project root")?
            .to_string_lossy()
            .into_owned();
        Self::open(Profile {
            name,
            root,
            preview: default_preview(),
            ..Profile::default()
        })
    }
    pub fn load(file: &Path) -> Result<Self> {
        let (source, text) =
            ProfileSource::load(file).with_context(|| format!("Read {}", file.display()))?;
        let mut project = Self::open(toml::from_str(&text)?)?;
        project.profile_source = Some(source);
        Ok(project)
    }
    pub(crate) fn profile_source(&self) -> Option<ProfileSource> {
        self.profile_source.clone()
    }
    fn open(mut p: Profile) -> Result<Self> {
        ensure!(
            p.agents.max_workers <= tokio::sync::Semaphore::MAX_PERMITS,
            "Worker count exceeds the supported range"
        );
        p.checks.validate()?;
        p.root = p.root.canonicalize()?;
        ensure!(
            p.root.is_absolute() && p.root.join(".git").exists(),
            "Select a Git project root"
        );
        let checkout = Checkout::read(&p.root)?;
        ensure!(
            valid_path(&p.preview)
                && p.preview.contains("{slug}")
                && p.routes
                    .iter()
                    .all(|(slug, r)| slug_ok(slug) && valid_path(&r.path)),
            "Invalid preview path"
        );
        ensure!(
            p.light.is_some() == p.dark.is_some(),
            "Specify both theme selectors or neither"
        );
        if let Some(dir) = &mut p.candidate {
            *dir = dir.canonicalize()?;
            ensure!(
                dir.join(".git").exists(),
                "Candidate must be a Git project root"
            );
        }
        let items = p.read_inventory()?;
        let log = git_text(
            &p.root,
            &[
                "log",
                "--no-show-signature",
                "--first-parent",
                "-12",
                "--format=%H %s",
            ],
        )?;
        let bases = log
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(sha, _)| {
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .enumerate()
            .map(|(i, (sha, msg))| {
                let label = if i == 0 {
                    "HEAD".to_string()
                } else {
                    format!("HEAD~{i}")
                };
                (
                    format!("{label}  ·  {}  {}", &sha[..7], msg),
                    sha.to_string(),
                )
            })
            .collect::<Vec<_>>();
        ensure!(!bases.is_empty(), "A committed baseline is required");
        Ok(Self {
            profile: Some(p),
            checkout: Some(checkout),
            profile_source: None,
            state_id: None,
            items,
            bases,
            removed: HashSet::new(),
        })
    }
}

impl Item {
    fn order(&self) -> (String, String) {
        (self.title.to_lowercase(), self.slug.clone())
    }

    pub fn is_chat(&self) -> bool {
        self.slug.starts_with("@chat-")
    }
    pub fn chat(slug: String) -> Result<Self> {
        uuid::Uuid::parse_str(
            slug.strip_prefix("@chat-")
                .context("Invalid conversation")?,
        )?;
        Ok(Self {
            slug,
            title: "New chat".into(),
            group: "Conversation".into(),
            description: String::new(),
            reference: None,
        })
    }
}
impl Project {
    pub fn show_components(&self) -> bool {
        self.profile.as_ref().is_none_or(|p| p.ui.components)
    }

    pub fn is_available(&self, index: usize) -> bool {
        index < self.items.len() && !self.removed.contains(&index)
    }

    fn component_indices(&self) -> impl Iterator<Item = usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(i, item)| !item.is_chat() && self.is_available(*i))
            .map(|(i, _)| i)
    }

    pub fn components(&self) -> impl Iterator<Item = usize> {
        let mut visible: Vec<_> = self.component_indices().collect();
        visible.sort_by_cached_key(|&i| self.items[i].order());
        visible.into_iter()
    }

    /// Merge a validated catalog by slug. Only brand-new slots are returned.
    /// Never reuse a retired slot for a different item, or move an open chat.
    pub fn merge_inventory(&mut self, fresh: Vec<Item>) -> Vec<usize> {
        let mut slots: HashMap<_, _> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.is_chat())
            .map(|(i, item)| (item.slug.clone(), i))
            .collect();
        let mut added = Vec::new();
        for item in fresh {
            if let Some(i) = slots.remove(&item.slug) {
                self.items[i] = item;
            } else {
                added.push(self.items.len());
                self.items.push(item);
            }
        }
        self.removed = slots.into_values().collect();
        added
    }
    pub fn push_chat(&mut self, slug: String) -> Result<usize> {
        ensure!(
            self.profile.is_some() && self.items.iter().all(|i| i.slug != slug),
            "Invalid conversation"
        );
        let i = self.items.len();
        self.items.push(Item::chat(slug)?);
        Ok(i)
    }
}
