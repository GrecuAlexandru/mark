//! Recent project references. Chat summaries are read from each project's
//! existing journals on demand and never copied into the project list.
use crate::{
    history,
    project::{Item, Project},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    io::{BufReader, ErrorKind},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub root: PathBuf,
    pub name: String,
    pub profile: Option<PathBuf>,
}

/// Only Mark's own configured file can supply defaults for a new folder.
/// Never discover configuration inside a project selected with the picker.
pub fn default_profile(root: &Path) -> Option<PathBuf> {
    let path = PathBuf::from("mark.local.toml");
    let profile: crate::project::Profile =
        toml::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    (profile.root.canonicalize().ok()? == root).then_some(path)
}

impl Entry {
    pub fn from_project(project: &Project, profile: Option<PathBuf>) -> Result<Self> {
        Self {
            root: project
                .profile
                .as_ref()
                .context("Select a local project")?
                .root
                .clone(),
            name: project.name().trim().to_owned(),
            profile,
        }
        .canonical()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && !self.name.chars().any(char::is_control),
            "Invalid project name"
        );
        for path in std::iter::once(&self.root).chain(&self.profile) {
            ensure!(
                path.is_absolute()
                    && path.to_str().is_some()
                    && !path.components().any(|c| c == Component::ParentDir),
                "Expected an absolute local path"
            );
        }
        Ok(())
    }

    fn canonical(&self) -> Result<Self> {
        let root = self
            .root
            .canonicalize()
            .with_context(|| format!("Find project {}", self.root.display()))?;
        ensure!(root.is_dir(), "Expected a project folder");
        let profile = self
            .profile
            .as_deref()
            .map(Path::canonicalize)
            .transpose()?;
        ensure!(
            profile.as_ref().is_none_or(|p| p.is_file()),
            "Expected a profile file"
        );
        let entry = Self {
            root,
            name: self.name.clone(),
            profile,
        };
        entry.validate()?;
        Ok(entry)
    }

    pub fn open(&self) -> Result<Project> {
        ensure!(
            &self.canonical()? == self,
            "Project location has changed. Add it again"
        );
        let project = match &self.profile {
            Some(path) => Project::load(path)?,
            None => Project::folder(&self.root)?,
        };
        ensure!(
            project
                .profile
                .as_ref()
                .is_some_and(|p| p.root == self.root),
            "This profile now opens another project. Add it again"
        );
        Ok(project)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedChat {
    pub slug: String,
    pub title: String,
}

fn state() -> Result<PathBuf> {
    history::private_dir("XDG_STATE_HOME", ".local/state")
}

pub fn list() -> Result<Vec<Entry>> {
    read(&state()?)
}

pub fn remember(entry: &Entry) -> Result<()> {
    update(&state()?, Change::Remember(entry))
}

pub fn forget(root: &Path) -> Result<()> {
    update(&state()?, Change::Forget(root))
}

/// Use the saved canonical root. A moved or disconnected checkout must never
/// redirect an inactive sidebar's lookup to the new occupant of a symlink.
pub fn saved_chats(root: &Path) -> Result<Vec<SavedChat>> {
    summaries(&state()?, root)
}

fn read(dir: &Path) -> Result<Vec<Entry>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("projects.json"))
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        other => other.context("Open the project list")?,
    };
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular project list"
    );
    let entries: Vec<Entry> =
        serde_json::from_reader(BufReader::new(file)).context("Read the project list")?;
    // A disconnected or moved checkout must remain removable.
    for entry in &entries {
        entry.validate()?;
    }
    Ok(entries)
}

enum Change<'a> {
    Remember(&'a Entry),
    Forget(&'a Path),
}

fn update(dir: &Path, change: Change<'_>) -> Result<()> {
    // Lock the directory, since the registry inode changes on each rename.
    let directory = File::open(dir)?;
    directory.lock()?;
    let mut entries = read(dir)?;
    match change {
        Change::Remember(entry) => {
            let mut new = entry.canonical()?;
            if new.profile.is_none()
                && let Some(previous) = entries
                    .iter()
                    .find(|e| e.root == new.root && e.profile.is_some())
            {
                new = previous.clone();
            }
            entries.retain(|e| e.root != new.root);
            entries.insert(0, new);
        }
        Change::Forget(root) => {
            let mut path = root.to_owned();
            if !entries.iter().any(|e| e.root == path)
                && let Ok(actual) = path.canonicalize()
            {
                path = actual;
            }
            let count = entries.len();
            entries.retain(|e| e.root != path);
            if count == entries.len() {
                return Ok(());
            }
        }
    }
    let file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(file.as_file(), &entries)?;
    file.as_file().sync_all()?;
    file.persist(dir.join("projects.json"))?;
    directory.sync_all()?;
    Ok(())
}

fn readonly(path: &Path) -> Result<Option<Connection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(path.is_file(), "Expected a workspace database");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags)?;
    // This is a sidebar lookup. Don't wait SQLite's default five seconds if
    // another Mark process holds an exclusive lock during workspace startup.
    db.busy_timeout(Duration::from_millis(50))?;
    Ok(Some(db))
}

fn chat(slug: String, text: &str) -> Option<SavedChat> {
    if text.trim().is_empty() || Item::chat(slug.clone()).is_err() {
        return None;
    }
    let title = text
        .split_whitespace()
        .take(80)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    Some(SavedChat { slug, title })
}

fn summaries(dir: &Path, root: &Path) -> Result<Vec<SavedChat>> {
    ensure!(root.is_absolute(), "Expected an absolute project path");
    let project = Project::root_id(root);
    let mut active = Vec::new();
    if let Some(db) = readonly(&dir.join(&project).join("tasks.sqlite3"))? {
        // Restoring a workspace adds a status event for *every* task. Use
        // actual conversation activity before falling back to event order.
        let mut statement = db.prepare(
            "WITH chats AS (
                SELECT slug, json_extract(body,'$.key') AS id,
                       json_extract(body,'$.objective') AS title
                FROM tasks WHERE slug GLOB '@chat-*' AND json_valid(body)
            ), ordered AS (
                SELECT slug, title, id,
                       (SELECT max(seq) FROM transcript WHERE task=chats.id) AS last_line
                FROM chats WHERE typeof(title)='text'
            )
            SELECT slug, title FROM ordered
            ORDER BY last_line DESC, CASE WHEN last_line IS NULL
                THEN (SELECT max(seq) FROM events WHERE task=ordered.id) END DESC, slug",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(summary) = chat(row.get(0)?, row.get_ref(1)?.as_str()?) {
                active.push(summary);
            }
        }
    }

    // Unsent follow-ups are part of the existing conversation. Only a draft
    // with no corresponding active task needs its own row in the sidebar.
    // The WITHOUT ROWID workspace has no edit timestamp. Keep those drafts
    // together before active conversations with a stable tie break.
    let mut drafts = Vec::new();
    if let Some(db) = readonly(&dir.join("reviews.sqlite3"))? {
        let seen: HashSet<_> = active.iter().map(|chat| chat.slug.as_str()).collect();
        let mut statement = db.prepare(
            "SELECT slug, brief FROM workspace
             WHERE project=? AND slug GLOB '@chat-*' AND brief <> '' ORDER BY slug",
        )?;
        let mut rows = statement.query([&project])?;
        while let Some(row) = rows.next()? {
            let slug: String = row.get(0)?;
            if !seen.contains(slug.as_str())
                && let Some(summary) = chat(slug, row.get_ref(1)?.as_str()?)
            {
                drafts.push(summary);
            }
        }
    }
    drafts.extend(active);
    // A name chosen by the owner replaces the first message as the title.
    if let Some(db) = readonly(&dir.join("reviews.sqlite3"))? {
        let mut statement = db.prepare(
            "SELECT slug, brief FROM workspace
             WHERE project=? AND slug GLOB '@title/@chat-*' AND brief <> ''",
        )?;
        let mut rows = statement.query([&project])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if let Some(saved) = drafts
                .iter_mut()
                .find(|chat| crate::history::name_key(&chat.slug) == key)
                && let Some(named) = chat(saved.slug.clone(), row.get_ref(1)?.as_str()?)
            {
                saved.title = named.title;
            }
        }
    }
    Ok(drafts)
}

#[cfg(test)]
mod tests {
    use super::{Change::*, *};
    use rusqlite::params;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };
    use tempfile::tempdir;
    use uuid::Uuid;

    #[test]
    fn recent_projects_keep_the_profile_and_forget_only_the_reference() -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let first = tempdir()?;
        let second = tempdir()?;
        crate::tests::init(first.path())?;
        crate::tests::init(second.path())?;
        let profile = dir.join("project.toml");
        let configure = |path: &Path| {
            fs::write(
                &profile,
                format!("name='Garden'\nroot={path:?}\n[agents]\ninstructions='private prompt'\n"),
            )
        };
        configure(first.path())?;
        let configured = Entry::from_project(&Project::load(&profile)?, Some(profile.clone()))?;
        let other = Entry::from_project(&Project::folder(second.path())?, None)?;
        assert!(read(dir)?.is_empty());
        update(dir, Remember(&configured))?;
        update(dir, Remember(&other))?;
        assert_eq!(read(dir)?, [other.clone(), configured.clone()]);
        let alias = dir.join("alias");
        symlink(first.path(), &alias)?;
        let folder = Entry {
            root: alias.clone(),
            name: "Generic folder".into(),
            profile: None,
        };
        update(dir, Remember(&folder))?;
        let saved = read(dir)?;
        assert_eq!(saved, [configured.clone(), other.clone()]);
        assert_eq!(saved[0].open()?.name(), "Garden");
        assert_eq!(saved[1].open()?.name(), other.name);
        let file = dir.join("projects.json");
        assert_eq!(file.metadata()?.mode() & 0o077, 0);
        let raw = fs::read_to_string(&file)?;
        assert!(!raw.contains("private prompt"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw)?[0]
                .as_object()
                .unwrap()
                .len(),
            3
        );
        configure(second.path())?;
        assert!(configured.open().is_err());
        let journal = dir.join("reviews.sqlite3");
        fs::write(&journal, "history")?;
        update(dir, Forget(&alias))?;
        assert_eq!(read(dir)?, [other]);
        assert_eq!(fs::read_to_string(journal)?, "history");
        assert!(profile.exists() && first.path().join("model.ts").exists());
        Ok(())
    }

    #[test]
    fn invalid_registry_is_preserved_and_missing_project_remains_removable() -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let project = tempdir()?;
        let entry = Entry {
            root: project.path().canonicalize()?,
            name: "Local".into(),
            profile: None,
        };
        let file = dir.join("projects.json");
        let target = dir.join("elsewhere");
        fs::write(&target, "[]")?;
        symlink(&target, &file)?;
        assert!(update(dir, Remember(&entry)).is_err());
        assert_eq!(fs::read_to_string(&target)?, "[]");
        fs::remove_file(&file)?;
        fs::write(&file, "[")?;
        assert!(update(dir, Remember(&entry)).is_err());
        assert_eq!(fs::read_to_string(&file)?, "[");
        fs::write(&file, "[]")?;
        update(dir, Remember(&entry))?;
        project.close()?;
        assert!(read(dir)?[0].open().is_err());
        update(dir, Forget(&entry.root))?;
        assert!(read(dir)?.is_empty());
        Ok(())
    }

    #[test]
    fn simultaneous_windows_do_not_lose_each_others_projects() -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let names = ["A", "B", "C", "D"];
        for name in names {
            fs::create_dir(dir.join(name))?;
        }
        let start = std::sync::Barrier::new(names.len());
        std::thread::scope(|scope| {
            for name in names {
                let start = &start;
                let entry = Entry {
                    root: dir.join(name),
                    name: name.into(),
                    profile: None,
                };
                scope.spawn(move || {
                    start.wait();
                    update(dir, Remember(&entry)).unwrap();
                });
            }
        });
        let mut names = read(dir)?
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["A", "B", "C", "D"]);
        Ok(())
    }

    #[test]
    fn sidebar_previews_use_active_task_order_and_scoped_unsent_drafts() -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let root = tempdir()?;
        let other = tempdir()?;
        let root_path = root.path().canonicalize()?;
        let other_path = other.path().canonicalize()?;
        let id = Project::root_id(&root_path);
        let other_id = Project::root_id(&other_path);
        assert!(summaries(dir, &root_path)?.is_empty());
        assert_eq!(dir.read_dir()?.count(), 0);
        fs::create_dir(dir.join(&id))?;
        let tasks = dir.join(&id).join("tasks.sqlite3");
        let db = Connection::open(&tasks)?;
        db.execute_batch(
            "CREATE TABLE tasks(slug TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE transcript(seq INTEGER PRIMARY KEY,task TEXT,body TEXT);
             CREATE TABLE events(seq INTEGER PRIMARY KEY,task TEXT,slug TEXT);
             CREATE TABLE archived(id TEXT PRIMARY KEY,slug TEXT,body TEXT);",
        )?;
        let slug = || format!("@chat-{}", Uuid::new_v4());
        let first = slug();
        let second = slug();
        let draft = slug();
        for (chat, key, title) in [
            (first.as_str(), "a", "First\n  request"),
            (second.as_str(), "b", "Second"),
            ("button", "c", "Component"),
            ("@chat-invalid", "d", "Bad slug"),
            (&slug(), "e", "   "),
        ] {
            let body = serde_json::json!({"key":key,"objective":title,"text":"not the title"});
            db.execute(
                "INSERT INTO tasks VALUES (?,?)",
                params![chat, body.to_string()],
            )?;
        }
        db.execute_batch(
            "INSERT INTO transcript(task,body) VALUES ('a','hidden'),('b','hidden'),('a','hidden')",
        )?;
        db.execute("INSERT INTO events(task,slug) VALUES ('b',?)", [&second])?;
        db.execute("INSERT INTO archived VALUES ('old',?,'archived')", [slug()])?;
        let reviews = Connection::open(dir.join("reviews.sqlite3"))?;
        reviews.execute_batch("CREATE TABLE workspace(project TEXT,slug TEXT,brief TEXT,PRIMARY KEY(project,slug)) WITHOUT ROWID")?;
        for (project, chat, brief) in [
            (&id, draft.as_str(), "Unsent  draft"),
            (
                &id,
                &first,
                "A follow-up should not replace the first title",
            ),
            (&id, &slug(), "\n  "),
            (&id, "@chat-no", "Invalid"),
            (&id, "toggle", "Component draft"),
            (&other_id, &slug(), "Other project"),
        ] {
            reviews.execute(
                "INSERT INTO workspace VALUES (?,?,?)",
                params![project, chat, brief],
            )?;
        }
        let chats = summaries(dir, &root_path)?;
        assert_eq!(
            chats,
            [
                SavedChat {
                    slug: draft,
                    title: "Unsent draft".into()
                },
                SavedChat {
                    slug: first,
                    title: "First request".into()
                },
                SavedChat {
                    slug: second,
                    title: "Second".into()
                },
            ]
        );
        assert_eq!(summaries(dir, &other_path)?[0].title, "Other project");
        assert!(
            readonly(&tasks)?
                .unwrap()
                .execute("DELETE FROM tasks", [])
                .is_err()
        );
        assert!(!dir.join("projects.json").exists());
        Ok(())
    }
}
