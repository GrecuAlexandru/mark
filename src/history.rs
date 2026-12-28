//! Local review decisions are intentionally separate from applying code.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};

pub fn private_path(var: &str, fallback: &str) -> Result<PathBuf> {
    let base = std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(fallback)))
        .context("Set HOME or an XDG directory")?;
    Ok(base.join("mark"))
}

pub fn private_dir(var: &str, fallback: &str) -> Result<PathBuf> {
    let path = private_path(var, fallback)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "Expected a private directory at {}",
        path.display()
    );
    Ok(path)
}

/// Reservation creates the SQLite file before the worker can create its
/// tables. Only an uninitialized database can be treated as an empty one.
pub(crate) fn has_task_schema(db: &Connection) -> Result<bool> {
    let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(version <= 2, "This project needs a newer version of Mark");
    let (tables, tasks): (i64, bool) = db.query_row(
        "SELECT count(*), coalesce(max(type='table' AND name='tasks'),0)
         FROM sqlite_master WHERE name NOT GLOB 'sqlite_*'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    ensure!(
        tasks || version == 0 && tables == 0,
        "This workspace database is missing its task ledger. Restore a backup before reopening."
    );
    Ok(tasks)
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub side: String,
    pub element: String,
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
impl Note {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.side.as_str(), "A" | "B")
                && self.x < self.width
                && self.y < self.height
                && self.width <= 32768
                && self.height <= 32768
                && self.element.len() <= 500
                && !self.text.trim().is_empty()
                && self.text.chars().count() <= 2000,
            "Invalid note"
        );
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct Entry {
    pub when: String,
    pub label: String,
    pub text: String,
    pub hash: String,
    pub side: String,
}
/// Where the owner's own name for a conversation is kept, beside its draft.
pub fn name_key(slug: &str) -> String {
    format!("@title/{slug}")
}
/// An unsaved goal outline or checkpoint belongs to its own conversation.
pub fn goal_key(slug: &str) -> String {
    format!("@goal/{slug}")
}
pub struct Journal {
    db: Connection,
    project: String,
}
#[derive(Default)]
pub struct Workspace {
    pub briefs: HashMap<usize, String>,
    pub pinned: HashSet<usize>,
    pub replies: HashMap<usize, String>,
    pub names: HashMap<usize, String>,
    pub goals: HashMap<usize, String>,
}

impl Journal {
    pub fn open(project: String, ephemeral: bool) -> Result<Self> {
        let db = if ephemeral {
            Connection::open_in_memory()?
        } else {
            Connection::open(
                private_dir("XDG_STATE_HOME", ".local/state")?.join("reviews.sqlite3"),
            )?
        };
        Self::from_connection(project, db)
    }

    fn from_connection(project: String, db: Connection) -> Result<Self> {
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS reviews (
              id INTEGER PRIMARY KEY, created TEXT DEFAULT CURRENT_TIMESTAMP,
              project TEXT NOT NULL, slug TEXT NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL,
              side TEXT NOT NULL CHECK(side IN ('A','B')), detail TEXT);
            CREATE INDEX IF NOT EXISTS by_item ON reviews(project,slug,id);
            CREATE TABLE IF NOT EXISTS workspace (
              project TEXT NOT NULL, slug TEXT NOT NULL,
              brief TEXT NOT NULL DEFAULT '',
              pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
              PRIMARY KEY(project,slug)) WITHOUT ROWID;",
        )?;
        Ok(Self { db, project })
    }

    // Read one consistent snapshot even when another project opens at the same
    // time. The catalog can be reordered between launches, so map stable slugs
    // back to this session's slots only here.
    pub fn workspace<'a>(&self, slugs: impl Iterator<Item = &'a str>) -> Result<Workspace> {
        let indices: HashMap<_, _> = slugs.enumerate().map(|(i, slug)| (slug, i)).collect();
        let mut state = Workspace::default();
        let mut statement = self.db.prepare(
            "SELECT slug, brief, pinned FROM workspace WHERE project=? AND (pinned OR brief <> '')",
        )?;
        let mut rows = statement.query([&self.project])?;
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str()?;
            // Explicit keys take priority. Catalog refresh also uses this
            // method to retrieve individual fields by their full keys.
            let (field, index) = if let Some(&index) = indices.get(key) {
                if row.get::<_, bool>(2)? {
                    state.pinned.insert(index);
                }
                (&mut state.briefs, index)
            } else {
                let Some((kind, slug)) = key.split_once('/') else {
                    continue;
                };
                let Some(&index) = indices.get(slug) else {
                    continue;
                };
                let field = match kind {
                    "@reply" => &mut state.replies,
                    "@title" => &mut state.names,
                    "@goal" => &mut state.goals,
                    _ => continue,
                };
                (field, index)
            };
            let text: String = row.get(1)?;
            if !text.is_empty() {
                field.insert(index, text);
            }
        }
        Ok(state)
    }

    /// Recover a lone reply orphaned by an older client. Move it only
    /// into an empty first-message field, never an existing conversation.
    pub fn recover_reply(&mut self, slug: &str, expected: &str) -> Result<()> {
        let reply = format!("@reply/{slug}");
        let tx = self.db.transaction()?;
        ensure!(
            tx.execute(
                "UPDATE workspace SET brief='' WHERE project=? AND slug=? AND brief=?",
                params![self.project, reply, expected],
            )? == 1,
            "The unsent reply changed during recovery"
        );
        ensure!(
            tx.execute(
                "INSERT INTO workspace (project,slug,brief) VALUES(?,?,?)
             ON CONFLICT(project,slug) DO UPDATE SET brief=excluded.brief WHERE brief=''",
                params![self.project, slug, expected],
            )? == 1,
            "There is already a message in this chat"
        );
        tx.commit()?;
        Ok(())
    }

    /// Archive clears the task's fields even when Quit arrives before
    /// the empty panel is drawn. Component briefs and pins belong to
    /// the catalog entry and survive across tasks.
    pub fn clear_task(&self, slug: &str, chat: bool) -> Result<()> {
        self.db.execute(
            "DELETE FROM workspace WHERE project=? AND
             (slug IN (?,?) OR (? AND slug IN (?,?)))",
            params![
                self.project,
                goal_key(slug),
                format!("@reply/{slug}"),
                chat,
                slug,
                name_key(slug)
            ],
        )?;
        Ok(())
    }

    pub fn unsent_chats(&self) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare(
            "SELECT DISTINCT substr(slug, instr(slug, '/') + 1) AS chat
             FROM workspace WHERE project=? AND brief <> ''
              AND ((slug GLOB '@chat-*' AND instr(slug, '/')=0)
                   OR slug GLOB '@reply/@chat-*' OR slug GLOB '@goal/@chat-*')
             ORDER BY chat",
        )?;
        Ok(stmt
            .query_map([&self.project], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?)
    }
    // A pin can change while a text edit is queued. Update each field independently.
    pub fn save_brief(&self, slug: &str, text: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO workspace (project,slug,brief) VALUES (?,?,?)
             ON CONFLICT(project,slug) DO UPDATE SET brief=excluded.brief",
            params![self.project, slug, text],
        )?;
        Ok(())
    }

    pub fn pin(&self, slug: &str, pinned: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO workspace (project,slug,pinned) VALUES (?,?,?)
             ON CONFLICT(project,slug) DO UPDATE SET pinned=excluded.pinned",
            params![self.project, slug, pinned],
        )?;
        Ok(())
    }

    pub fn record(
        &self,
        slug: &str,
        ids: &[String; 2],
        side: &str,
        note: Option<&Note>,
    ) -> Result<()> {
        if let Some(n) = note {
            n.validate()?;
            ensure!(n.side == side, "Note side mismatch")
        }
        self.db.execute(
            "INSERT INTO reviews (project,slug,a,b,side,detail) VALUES (?,?,?,?,?,?)",
            params![
                self.project,
                slug,
                ids[0],
                ids[1],
                side,
                note.map(serde_json::to_string).transpose()?
            ],
        )?;
        Ok(())
    }
    pub fn recent(&self, slug: &str) -> Result<Vec<Entry>> {
        let mut statement = self.db.prepare(
            "SELECT strftime('%m/%d  %H:%M',created,'localtime'), side,
            CASE side WHEN 'A' THEN a ELSE b END, detail FROM reviews
            WHERE project=? AND slug=? ORDER BY id DESC LIMIT 50",
        )?;
        let mut rows = statement.query(params![self.project, slug])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let side: String = row.get(1)?;
            let (label, text) = match row.get::<_, Option<String>>(3)? {
                None => (format!("Preferred {side}"), String::new()),
                Some(json) => {
                    let note: Note = serde_json::from_str(&json)?;
                    (
                        format!(
                            "{side}  ·  {}  ({}, {})  ·  {}×{}",
                            note.element, note.x, note.y, note.width, note.height
                        ),
                        note.text,
                    )
                }
            };
            entries.push(Entry {
                when: row.get(0)?,
                hash: row.get(2)?,
                side,
                label,
                text,
            });
        }
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_survives_reopen_and_catalog_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("reviews.sqlite3");
        let open =
            |project: &str| Journal::from_connection(project.into(), Connection::open(&file)?);
        {
            let journal = open("one")?;
            journal.save_brief("slider", "old draft")?;
            journal.pin("slider", true)?;
            journal.save_brief("slider", "  Range → 5\nCheck keyboard.  ")?;
            journal.pin("tabs", true)?;
            journal.save_brief("toggle", "Keep focus")?;
        }
        let other = open("two")?;
        let state = other.workspace(["slider", "tabs", "toggle"].into_iter())?;
        assert!(state.briefs.is_empty() && state.pinned.is_empty());
        other.save_brief("slider", "another project")?;

        let journal = open("one")?;
        let state = journal.workspace(["new", "toggle", "slider"].into_iter())?;
        assert_eq!(state.pinned, HashSet::from([2]));
        assert_eq!(
            state.briefs,
            HashMap::from([
                (1, "Keep focus".into()),
                (2, "  Range → 5\nCheck keyboard.  ".into())
            ])
        );
        assert_eq!(
            journal.workspace(["tabs"].into_iter())?.pinned,
            HashSet::from([0])
        );
        Ok(())
    }

    #[test]
    fn unsent_project_chats_reopen_once_until_the_last_draft_is_cleared() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reviews.sqlite3");
        let open =
            |project: &str| Journal::from_connection(project.into(), Connection::open(&path)?);
        let slug = format!("@chat-{}", uuid::Uuid::new_v4());
        let reply = format!("@reply/{slug}");
        let goal = goal_key(&slug);
        {
            let journal = open("first")?;
            assert!(journal.unsent_chats()?.is_empty());
            journal.save_brief("toggle", "local component")?;
            journal.save_brief(&reply, "follow-up")?;
            journal.save_brief(&goal, r#"{"outline":"Test the menu"}"#)?;
            journal.save_brief(&name_key(&slug), "My choice")?;
            journal.save_brief("@goal/toggle", "component outline")?;
            journal.save_brief("@reply/toggle", "component reply")?;
            journal.save_brief(&slug, "private draft")?;
            journal.save_brief("@chat-empty", "")?;
        }
        assert!(open("other")?.unsent_chats()?.is_empty());
        let reopened = open("first")?;
        assert_eq!(reopened.unsent_chats()?, std::slice::from_ref(&slug));
        reopened.save_brief(&slug, "")?;
        reopened.save_brief(&reply, "")?;
        assert_eq!(reopened.unsent_chats()?, std::slice::from_ref(&slug));
        reopened.save_brief(&reply, "Unsent")?;
        reopened.save_brief(&goal, "")?;
        assert_eq!(reopened.unsent_chats()?, std::slice::from_ref(&slug));
        reopened.save_brief(&reply, "")?;
        assert!(reopened.unsent_chats()?.is_empty());
        Ok(())
    }

    #[test]
    fn one_workspace_read_restores_drafts_by_slug_and_preserves_explicit_lookups() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reviews.sqlite3");
        let open = |p: &str| Journal::from_connection(p.into(), Connection::open(&path)?);
        let other = open("other")?;
        let slug = format!("@chat-{}", uuid::Uuid::new_v4());
        let reply = format!("@reply/{slug}");
        let goal = goal_key(&slug);
        let outline = r#"{"outline":"Reproduce → verify","turns":3}"#;
        {
            let journal = open("first")?;
            journal.save_brief(&slug, "Beginning")?;
            journal.save_brief(&reply, "Keep\nthis reply  ")?;
            journal.save_brief(&name_key(&slug), "Checking keyboard focus")?;
            journal.save_brief(&goal, outline)?;
            journal.save_brief("@other/toggle", "Unknown field")?;
            journal.save_brief("@goal/removed", "Absent")?;
            journal.pin("toggle", true)?;
            other.save_brief(&goal, "Separate")?;
        }
        let reopened = open("first")?;
        let slugs = ["toggle", slug.as_str()];
        let state = reopened.workspace(slugs.into_iter())?;
        assert_eq!(state.briefs, HashMap::from([(1, "Beginning".into())]));
        assert_eq!(
            state.replies,
            HashMap::from([(1, "Keep\nthis reply  ".into())])
        );
        assert_eq!(
            state.names,
            HashMap::from([(1, "Checking keyboard focus".into())])
        );
        assert_eq!(state.goals, HashMap::from([(1, outline.into())]));
        assert_eq!(state.pinned, HashSet::from([0]));
        let separate = other.workspace(slugs.into_iter())?;
        assert_eq!(separate.goals[&1], "Separate");
        assert!(separate.replies.is_empty() && separate.names.is_empty());
        let keys = [slug.as_str(), reply.as_str()];
        let explicit = reopened.workspace(keys.into_iter())?;
        assert_eq!(explicit.briefs[&1], "Keep\nthis reply  ");
        assert!(explicit.replies.is_empty());
        Ok(())
    }

    #[test]
    fn clearing_and_unpinning_leave_other_state_untouched() -> Result<()> {
        let journal = Journal::open("example".into(), true)?;
        journal.record("slider", &["first".into(), "second".into()], "B", None)?;
        journal.pin("slider", true)?;
        journal.save_brief("slider", "Test the thumb")?;
        journal.pin("slider", false)?;
        let state = journal.workspace(["slider"].into_iter())?;
        assert!(state.pinned.is_empty());
        assert_eq!(state.briefs[&0], "Test the thumb");
        journal.pin("slider", true)?;
        journal.save_brief("slider", "")?;
        let state = journal.workspace(["slider"].into_iter())?;
        assert_eq!(state.pinned, HashSet::from([0]));
        assert!(state.briefs.is_empty());
        assert_eq!(journal.recent("slider")?[0].hash, "second");
        Ok(())
    }
}
