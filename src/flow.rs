//! Commands and display state shared with the desktop.
use crate::harness::Provider;
use serde::{Deserialize, Serialize};
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    #[default]
    Idle,
    Queued,
    Running,
    Paused,
    Ready,
    Checking,
    Applying,
    Applied,
    Failed,
    Conflict,
    Undone,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Line {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actor: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    pub key: String,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub agent: String,
    pub status: String,
    /// Where a command ran, when the provider reported it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    /// When the entry first appeared, in Unix seconds. Older entries have none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub at: i64,
}
impl Line {
    // Older, name-only transcripts stay readable.
    pub fn identity(&self) -> &str {
        if self.actor.is_empty() {
            &self.agent
        } else {
            &self.actor
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Participant {
    pub id: String,
    pub parent: String,
    pub name: String,
    pub assignment: String,
    pub status: String,
    pub started: i64,
    pub ended: Option<i64>,
    // Live addresses must never survive a restart.
    #[serde(skip)]
    pub target: Option<ChildTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildTarget {
    pub epoch: uuid::Uuid,
    pub thread: String,
    pub turn: String,
    pub direct: bool,
}

fn is_zero(at: &i64) -> bool {
    *at == 0
}
/// Added and removed lines of a patch, without its file headers.
pub fn changed_lines(patch: &str) -> (usize, usize) {
    let count = |sign: char, header: &str| {
        patch
            .lines()
            .filter(|l| l.starts_with(sign) && !l.starts_with(header))
            .count()
    };
    (count('+', "+++ "), count('-', "--- "))
}
/// The text of a `turn` entry: what a finished turn took and changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub elapsed_ms: u64,
    pub model: String,
    pub effort: String,
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub tokens: Option<u64>,
}
/// Entries are shared between the worker and the desktop. Publishing a
/// snapshot copies pointers, never the text of the conversation.
#[derive(Clone, Debug, Default)]
pub struct Timeline(Vec<Arc<Line>>);
impl Deref for Timeline {
    type Target = Vec<Arc<Line>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl DerefMut for Timeline {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl From<Vec<Line>> for Timeline {
    fn from(lines: Vec<Line>) -> Self {
        Self(lines.into_iter().map(Arc::new).collect())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// Captured at submit time only. Never persist an authorization in the
    /// model preference cache. The task records its own verified identity.
    #[serde(skip)]
    pub login: Option<String>,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
}
#[derive(Clone, Debug, Default)]
pub struct Panel {
    pub designs: Vec<crate::design::Summary>,
    pub goal: Option<Box<crate::engine::goals::Goal>>,
    pub goal_running: bool,
    pub replaces_goal: bool,
    pub participants: Vec<Participant>,
    pub tickets: Vec<(String, String)>,
    pub scheduled: bool,
    pub uncertain: bool,
    pub can_compact: bool,
    pub problem: bool,
    /// Single-use proof for this session only. Never persist a confirmation.
    pub unknown_owner: Option<uuid::Uuid>,
    pub choice: Option<Choice>,
    pub meter_at: Option<std::time::Instant>,
    pub visual: Option<Box<crate::visual::Report>>,
    pub metrics: Option<Box<crate::meter::Metrics>>,
    pub chat_title: Option<String>,
    pub provider: Option<Provider>,
    pub timeline: Timeline,
    pub pending: Option<String>,
    pub can_queue: bool,
    pub phase: Phase,
    pub status: String,
    pub text: String,
    pub agent: String,
    pub approval: Option<(String, String)>,
    pub revisions: Vec<Version>,
    pub legacy: bool,
    pub workspace: Option<String>,
    pub can_resume: bool,
    pub can_start_goal: bool,
    pub can_steer: bool,
    pub goal_turn: Option<String>,
    pub can_undo: bool,
    pub needs_check: bool,
    pub can_check: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub label: String,
    pub files: Vec<String>,
    pub reviewed: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    ConfirmSession(uuid::Uuid, Box<Action>),
    WithExtension(Box<(Action, crate::extensions::Selection)>),
    /// Fingerprint from the verified Claude catalog at submit time.
    WithReviewer(String, Box<Action>),
    Goal(Option<String>, crate::engine::goals::Edit),
    Child(ChildTarget, Option<String>),
    Compact,
    Chat(Provider, String),
    Enqueue(String),
    Dequeue,
    Create(Provider, String),
    Manual,
    Freeze,
    Continue(Provider, String),
    Resume(String),
    Steer(String),
    SteerGoal {
        turn: String,
        text: String,
    },
    Stop,
    Decide(String, bool),
    Visual(String),
    AnalyzeVisual(String, Provider),
    Review(String),
    Check(String),
    Undo,
    Verify,
    Discover(Provider),
    New,
}

impl Action {
    /// Local annotations and stopping a live turn never load a session.
    pub fn reuses_session(&self, goal: Option<&crate::engine::goals::Goal>) -> bool {
        use crate::engine::goals::Edit;
        match self {
            Self::Resume(_) | Self::Compact | Self::Goal(_, Edit::Run | Edit::Unlimit) => true,
            Self::Goal(_, Edit::Cancel | Edit::Complete | Edit::Checklist) => {
                goal.is_some_and(|g| g.linked())
            }
            _ => false,
        }
    }
}

/// A read-only slice of saved conversation activity, newest matches first.
#[derive(Debug, Default)]
pub struct Page {
    pub entries: Vec<Arc<Line>>,
    pub older: Option<i64>,
}
