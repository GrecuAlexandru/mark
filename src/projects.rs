//! Recent project references. Chat summaries are read from each project's
//! existing journals on demand and never copied into the project list.
use crate::{
    history,
    project::{Checkout, Item, Project},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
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
    /// Only the checkout where a profile was selected inherits its settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checkout: Option<String>,
}

fn profile_root(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let profile: crate::project::Profile =
        toml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let canonical = profile.root.canonicalize().ok()?;
    Some((profile.root, canonical))
}

fn original(dir: &Path, root: &Path) -> bool {
    Project::saved_id(dir, root).is_ok_and(|id| id == Project::root_id(root))
}

fn trusted_root(dir: &Path, path: &Path, root: &Path, canonical: &Path) -> bool {
    if !original(dir, canonical) {
        return false;
    }
    if root == canonical {
        return true;
    }
    // If a former checkout has become a symlink, canonicalizing it first
    // would bypass its marker. An existing alias can also change targets.
    original(dir, root)
        && path.canonicalize().is_ok_and(|profile| {
            read(dir).is_ok_and(|entries| {
                entries
                    .iter()
                    .all(|e| e.profile.as_ref() != Some(&profile) || e.root == canonical)
            })
        })
}

/// Never apply implicit profile settings to a replacement repository. The
/// owner can still explicitly choose a trusted profile for the new checkout.
pub fn implicit_profile(path: Option<PathBuf>) -> Option<PathBuf> {
    let path = path?;
    let Some((root, canonical)) = profile_root(&path) else {
        // Preserve the launcher's diagnostic for malformed or missing profiles.
        return Some(path);
    };
    let dir = history::private_path("XDG_STATE_HOME", ".local/state").ok()?;
    trusted_root(&dir, &path, &root, &canonical).then_some(path)
}

/// Only Mark's own configured file can supply defaults for a new folder.
/// Never discover configuration inside a project selected with the picker.
pub fn default_profile(root: &Path) -> Option<PathBuf> {
    let path = PathBuf::from("mark.local.toml");
    let dir = history::private_path("XDG_STATE_HOME", ".local/state").ok()?;
    let (configured, canonical) = profile_root(&path)?;
    (canonical == root && trusted_root(&dir, &path, &configured, root)).then_some(path)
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
            checkout: profile.as_ref().and(project.checkout()).map(|c| c.token()),
            profile,
        }
        .canonical()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && !self.name.chars().any(char::is_control),
            "Invalid project name"
        );
        if let Some(token) = &self.checkout {
            ensure!(
                self.profile.is_some() && blake3::Hash::from_hex(token).is_ok(),
                "Invalid project checkout"
            );
        }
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
            checkout: self.checkout.clone(),
        };
        entry.validate()?;
        Ok(entry)
    }

    fn current(mut self, dir: &Path) -> Self {
        if self.profile.is_some() {
            let token = Checkout::read(&self.root).ok().map(|c| c.token());
            let matches = match &self.checkout {
                Some(saved) => token.as_ref() == Some(saved),
                None => token.is_some() && original(dir, &self.root),
            };
            if matches {
                // Upgrade legacy entries in memory. Persist when selected.
                self.checkout = token;
            } else {
                self.profile = None;
                self.checkout = None;
                if let Some(name) = self.root.file_name() {
                    self.name = name.to_string_lossy().into_owned();
                }
            }
        }
        self
    }

    pub fn open(&self) -> Result<Project> {
        ensure!(
            &self.canonical()? == self,
            "Project location has changed. Add it again"
        );
        if let Some(expected) = &self.checkout {
            ensure!(
                &Checkout::read(&self.root)?.token() == expected,
                "The checkout changed. Reopen this folder before using a profile."
            );
        }
        let project = match &self.profile {
            Some(path) => Project::load(path)?,
            None => Project::folder(&self.root)?,
        };
        ensure!(
            project
                .profile
                .as_ref()
                .is_some_and(|p| p.root == self.root)
                && self.checkout.as_ref().is_none_or(|expected| project
                    .checkout()
                    .is_some_and(|c| &c.token() == expected)),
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
    let dir = state()?;
    Ok(read(&dir)?
        .into_iter()
        .map(|entry| entry.current(&dir))
        .collect())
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
                    .cloned()
                    .map(|entry| entry.current(dir))
                && previous.profile.is_some()
            {
                new = previous;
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
    Item::chat(slug.clone()).ok()?;
    let mut words = text.split_whitespace();
    let title = words
        .next()?
        .chars()
        .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
        .take(80)
        .collect();
    Some(SavedChat { slug, title })
}

fn summaries(dir: &Path, root: &Path) -> Result<Vec<SavedChat>> {
    ensure!(root.is_absolute(), "Expected an absolute project path");
    let project = Project::saved_id(dir, root)?;
    let mut active = Vec::new();
    if let Some(db) = readonly(&dir.join(&project).join("tasks.sqlite3"))?
        && history::has_task_schema(&db)?
    {
        // Prefer actual conversation activity to the order of status events.
        // A saved goal can exist before the first message.
        let mut statement = db.prepare(
            "WITH chats AS (
                SELECT slug, json_extract(body,'$.key') AS id,
                       coalesce(nullif(json_extract(body,'$.objective'),''),
                                json_extract(body,'$.goal.outcome')) AS title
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
        let mut titles: HashMap<_, _> = active
            .iter_mut()
            .map(|chat| (chat.slug.as_str(), &mut chat.title))
            .collect();
        // Project only the presence of reply and goal drafts. In particular
        // the serialized goal editor must never become a sidebar title.
        let mut statement = db.prepare(
            "SELECT substr(slug, instr(slug, '/') + 1) AS chat,
                    max(CASE WHEN slug GLOB '@chat-*' THEN brief END),
                    max(CASE WHEN slug GLOB '@title/@chat-*' THEN brief END),
                    max(slug GLOB '@reply/@chat-*'), max(slug GLOB '@goal/@chat-*')
             FROM workspace WHERE project=? AND brief <> ''
               AND ((slug GLOB '@chat-*' AND instr(slug, '/')=0)
                    OR slug GLOB '@title/@chat-*' OR slug GLOB '@reply/@chat-*'
                    OR slug GLOB '@goal/@chat-*')
             GROUP BY chat ORDER BY chat",
        )?;
        let mut rows = statement.query([&project])?;
        while let Some(row) = rows.next()? {
            let slug: String = row.get(0)?;
            let name = row
                .get_ref(2)?
                .as_str_or_null()?
                .filter(|s| !s.trim().is_empty());
            if let Some(title) = titles.get_mut(slug.as_str()) {
                if let Some(named) = name.and_then(|s| chat(slug, s)) {
                    **title = named.title;
                }
                continue;
            }
            let draft = row
                .get_ref(1)?
                .as_str_or_null()?
                .filter(|s| !s.trim().is_empty());
            let fallback = if row.get::<_, bool>(3)? {
                Some("Draft reply")
            } else if row.get::<_, bool>(4)? {
                Some("Draft goal")
            } else {
                None
            };
            // A name alone should never resurrect a cleared or archived chat.
            if let Some(text) = draft.or(fallback)
                && let Some(summary) = chat(slug, name.unwrap_or(text))
            {
                drafts.push(summary);
            }
        }
    }
    drafts.extend(active);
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
            checkout: None,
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
            4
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
            checkout: None,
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
    fn replacing_git_in_place_isolates_sidebar_drafts_and_saved_profiles() -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let first = tempdir()?;
        let second = tempdir()?;
        let root = first.path().canonicalize()?;
        crate::tests::init(&root)?;
        crate::tests::init(second.path())?;
        let profile = dir.join("profile.toml");
        fs::write(&profile, format!("name='Original'\nroot={root:?}\n"))?;
        let mut project = Project::load(&profile)?;
        project.bind_checkout(dir)?;
        let saved = Entry::from_project(&project, Some(profile.clone()))?;
        update(dir, Remember(&saved))?;
        assert!(original(dir, &root));
        let alias = dir.join("alias");
        symlink(&root, &alias)?;
        assert!(trusted_root(dir, &profile, &alias, &root));
        fs::remove_file(&alias)?;
        symlink(second.path(), &alias)?;
        assert!(!trusted_root(dir, &profile, &alias, &alias.canonicalize()?));
        let legacy: Entry = serde_json::from_value(serde_json::json!({
            "root":root, "name":"Original", "profile":profile
        }))?;
        assert_eq!(legacy.clone().current(dir), saved);
        let reviews = Connection::open(dir.join("reviews.sqlite3"))?;
        reviews.execute_batch("CREATE TABLE workspace(project TEXT, slug TEXT, brief TEXT)")?;
        let slug = format!("@chat-{}", Uuid::new_v4());
        reviews.execute(
            "INSERT INTO workspace VALUES (?,?,?)",
            params![project.id(), slug, "Original draft"],
        )?;
        assert_eq!(summaries(dir, &root)?[0].title, "Original draft");

        fs::rename(root.join(".git"), dir.join("original.git"))?;
        fs::rename(second.path().join(".git"), root.join(".git"))?;
        assert!(project.verify_checkout().is_err());
        assert!(!original(dir, &root));
        assert!(saved.open().is_err());
        assert!(legacy.current(dir).profile.is_none());
        let folder = saved.clone().current(dir);
        assert!(folder.profile.is_none());
        assert_ne!(folder.name, "Original");
        assert!(summaries(dir, &root)?.is_empty());
        let mut replacement = folder.open()?;
        replacement.bind_checkout(dir)?;
        update(dir, Remember(&folder))?;
        assert_eq!(read(dir)?, [folder]);
        reviews.execute(
            "INSERT INTO workspace VALUES (?,?,?)",
            params![replacement.id(), slug, "Replacement draft"],
        )?;
        assert_eq!(summaries(dir, &root)?[0].title, "Replacement draft");
        // Explicitly selecting a profile on a replacement is still supported.
        let trusted = Entry::from_project(&Project::load(&profile)?, Some(profile))?;
        update(dir, Remember(&trusted))?;
        assert_eq!(read(dir)?.remove(0).current(dir), trusted);
        assert_ne!(trusted.checkout, saved.checkout);
        fs::rename(root.join(".git"), second.path().join(".git"))?;
        fs::rename(dir.join("original.git"), root.join(".git"))?;
        assert!(trusted.current(dir).profile.is_none());
        assert_eq!(summaries(dir, &root)?[0].title, "Original draft");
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
                    checkout: None,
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

    #[test]
    fn inactive_projects_list_drafts_once_without_exposing_goal_json_or_orphaned_names()
    -> Result<()> {
        let state = tempdir()?;
        let dir = state.path();
        let root = tempdir()?;
        let root = root.path().canonicalize()?;
        let id = Project::root_id(&root);
        fs::create_dir(dir.join(&id))?;
        let db = Connection::open(dir.join(&id).join("tasks.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE tasks(slug TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE transcript(seq INTEGER PRIMARY KEY,task TEXT);
             CREATE TABLE events(seq INTEGER PRIMARY KEY,task TEXT);",
        )?;
        let slug = |i| format!("@chat-{}", Uuid::from_u128(i));
        let task =
            serde_json::json!({"key":"saved","objective":"","goal":{"outcome":"Saved outcome"}});
        db.execute(
            "INSERT INTO tasks VALUES (?,?)",
            params![slug(5), task.to_string()],
        )?;
        let reviews = Connection::open(dir.join("reviews.sqlite3"))?;
        reviews.execute_batch("CREATE TABLE workspace(project TEXT,slug TEXT,brief TEXT,PRIMARY KEY(project,slug)) WITHOUT ROWID")?;
        let save = |key: String, text: &str| {
            reviews.execute(
                "INSERT OR REPLACE INTO workspace VALUES (?,?,?)",
                params![id, key, text],
            )
        };
        let goal = |n| history::goal_key(&slug(n));
        let reply = |n| format!("@reply/{}", slug(n));
        let name = |n| history::name_key(&slug(n));
        save(goal(1), r#"{"outline":"private draft"}"#)?;
        save(reply(2), "private follow-up")?;
        save(goal(3), "unparsed goal")?;
        save(reply(3), "unseen follow-up")?;
        save(slug(3), "First message")?;
        save(name(4), "Orphaned name")?;
        save(goal(5), "editing")?;
        save(reply(5), "reply")?;
        let list = || -> Result<Vec<(String, String)>> {
            Ok(summaries(dir, &root)?
                .into_iter()
                .map(|s| (s.slug, s.title))
                .collect())
        };
        assert_eq!(
            list()?,
            [
                (slug(1), "Draft goal".into()),
                (slug(2), "Draft reply".into()),
                (slug(3), "First message".into()),
                (slug(5), "Saved outcome".into())
            ]
        );
        save(name(1), "Renamed goal")?;
        save(name(5), "Renamed active")?;
        save(reply(2), "")?;
        save(slug(3), "")?;
        assert_eq!(
            list()?,
            [
                (slug(1), "Renamed goal".into()),
                (slug(3), "Draft reply".into()),
                (slug(5), "Renamed active".into())
            ]
        );
        save(goal(1), "")?;
        save(reply(3), "")?;
        save(goal(3), "")?;
        assert_eq!(list()?, [(slug(5), "Renamed active".into())]);
        Ok(())
    }
}
